//! Pure-Rust IRC RFC 1459/2812 protocol parsing, formatting and sanitisation helpers.

use std::sync::OnceLock;

use regex::Regex;

use crate::gateway::IncomingMessage;

/// Maximum IRC wire line payload before `\r\n` per RFC 1459.
pub const MAX_IRC_LINE_BYTES: usize = 510;

/// Default maximum message body length before splitting.
pub const DEFAULT_IRC_MAX_MESSAGE_LEN: usize = 450;

/// Parsed IRC wire message (`[:prefix] COMMAND [params...] [:trailing]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrcMessage {
    /// Optional sender prefix without the leading `:`.
    pub prefix: String,
    /// Upper-cased IRC command verb or 3-digit numeric.
    pub command: String,
    /// Positional command arguments including optional trailing text.
    pub params: Vec<String>,
}

/// Parse one raw IRC wire line (with or without trailing CR/LF).
#[must_use]
pub fn parse_irc_message(raw: &str) -> IrcMessage {
    let mut rest = raw.trim_end_matches(['\r', '\n']);
    let mut prefix = String::new();
    if let Some(after_colon) = rest.strip_prefix(':') {
        if let Some((pfx, tail)) = after_colon.split_once(' ') {
            prefix = pfx.to_owned();
            rest = tail.trim_start_matches(' ');
        } else {
            return IrcMessage {
                prefix: after_colon.to_owned(),
                command: String::new(),
                params: Vec::new(),
            };
        }
    }
    let (head, trailing) = match rest.split_once(" :") {
        Some((h, t)) => (h, Some(t)),
        None => (rest, None),
    };
    let mut parts = head.split_whitespace();
    let command = parts.next().unwrap_or_default().to_ascii_uppercase();
    let mut params: Vec<String> = parts.map(ToOwned::to_owned).collect();
    if let Some(tail) = trailing {
        params.push(tail.to_owned());
    }
    IrcMessage {
        prefix,
        command,
        params,
    }
}

/// Extract the sender nickname from an IRC prefix (`nick!user@host`).
#[must_use]
pub fn extract_nick(prefix: &str) -> &str {
    prefix.split('!').next().unwrap_or(prefix)
}

/// Reject empty tokens or tokens containing IRC protocol-breaking characters.
#[must_use]
pub fn is_valid_irc_token(token: &str) -> bool {
    !token.is_empty()
        && !token.starts_with(':')
        && !token.bytes().any(|b| b <= 0x20 || b == 0x7f || b == b',')
        && !token.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Strip CR, LF, NUL and CTCP delimiter (`\x01`) characters to prevent command injection.
#[must_use]
pub fn strip_irc_control_chars(text: &str) -> String {
    text.chars()
        .filter(|&c| c != '\r' && c != '\n' && c != '\0' && c != '\x01')
        .collect()
}

struct IrcMarkdownRegexes {
    fenced: Regex,
    bold_star: Regex,
    bold_under: Regex,
    italic_star: Regex,
    inline_code: Regex,
    image: Regex,
    link: Regex,
}

fn md_regexes() -> &'static IrcMarkdownRegexes {
    static RE: OnceLock<IrcMarkdownRegexes> = OnceLock::new();
    RE.get_or_init(|| IrcMarkdownRegexes {
        fenced: Regex::new(r"```[A-Za-z0-9_+-]*\n?").expect("valid fenced regex"),
        bold_star: Regex::new(r"\*\*(.+?)\*\*").expect("valid bold regex"),
        bold_under: Regex::new(r"__(.+?)__").expect("valid bold under regex"),
        italic_star: Regex::new(r"\*(.+?)\*").expect("valid italic regex"),
        inline_code: Regex::new(r"`([^`]+)`").expect("valid code regex"),
        image: Regex::new(r"!\[([^\]]*)\]\(([^)]+)\)").expect("valid image regex"),
        link: Regex::new(r"\[([^\]]+)\]\(([^)]+)\)").expect("valid link regex"),
    })
}

/// Strip basic Markdown syntax into plain IRC text whilst preserving URLs.
#[must_use]
pub fn strip_markdown(content: &str) -> String {
    if content.is_empty() {
        return String::new();
    }
    let re = md_regexes();
    let s = re.fenced.replace_all(content, "");
    let s = re.image.replace_all(&s, "$2");
    let s = re.link.replace_all(&s, "$1 ($2)");
    let s = re.bold_star.replace_all(&s, "$1");
    let s = re.bold_under.replace_all(&s, "$1");
    let s = re.italic_star.replace_all(&s, "$1");
    re.inline_code.replace_all(&s, "$1").into_owned()
}

