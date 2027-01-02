// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Content secret pattern detection for [`super::CredentialGuard`].

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

const SECRET_PATTERN_SPECS: &[(&str, &str)] = &[
    (
        "Private key",
        r"(?i)-----BEGIN (?:RSA |EC |DSA )?PRIVATE KEY-----",
    ),
    ("API key (sk-)", r"\bsk-[a-zA-Z0-9]{20,}\b"),
    ("API key (sk_live)", r"\bsk_live_[a-zA-Z0-9]{20,}\b"),
    ("GitHub token", r"\bgh[ps]_[a-zA-Z0-9]{36,}\b"),
    ("AWS access key", r"\bAKIA[0-9A-Z]{16}\b"),
    ("AWS secret key", r"(?i)aws_secret_access_key\s*=\s*\S+"),
    ("Google API key", r"\bAIza[0-9A-Za-z\-_]{35}\b"),
    ("Slack token", r"\bxox[bpras]-[0-9a-zA-Z\-]{10,}\b"),
    ("Telegram bot token", r"\b\d{8,12}:[A-Za-z0-9_-]{30,}\b"),
    ("Stripe key", r"\b[rk]k_live_[0-9a-zA-Z]{24,}\b"),
    (
        "JWT token",
        r"\beyJ[A-Za-z0-9-_]+\.eyJ[A-Za-z0-9-_]+\.[A-Za-z0-9-_]+\b",
    ),
    (
        "Password assignment",
        r"(?i)(?:password|passwd|pwd)\s*[:=]\s*(?P<value>\S+)",
    ),
    (
        "Generic secret assignment",
        r"(?i)(?:secret|token|api_key|apikey|access_key)\s*[:=]\s*(?P<value>\S{8,})",
    ),
];

static SECRET_PATTERNS: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    SECRET_PATTERN_SPECS
        .iter()
        .map(|&(name, pattern)| (name, Regex::new(pattern).unwrap()))
        .collect()
});

/// What code assigns to a password or token field without holding its value: a
/// type, a `${VAR}` reference, a property or a call. The whole value must have
/// one of these shapes and then end, so a literal default (`str = "..."`,
/// `getenv(...) || "..."`) is still a secret. Text may be passed only to a
/// call that looks a name up.
static HARMLESS_VALUE: LazyLock<Regex> = LazyLock::new(|| {
    const NAME: &str = "&?(?:str|[sS]tring|bytes|SecretStr|SecretString|number|any|unknown|null|undefined|None|nil)";
    const TEXT: &str = r#"(?:"[^"]*"|'[^']*')"#;
    let types = format!(r"(?:Option<{NAME}>|Optional\[{NAME}\]|{NAME}(?:\s*\|\s*{NAME})*)");
    let values = [
        types.clone(),
        r#"["']?\$\{\w+\}["']?"#.to_string(),
        r"process\.env\.\w+".to_string(),
        r"(?:self|this|req|request|args|config|settings)(?:\.[A-Za-z_]+)+".to_string(),
        format!(r"(?:[A-Za-z_]+\.)*[A-Za-z_]+\[{TEXT}\]"),
        format!(
            r"(?:[A-Za-z_]+(?:\.|::))*(?:getItem|get|getenv|env|var|input|getpass)\({TEXT}\)\??"
        ),
        r#"(?:await\s+)?(?:[A-Za-z_]+(?:\.|::))*[A-Za-z_]+\([^()"'`]*\)\??"#.to_string(),
    ]
    .join("|");
    // An operator or `or` at the start of the next line continues the value.
    let end = r"[ \t\r]*(?:[;,)}\]]|\z|\n\s*(?:\z|[^\s|?+.&:=o]|o[^r]|or\S))";
    Regex::new(&format!(r"^(?:{types}\s*=\s*)?(?:{values}){end}")).unwrap()
});

/// Each match of `regex` in `text` that can be a secret. The search goes on
/// inside a harmless value, which may run into the next assignment.
fn secrets_in<'t>(regex: &'static Regex, text: &'t str) -> impl Iterator<Item = &'t str> {
    let mut at = 0;
    std::iter::from_fn(move || loop {
        let found = regex.captures_at(text, at)?;
        let whole = found.get(0)?;
        let harmless = found
            .name("value")
            .filter(|value| HARMLESS_VALUE.is_match(&text[value.start()..]));
        let Some(value) = harmless else {
            at = whole.end();
            return Some(whole.as_str());
        };
        at = value.start();
    })
}

