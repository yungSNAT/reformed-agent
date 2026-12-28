// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Offers to test a typed chat bot token before it is saved.

use std::io::{self, BufRead, Write};

use reqwest::{redirect::Policy, StatusCode};
use serde_json::Value;

use crate::checklist::sanitize_display_text;
use crate::http_client::{build_http_client, parse_endpoint_url, read_bounded_body};
use crate::setup_key_check::{ask, ask_again, is_no};

/// A chat platform that can say which bot a token belongs to.
#[derive(Clone, Copy, Debug)]
pub enum BotPlatform {
    Telegram,
    Discord,
    Slack,
}

#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
enum TokenCheck {
    /// The token works, and belongs to this bot.
    Accepted(String),
    Rejected,
    /// The platform did not give a clear answer, for this reason.
    Unconfirmed(String),
}

/// Offers to test `token` with its platform and returns the token to save.
///
/// A token that fails the test can be retyped or kept, so setup still works offline.
///
/// # Errors
///
/// Returns an error when a prompt cannot be written.
pub async fn offer_token_check(
    input: &mut impl BufRead,
    output: &mut impl Write,
    platform: BotPlatform,
    token: String,
) -> io::Result<String> {
    let api = match platform {
        BotPlatform::Telegram => "https://api.telegram.org",
        BotPlatform::Discord => "https://discord.com/api/v10",
        BotPlatform::Slack => "https://slack.com/api",
    };
    offer_token_check_at(api, input, output, platform, token).await
}

async fn offer_token_check_at(
    api: &str,
    input: &mut impl BufRead,
    output: &mut impl Write,
    platform: BotPlatform,
    mut token: String,
) -> io::Result<String> {
    let question = format!(
        "Test this token with {platform:?} now? It asks which bot the token is for. [Y/n]: "
    );
    if ask(input, output, &question)?.is_none_or(|answer| is_no(&answer)) {
        return Ok(token);
    }
    loop {
        match check_token(api, platform, &token).await {
            TokenCheck::Accepted(bot) => {
                writeln!(output, "  ✓ {platform:?} accepted the token for {bot}.")?;
                return Ok(token);
            }
            TokenCheck::Rejected => writeln!(output, "  ! {platform:?} rejected the token.")?,
            TokenCheck::Unconfirmed(reason) => {
                writeln!(output, "  ! Could not confirm the token. {reason}")?;
            }
        }
        match ask_again(input, output, "token")? {
            Some(retyped) => token = retyped,
            None => return Ok(token),
        }
    }
}

async fn check_token(api: &str, platform: BotPlatform, token: &str) -> TokenCheck {
    // Telegram takes the token in the address, where a `/` or `?` would ask for something else.
    let is_token_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, ':' | '-' | '_');
    if matches!(platform, BotPlatform::Telegram) && !token.chars().all(is_token_char) {
        return TokenCheck::Unconfirmed("It has characters that no token has.".into());
    }
    let (status, body) = match ask_platform(api, platform, token).await {
        Ok(reply) => reply,
        // The error can quote the address, which holds a Telegram token.
        Err(error) if error.is_timeout() => {
            return TokenCheck::Unconfirmed(format!("{platform:?} did not answer in time."));
        }
        Err(error) if error.is_builder() => {
            return TokenCheck::Unconfirmed("It has characters that no token has.".into());
        }
        Err(_) => {
            return TokenCheck::Unconfirmed(format!("{platform:?} could not be reached."));
        }
    };
    let (rejected, bot) = match platform {
        // Telegram answers 404 when the text does not look like a token at all.
        BotPlatform::Telegram => (
            matches!(body["error_code"].as_u64(), Some(401 | 404)),
            body["result"]["username"].as_str(),
        ),
        BotPlatform::Discord => (
            status == StatusCode::UNAUTHORIZED,
            body["username"].as_str(),
        ),
        // Slack answers 200 to a refused token and names the reason.
        BotPlatform::Slack => (
            matches!(
                body["error"].as_str(),
                Some(
                    "invalid_auth"
                        | "not_authed"
                        | "account_inactive"
                        | "token_revoked"
                        | "token_expired"
                )
            ),
            body["user"].as_str(),
        ),
    };
    match bot {
        _ if rejected => TokenCheck::Rejected,
        // Slack also accepts a person's own token, and names no bot for it.
        Some(_) if matches!(platform, BotPlatform::Slack) && !body["bot_id"].is_string() => {
            TokenCheck::Unconfirmed(
                "It belongs to a person, not a bot. A bot token starts with xoxb-.".into(),
            )
        }
        Some(bot) if status.is_success() => TokenCheck::Accepted(sanitize_display_text(bot)),
        _ => TokenCheck::Unconfirmed(match body["error"].as_str() {
            Some(error) => {
                let error: String = sanitize_display_text(error).chars().take(80).collect();
                format!("{platform:?} answered '{error}'.")
            }
            None => format!("{platform:?} answered with HTTP {status}."),
        }),
    }
}

