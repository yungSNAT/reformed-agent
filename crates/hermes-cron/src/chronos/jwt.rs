//! Strict asymmetric JWT/JWK verification for Chronos NAS fire callbacks.

use std::fmt;

use jsonwebtoken::jwk::{
    AlgorithmParameters, EllipticCurve, Jwk, JwkSet, KeyAlgorithm, KeyOperations, PublicKeyUse,
};
use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::http::{fetch_jwks, looks_like_http_url};
use super::ChronosConfig;
use crate::scheduler::CronError;

pub(super) const FIRE_PURPOSE: &str = "cron_fire";

#[derive(Clone, Deserialize, Serialize)]
pub struct ChronosFireClaims {
    #[serde(default)]
    pub purpose: Option<String>,
    #[serde(default)]
    pub iss: Option<String>,
    #[serde(default)]
    pub aud: Option<Value>,
    #[serde(default)]
    pub exp: Option<u64>,
    #[serde(default)]
    pub nbf: Option<u64>,
}

impl fmt::Debug for ChronosFireClaims {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChronosFireClaims")
            .field("purpose", &self.purpose)
            .field("iss_present", &self.iss.is_some())
            .field("aud_present", &self.aud.is_some())
            .field("exp", &self.exp)
            .field("nbf", &self.nbf)
            .finish()
    }
}

pub async fn verify_nas_fire_token(
    token: &str,
    config: &ChronosConfig,
) -> Result<ChronosFireClaims, CronError> {
    if token.trim().is_empty() {
        return Err(CronError::Scheduler(
            "missing Chronos bearer token".to_string(),
        ));
    }
    if !config.can_verify_fire() {
        return Err(CronError::Scheduler(
            "Chronos fire verification is not configured".to_string(),
        ));
    }

    let header = decode_header(token)
        .map_err(|_| CronError::Scheduler("Chronos token header invalid".to_string()))?;
    if expected_key_algorithm(header.alg).is_none() {
        return Err(CronError::Scheduler(
            "Chronos token uses an unsupported signing algorithm".to_string(),
        ));
    }

    let key = decoding_key_for_token_with_alg(&header.kid, &config.nas_jwks_url, Some(header.alg))
        .await?;
    let validation = build_fire_validation(header.alg, config);
    let data = decode::<ChronosFireClaims>(token, &key, &validation)
        .map_err(|_| CronError::Scheduler("Chronos token rejected".to_string()))?;
    if data.claims.purpose.as_deref() != Some(FIRE_PURPOSE) {
        return Err(CronError::Scheduler(
            "Chronos token missing cron_fire purpose".to_string(),
        ));
    }

    Ok(data.claims)
}

fn build_fire_validation(alg: Algorithm, config: &ChronosConfig) -> Validation {
    let mut validation = Validation::new(alg);
    validation.leeway = config.token_leeway_seconds;
    validation.validate_nbf = true;
    validation.set_audience(&[config.expected_audience.as_str()]);
    validation.required_spec_claims.insert("aud".to_string());
    validation.required_spec_claims.insert("exp".to_string());
    // `iss` is portal_url as written, which is what upstream compares, or the
    // portal URL with one trailing slash or none.
    let portal = config.portal_url.trim_end_matches('/');
    validation.set_issuer(&[
        config.portal_url.clone(),
        portal.to_string(),
        format!("{portal}/"),
    ]);
    validation.required_spec_claims.insert("iss".to_string());
    validation
}

pub(super) async fn decoding_key_for_token_with_alg(
    kid: &Option<String>,
    jwks_or_key: &str,
    alg: Option<Algorithm>,
) -> Result<DecodingKey, CronError> {
    if looks_like_http_url(jwks_or_key) {
        let set = fetch_jwks(jwks_or_key).await?;
        let jwk = select_jwk(&set, kid, alg)?;
        return jwk_to_decoding_key(jwk, "Chronos JWKS key invalid");
    }

    let source = jwks_or_key.trim();
    if source.starts_with('{') {
        return decode_inline_source(kid, source, alg);
    }

    DecodingKey::from_rsa_pem(source.as_bytes())
        .or_else(|_| DecodingKey::from_ec_pem(source.as_bytes()))
        .map_err(|_| {
            CronError::Scheduler(
                "Chronos PEM key invalid: unsupported or malformed PEM".to_string(),
            )
        })
}

fn decode_inline_source(
    kid: &Option<String>,
    source: &str,
    alg: Option<Algorithm>,
) -> Result<DecodingKey, CronError> {
    let value: Value = serde_json::from_str(source).map_err(|_| {
        CronError::Scheduler("Chronos inline JWKS invalid: invalid JSON".to_string())
    })?;
    if value.get("keys").is_some() {
        let set: JwkSet = serde_json::from_value(value).map_err(|_| {
            CronError::Scheduler("Chronos inline JWKS parse failed: invalid JWKS".to_string())
        })?;
        let jwk = select_jwk(&set, kid, alg)?;
        return jwk_to_decoding_key(jwk, "Chronos JWKS key invalid");
    }
    let jwk: Jwk = serde_json::from_value(value).map_err(|_| {
        CronError::Scheduler("Chronos inline JWK parse failed: invalid JWK".to_string())
    })?;
    check_inline_kid(&jwk, kid.as_deref())?;
    validate_jwk(&jwk, alg)?;
    jwk_to_decoding_key(&jwk, "Chronos JWK key invalid")
}