/// Detect secrets in content. Returns the name of the first detected pattern, or None.
pub fn detect_secrets(content: &str) -> Option<&'static str> {
    for (name, regex) in SECRET_PATTERNS.iter() {
        if secrets_in(regex, content).next().is_some() {
            return Some(name);
        }
    }
    None
}

/// Detect secrets introduced or changed in `after` compared to `before`, so
/// pre-existing matches elsewhere in a file cannot mask a newly completed one.
pub fn detect_added_secret(before: &str, after: &str) -> Option<&'static str> {
    let mut before_counts: HashMap<(&'static str, &str), usize> = HashMap::new();
    for (name, regex) in SECRET_PATTERNS.iter() {
        for matched in secrets_in(regex, before) {
            *before_counts.entry((*name, matched)).or_insert(0) += 1;
        }
    }
    for (name, regex) in SECRET_PATTERNS.iter() {
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for text in secrets_in(regex, after) {
            let count = seen.entry(text).or_insert(0);
            *count += 1;
            let prev = before_counts.get(&(*name, text)).copied().unwrap_or(0);
            if *count > prev {
                return Some(name);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{detect_added_secret, detect_secrets};

    #[test]
    fn code_that_holds_no_secret_value_passes() {
        for code in [
            "export interface LoginForm {\n  username: string;\n  password: string;\n}",
            "interface Reset { password: string | null; token: string }",
            "def login(user, password: str) -> bool:",
            "def login(user, password: str = None):",
            "fn login(password: &str, new_password: Option<String>) {}",
            "password: Optional[str] = None",
            "password: str",
            "password: str\r\nemail: str\r\n",
            "password: str\norder: int\nowner: str",
            "password: str\nowner: str",
            "const token = localStorage.getItem('session');",
            "const secret = process.env.JWT_SECRET;",
            "password = os.environ[\"DB_PASSWORD\"]",
            "password = os.getenv(\"DB_PASSWORD\")\nuser = 'app'",
            "let token = std::env::var(\"API_TOKEN\")?;",
            "token = create_access_token(user)",
            "const password = await hashPassword(req.body.password);",
            "db.connect(password=settings.database.password)",
            "this.token = this.config.token;",
            "POSTGRES_PASSWORD: ${DB_PASSWORD}\nPOSTGRES_USER: app",
            "password: \"${DB_PASSWORD}\"",
        ] {
            assert_eq!(detect_secrets(code), None, "{code}");
            assert_eq!(detect_added_secret("", code), None, "{code}");
        }
    }

    #[test]
    fn values_that_can_be_a_secret_are_still_refused() {
        for code in [
            "password: hunter2",
            "password = 'correct horse'",
            "password = \"string\"",
            "password: stringent",
            "password: str!ng",
            "password: str = \"hunter2\"",
            "password: string = 'hunter2';",
            "password: Optional[str] = Field(default=\"hunter2\")",
            "login(user, password:str,pwd=\"hunter2\")",
            "password: string; pwd: hunter2",
            "password: ${DB_PASSWORD:-hunter2}",
            "password: ${DB_PASSWORD}hunter2",
            "password = os.getenv(\"DB_PASSWORD\", \"hunter2\")",
            "password = os.getenv(\"DB_PASSWORD\") or \"hunter2\"",
            "password = getenv(\"DB_PASSWORD\")\n  || \"hunter2\"",
            "password = env(\"DB_PASSWORD\")\n    .unwrap_or(\"hunter2\")",
            "connect(\n    password=os.getenv(\"DB_PASSWORD\")\n    or \"hunter2\",\n)",
            "let password: &str\n    = \"hunter2\";",
            "password = get_password_hash(\"hunter2\")",
            "let token = String::from(\"abcd1234efgh\");",
            "password = decode(hunter2) + \"hunter2\"",
            "token: first.second.third",
            "token = 1234567890abcdef",
        ] {
            assert!(detect_secrets(code).is_some(), "{code}");
            assert!(detect_added_secret("", code).is_some(), "{code}");
        }
    }

    #[test]
    fn a_secret_added_beside_harmless_code_is_found() {
        let before = "password: string;\npwd: hunter2\n";
        assert_eq!(detect_added_secret(before, before), None);
        assert_eq!(
            detect_added_secret(before, &format!("{before}pwd: hunter3\n")),
            Some("Password assignment")
        );
    }
}