/// Compute the maximum payload byte budget for `PRIVMSG <target> :<payload>\r\n`.
#[must_use]
pub fn privmsg_byte_budget(target: &str, max_message_length: usize) -> usize {
    let overhead = "PRIVMSG ".len() + target.len() + " :".len();
    let wire_cap = MAX_IRC_LINE_BYTES.saturating_sub(overhead).max(1);
    max_message_length.max(1).min(wire_cap)
}

/// Split a single line into UTF-8 chunks of at most `byte_limit` bytes.
#[must_use]
pub fn chunk_utf8_line(line: &str, byte_limit: usize) -> Vec<String> {
    let limit = byte_limit.max(1);
    let mut rest = line;
    let mut chunks = Vec::new();
    while !rest.is_empty() {
        if rest.len() <= limit {
            chunks.push(rest.to_owned());
            break;
        }
        // Always consume at least one character, even when its encoding exceeds the budget.
        let mut split_at = rest
            .floor_char_boundary(limit)
            .max(rest.ceil_char_boundary(1));
        if let Some(space) = rest[..split_at].rfind(' ') {
            if space > split_at / 3 {
                split_at = space;
            }
        }
        let trimmed = rest[..split_at].trim_end();
        if !trimmed.is_empty() {
            chunks.push(trimmed.to_owned());
        }
        rest = rest[split_at..].trim_start();
    }
    chunks
}

/// Prepare outbound text into sanitised, UTF-8 byte-bounded IRC lines.
#[must_use]
pub fn prepare_privmsg_lines(
    content: &str,
    target: &str,
    max_message_length: usize,
    plain: bool,
) -> Vec<String> {
    let rendered = if plain {
        content.to_owned()
    } else {
        strip_markdown(content)
    };
    let budget = privmsg_byte_budget(target, max_message_length);
    let mut lines = Vec::new();
    for raw_para in rendered.split('\n') {
        let clean = strip_irc_control_chars(raw_para);
        if clean.trim().is_empty() {
            continue;
        }
        lines.extend(chunk_utf8_line(&clean, budget));
    }
    lines
}

/// Compute the next fallback nickname on IRC `433` (`ERR_NICKNAMEINUSE`).
#[must_use]
pub fn next_collision_nick(base_nick: &str, current_nick: &str) -> String {
    if let Some((prefix, suffix)) = current_nick.rsplit_once('_') {
        if let Ok(num) = suffix.parse::<u32>() {
            return format!("{prefix}_{}", num.saturating_add(1));
        }
    }
    if current_nick == base_nick {
        format!("{base_nick}_")
    } else {
        format!("{base_nick}_1")
    }
}

fn strip_channel_addressing(text: &str, current_nick: &str) -> Option<String> {
    let lower_text = text.to_ascii_lowercase();
    let lower_nick = current_nick.to_ascii_lowercase();
    [
        format!("{lower_nick}:"),
        format!("{lower_nick},"),
        format!("{lower_nick} "),
    ]
    .into_iter()
    .find_map(|pfx| {
        lower_text
            .starts_with(&pfx)
            .then(|| text[pfx.len()..].trim().to_owned())
    })
}

fn unwrap_ctcp_text(sender_nick: &str, raw_text: &str) -> Option<String> {
    if let Some(inner) = raw_text
        .strip_prefix("\x01ACTION ")
        .and_then(|s| s.strip_suffix('\x01'))
    {
        Some(format!("* {sender_nick} {inner}"))
    } else if raw_text.starts_with('\x01') {
        None
    } else {
        Some(raw_text.to_owned())
    }
}

/// Normalise an inbound IRC `PRIVMSG` into [`IncomingMessage`] when addressed and authorised.
#[must_use]
pub fn parse_inbound_privmsg(
    sender_nick: &str,
    target: &str,
    raw_text: &str,
    current_nick: &str,
    allowed_users_lower: &[String],
    allow_all_users: bool,
) -> Option<IncomingMessage> {
    if sender_nick.is_empty() || sender_nick.eq_ignore_ascii_case(current_nick) {
        return None;
    }
    let mut text = unwrap_ctcp_text(sender_nick, raw_text)?;
    let is_channel = target.starts_with('#') || target.starts_with('&');
    if is_channel {
        text = strip_channel_addressing(&text, current_nick)?;
    } else if !target.eq_ignore_ascii_case(current_nick) {
        return None;
    }
    let text = text.trim().to_owned();
    if text.is_empty() {
        return None;
    }
    let authorised = allow_all_users
        || allowed_users_lower
            .iter()
            .any(|u| u.eq_ignore_ascii_case(sender_nick));
    if !authorised {
        return None;
    }
    Some(IncomingMessage {
        platform: "irc".to_owned(),
        chat_id: if is_channel {
            target.to_owned()
        } else {
            sender_nick.to_owned()
        },
        user_id: sender_nick.to_owned(),
        text,
        message_id: Some(uuid::Uuid::new_v4().simple().to_string()),
        thread_id: None,
        is_dm: !is_channel,
    })
}