fn jwk_to_decoding_key(jwk: &Jwk, prefix: &str) -> Result<DecodingKey, CronError> {
    DecodingKey::from_jwk(jwk)
        .map_err(|_| CronError::Scheduler(format!("{prefix}: unsupported or malformed key")))
}

fn check_inline_kid(jwk: &Jwk, kid: Option<&str>) -> Result<(), CronError> {
    let Some(expected_kid) = kid else {
        return Ok(());
    };
    if expected_kid.trim().is_empty() {
        return Err(CronError::Scheduler(
            "Chronos token signing key identifier is invalid".to_string(),
        ));
    }
    if jwk.common.key_id.as_deref() != Some(expected_kid) {
        return Err(CronError::Scheduler(
            "Chronos inline JWK did not contain matching kid".to_string(),
        ));
    }
    Ok(())
}

fn select_jwk<'a>(
    set: &'a JwkSet,
    kid: &Option<String>,
    alg: Option<Algorithm>,
) -> Result<&'a Jwk, CronError> {
    let jwk = match kid.as_deref() {
        Some(expected_kid) => find_unique_jwk(set, expected_kid)?,
        None => select_single_jwk(set)?,
    };
    validate_jwk(jwk, alg)?;
    Ok(jwk)
}

fn find_unique_jwk<'a>(set: &'a JwkSet, expected_kid: &str) -> Result<&'a Jwk, CronError> {
    if expected_kid.trim().is_empty() {
        return Err(CronError::Scheduler(
            "Chronos token signing key identifier is invalid".to_string(),
        ));
    }
    let matches: Vec<&Jwk> = set
        .keys
        .iter()
        .filter(|candidate| candidate.common.key_id.as_deref() == Some(expected_kid))
        .collect();
    match matches.as_slice() {
        [] => Err(CronError::Scheduler(
            "Chronos JWKS did not contain matching kid".to_string(),
        )),
        [only] => Ok(*only),
        _ => Err(CronError::Scheduler(
            "Chronos JWKS contains duplicate signing key identifier".to_string(),
        )),
    }
}

fn select_single_jwk(set: &JwkSet) -> Result<&Jwk, CronError> {
    match set.keys.as_slice() {
        [] => Err(CronError::Scheduler(
            "Chronos JWKS contains no signing keys".to_string(),
        )),
        [only] if only.common.key_id.is_none() => Ok(only),
        [_] => Err(CronError::Scheduler(
            "Chronos token is missing required key identifier".to_string(),
        )),
        _ => Err(CronError::Scheduler(
            "Chronos token has no kid and JWKS has multiple keys".to_string(),
        )),
    }
}

fn expected_key_algorithm(alg: Algorithm) -> Option<KeyAlgorithm> {
    match alg {
        Algorithm::RS256 => Some(KeyAlgorithm::RS256),
        Algorithm::RS384 => Some(KeyAlgorithm::RS384),
        Algorithm::RS512 => Some(KeyAlgorithm::RS512),
        Algorithm::ES256 => Some(KeyAlgorithm::ES256),
        Algorithm::ES384 => Some(KeyAlgorithm::ES384),
        _ => None,
    }
}

fn validate_jwk(jwk: &Jwk, alg: Option<Algorithm>) -> Result<(), CronError> {
    if matches!(jwk.algorithm, AlgorithmParameters::OctetKey(_)) {
        return Err(CronError::Scheduler(
            "Chronos fire tokens must use asymmetric signing keys".to_string(),
        ));
    }
    validate_key_use_and_ops(jwk)?;
    if let Some(token_alg) = alg {
        let expected = expected_key_algorithm(token_alg).ok_or_else(|| {
            CronError::Scheduler("Chronos token uses an unsupported signing algorithm".to_string())
        })?;
        validate_key_params_for_alg(jwk, token_alg, expected)?;
    }
    Ok(())
}

fn validate_key_use_and_ops(jwk: &Jwk) -> Result<(), CronError> {
    if let Some(key_use) = jwk.common.public_key_use.as_ref() {
        if *key_use != PublicKeyUse::Signature {
            return Err(CronError::Scheduler(
                "Chronos signing key use is not signature".to_string(),
            ));
        }
    }
    if let Some(ops) = jwk.common.key_operations.as_ref() {
        if ops.as_slice() != [KeyOperations::Verify] {
            return Err(CronError::Scheduler(
                "Chronos signing key does not permit verification".to_string(),
            ));
        }
    }
    Ok(())
}

fn validate_key_params_for_alg(
    jwk: &Jwk,
    alg: Algorithm,
    expected: KeyAlgorithm,
) -> Result<(), CronError> {
    let matches_type = match (&jwk.algorithm, alg) {
        (AlgorithmParameters::RSA(_), Algorithm::RS256 | Algorithm::RS384 | Algorithm::RS512) => {
            true
        }
        (AlgorithmParameters::EllipticCurve(ec), Algorithm::ES256) => {
            ec.curve == EllipticCurve::P256
        }
        (AlgorithmParameters::EllipticCurve(ec), Algorithm::ES384) => {
            ec.curve == EllipticCurve::P384
        }
        _ => false,
    };
    if !matches_type {
        return Err(CronError::Scheduler(
            "Chronos signing key is incompatible with token algorithm".to_string(),
        ));
    }
    if let Some(key_alg) = jwk.common.key_algorithm {
        if key_alg != expected {
            return Err(CronError::Scheduler(
                "Chronos signing key algorithm mismatch".to_string(),
            ));
        }
    }
    Ok(())
}