async fn ask_platform(
    api: &str,
    platform: BotPlatform,
    token: &str,
) -> reqwest::Result<(StatusCode, Value)> {
    let loopback = parse_endpoint_url(api).is_ok_and(|(_, loopback)| loopback);
    let client = build_http_client(Policy::none(), loopback, (10, 15))?;
    let request = match platform {
        BotPlatform::Telegram => client.get(format!("{api}/bot{token}/getMe")),
        BotPlatform::Discord => client
            .get(format!("{api}/users/@me"))
            .header("Authorization", format!("Bot {token}")),
        BotPlatform::Slack => client.post(format!("{api}/auth.test")).bearer_auth(token),
    };
    let response = request.send().await?;
    let status = response.status();
    let (body, _) = read_bounded_body(response, 64 << 10).await?;
    Ok((status, serde_json::from_slice(&body).unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::BotPlatform::{Discord, Slack, Telegram};
    use super::*;

    const FIRST: &str = "1:fixture-first";
    const SECOND: &str = "1:fixture-second";

    async fn check(api: &str, platform: BotPlatform, answers: &str) -> (String, String) {
        let mut input = answers.as_bytes();
        // The questions must end with the input: a loop fills this and fails, and never hangs.
        let mut output = io::Cursor::new([0; 2048]);
        let first = FIRST.to_string();
        let kept = offer_token_check_at(api, &mut input, &mut output, platform, first)
            .await
            .unwrap();
        let written = usize::try_from(output.position()).unwrap();
        let output = String::from_utf8(output.get_ref()[..written].to_vec()).unwrap();
        assert!(!output.contains("fixture-"), "{output}");
        (kept, output)
    }

    /// Answers a request for `token` in the way `platform` asks for it.
    async fn answer(
        server: &MockServer,
        platform: BotPlatform,
        token: &str,
        code: u16,
        body: Value,
    ) {
        let request = match platform {
            Telegram => Mock::given(method("GET")).and(path(format!("/bot{token}/getMe"))),
            Discord => Mock::given(method("GET"))
                .and(path("/users/@me"))
                .and(header("Authorization", format!("Bot {token}"))),
            Slack => Mock::given(method("POST"))
                .and(path("/auth.test"))
                .and(header("Authorization", format!("Bearer {token}"))),
        };
        request
            .respond_with(ResponseTemplate::new(code).set_body_json(body))
            .expect(1)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn a_rejected_token_can_be_retyped_and_the_bot_is_named() {
        for (platform, code, refusal, welcome) in [
            (
                Telegram,
                401,
                json!({"ok": false, "error_code": 401, "description": "Unauthorized"}),
                json!({"ok": true, "result": {"id": 1, "username": "helper\u{1b}[2J"}}),
            ),
            (
                Telegram,
                404,
                json!({"ok": false, "error_code": 404, "description": "Not Found"}),
                json!({"ok": true, "result": {"id": 1, "username": "helper [2J"}}),
            ),
            (
                Discord,
                401,
                json!({"message": "401: Unauthorized", "code": 0}),
                json!({"id": "1", "username": "helper\n[2J"}),
            ),
            (
                Slack,
                200,
                json!({"ok": false, "error": "invalid_auth"}),
                json!({"ok": true, "user": "helper [2J", "bot_id": "B1"}),
            ),
        ] {
            let server = MockServer::start().await;
            answer(&server, platform, FIRST, code, refusal).await;
            answer(&server, platform, SECOND, 200, welcome).await;
            let (kept, output) = check(&server.uri(), platform, &format!("\n{SECOND}\n")).await;
            assert_eq!(kept, SECOND, "{output}");
            let rejected = format!("  ! {platform:?} rejected the token.\n");
            assert!(output.contains(&rejected), "{output}");
            let accepted = format!("  ✓ {platform:?} accepted the token for helper [2J.\n");
            assert!(output.ends_with(&accepted), "{output}");
        }
    }

    #[tokio::test]
    async fn an_unclear_answer_keeps_the_token() {
        for (platform, code, body, reason) in [
            (
                Telegram,
                502,
                json!({}),
                "Telegram answered with HTTP 502 Bad Gateway.",
            ),
            (
                Telegram,
                404,
                json!("a proxy page"),
                "Telegram answered with HTTP 404 Not Found.",
            ),
            (
                Discord,
                429,
                json!({"username": "helper"}),
                "Discord answered with HTTP 429 Too Many Requests.",
            ),
            (
                Slack,
                200,
                json!({"ok": false, "error": "rate\nlimited"}),
                "Slack answered 'rate limited'.",
            ),
            (
                Slack,
                200,
                json!({"ok": true, "user": "grace"}),
                "It belongs to a person, not a bot.",
            ),
        ] {
            let server = MockServer::start().await;
            answer(&server, platform, FIRST, code, body).await;
            let (kept, output) = check(&server.uri(), platform, "y\n\n").await;
            assert_eq!(kept, FIRST);
            let reason = format!("  ! Could not confirm the token. {reason}");
            assert!(output.contains(&reason), "{output}");
        }
    }

    #[tokio::test]
    async fn a_request_that_cannot_be_sent_says_why() {
        // Nothing listens here.
        let api = "http://127.0.0.1:1";
        let (kept, output) = check(api, Telegram, "y\n1:fixture\u{1}\n\n").await;
        assert_eq!(kept, "1:fixture\u{1}");
        assert_eq!(output.matches("Telegram could not be reached.").count(), 1);
        let (_, output) = check(api, Discord, "y\n1:fixture\u{1}\n\n").await;
        assert!(
            output.contains("It has characters that no token has."),
            "{output}"
        );
    }

    // Paused time skips to the timeout as soon as the request can only wait.
    #[tokio::test(start_paused = true)]
    async fn a_platform_that_never_answers_is_named() {
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let api = format!("http://{}", silent.local_addr().unwrap());
        let (kept, output) = check(&api, Telegram, "y\n\n").await;
        assert_eq!(kept, FIRST);
        let reason = "Could not confirm the token. Telegram did not answer in time.";
        assert!(output.contains(reason), "{output}");
    }

    #[tokio::test]
    async fn a_telegram_token_cannot_change_the_request() {
        let server = MockServer::start().await;
        for token in ["1:fixture/deleteWebhook?x=", "1:fixture#", "1:fixture%2F"] {
            assert_eq!(
                (token, check_token(&server.uri(), Telegram, token).await),
                (
                    token,
                    TokenCheck::Unconfirmed("It has characters that no token has.".into()),
                ),
            );
        }
        assert!(server.received_requests().await.unwrap().is_empty());
        check_token(&server.uri(), Telegram, "1:Fix-ture_2").await;
        let sent = server.received_requests().await.unwrap();
        assert_eq!(sent[0].url.path(), "/bot1:Fix-ture_2/getMe");
    }

    #[tokio::test]
    async fn nothing_is_sent_without_a_yes() {
        let server = MockServer::start().await;
        for answers in ["n\n", "NO\n", ""] {
            let (kept, _) = check(&server.uri(), Telegram, answers).await;
            assert_eq!(kept, FIRST);
        }
        assert!(server.received_requests().await.unwrap().is_empty());
    }
}
