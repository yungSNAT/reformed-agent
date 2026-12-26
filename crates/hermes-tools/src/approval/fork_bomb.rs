//! Recognise a recursive colon pipeline in a function body. The shared lexer
//! handles quoted data, comments, nested substitutions and continued pipes.

use super::{ends_pattern, wrappers::reserved, Frame, Op, Token, Word};

fn colon(word: &Word) -> bool {
    !word.computed && word.value == ":"
}

#[derive(PartialEq)]
enum End {
    /// The reserved word that closes a compound command.
    Word(&'static str),
    Frame,
}

/// The reserved word that closes the compound command `word` opens.
fn closer(word: &Word) -> Option<&'static str> {
    if word.quoted || word.computed {
        return None;
    }
    Some(match word.value.as_str() {
        "{" => "}",
        "if" => "fi",
        "case" => "esac",
        "for" | "select" | "while" | "until" => "done",
        _ => return None,
    })
}

/// The body after a function name: `()` (optional after `function`), then
/// a compound command. Also whether its next word is in command position.
fn body<'a>(text: &str, rest: &'a [Token], keyword: bool) -> Option<(End, bool, &'a [Token])> {
    let after = match rest {
        [Token::Open {
            frame: Frame::Subshell,
            ..
        }, Token::Close, after @ ..] => after,
        _ if keyword => rest,
        _ => return None,
    };
    let mut after = after.iter();
    let first = after.find(|token| {
        !matches!(token, Token::Op { op: Op::Terminator, at } if text[*at..].starts_with('\n'))
    });
    let (end, start) = match first? {
        Token::Word(word) => (End::Word(closer(word)?), reserved(word)),
        Token::Open {
            frame: Frame::Subshell,
            arith: false,
            ..
        } => (End::Frame, true),
        _ => return None,
    };
    Some((end, start, after.as_slice()))
}

fn skip_redirects(mut rest: &[Token]) -> &[Token] {
    while let [Token::Op {
        op: Op::Redirect | Op::HereDoc | Op::HereString,
        ..
    }, Token::Word(_), tail @ ..] = rest
    {
        rest = tail;
    }
    rest
}

pub(super) fn detected(text: &str, tokens: &[Token]) -> bool {
    let mut command_start = true;
    let mut ends = Vec::new();
    let mut recursive = false;
    let mut function = false;
    // For each open frame: whether a command may follow its close, as after
    // a subshell, a parenthesised `case` pattern or a here-document body.
    let mut frames = Vec::new();
    let mut tokens = tokens.iter();
    while let Some(token) = tokens.next() {
        let keyword = std::mem::replace(
            &mut function,
            matches!(token, Token::Word(word) if reserved(word) && word.value == "function"),
        );
        match token {
            Token::Word(word) if command_start && colon(word) => {
                let rest = tokens.as_slice();
                if let Some((end, start, inner)) = body(text, rest, keyword) {
                    if end == End::Frame {
                        frames.push(true);
                    }
                    ends.push(end);
                    command_start = start;
                    tokens = inner.iter();
                    continue;
                }
                // A `case` pattern's alternatives (`:|:)`) do not run.
                if !ends.is_empty() && !ends_pattern(text, rest) {
                    if let [Token::Op { op: Op::Pipe, .. }, right @ ..] = skip_redirects(rest) {
                        recursive |=
                            matches!(skip_redirects(right), [Token::Word(rhs), ..] if colon(rhs));
                    }
                }
                command_start = false;
            }
            Token::Word(word)
                if command_start && !word.quoted && !word.computed && !ends.is_empty() =>
            {
                let rest = tokens.as_slice();
                // A reserved word in a `case` pattern (`fi)`, `(if)`) is data.
                if !ends_pattern(text, rest) {
                    if let Some(end) = closer(word) {
                        if !matches!(rest, [Token::Close, ..]) {
                            ends.push(End::Word(end));
                        }
                    } else if matches!(ends.last(), Some(End::Word(end)) if *end == word.value) {
                        ends.pop();
                    }
                }
                command_start = reserved(word);
            }
            Token::Word(word) => command_start &= reserved(word),
            Token::Op {
                op: Op::Terminator | Op::Pipe,
                ..
            } => command_start = true,
            Token::Open { frame, arith, .. } => {
                frames.push(*frame == Frame::HereDoc || (*frame == Frame::Subshell && !*arith));
                if !ends.is_empty() {
                    ends.push(End::Frame);
                }
                command_start = true;
            }
            Token::Close => {
                if ends.last() == Some(&End::Frame) {
                    ends.pop();
                }
                command_start = frames.pop() == Some(true);
            }
            _ => command_start = false,
        }
        if recursive && ends.is_empty() {
            return true;
        }
    }
    false
}

#[test]
fn recursive_pipeline_scope_and_redirects() {
    // Use inert, distinct names in the source. Only the token values seen by
    // this classifier stand in for the special command.
    let classified = |text: &str| {
        let mut tokens = super::complete_tokens(text, false).unwrap();
        for token in &mut tokens {
            if let Token::Word(word) = token {
                if matches!(word.value.as_str(), "example" | "left" | "right") {
                    word.value = ":".into();
                }
            }
        }
        detected(text, &tokens)
    };
    assert!(!classified("example() (echo ok); left | right"));
    assert!(!classified("example() { echo left | right; }"));
    assert!(!classified("example() { left > right; }"));
    assert!(classified("example() (left | right)"));
    assert!(classified("example() { left 2> log | right; }"));
    assert!(classified("example() { left >/dev/null | right & }"));
    assert!(classified("example() { left | >/dev/null right & }"));
    assert!(classified("example() { (left | right) }"));

    // Compound bodies other than a brace group, and the `function` keyword.
    assert!(classified(
        "example() if true; then left | right; fi; example"
    ));
    assert!(classified("example() while true; do left | right; done"));
    assert!(classified("example() until false; do left | right; done"));
    assert!(classified("example() for x in a; do left | right; done"));
    assert!(classified("example() select x in a; do left | right; done"));
    assert!(classified("example() case x in a) left | right;; esac"));
    assert!(classified("example() case if in *) left | right;; esac"));
    assert!(classified("example() for if in a; do left | right; done"));
    assert!(classified("function example { left | right & }; example"));
    assert!(classified("function example() { left | right & }"));
    assert!(!classified("function example; left | right"));
    assert!(!classified("then example { left | right; }"));
    assert!(!classified("example if true; then left | right; fi"));
    assert!(!classified("example() 'if' true; then left | right; fi"));
    assert!(!classified("example() if$x; then left | right; fi"));
    assert!(!classified("example() echo; left | right"));
    assert!(!classified("example() ((1)); left | right"));
    // Nested compound commands keep the function open until its own end.
    assert!(classified(
        "example() if a; then if b; then c; fi; left | right; fi"
    ));
    assert!(classified(
        "example() { for x in a; do c; done; left | right; }"
    ));
    assert!(!classified("example() if a; then c; fi; left | right"));

    // `case` patterns are data; commands in their arms still run.
    assert!(!classified(
        "example() { case x in a) echo ok;; left|right) echo ok;; esac; }; example"
    ));
    assert!(classified(
        "example() { case a in (a) left | right;; esac; }; example"
    ));
    assert!(classified(
        "example() { case a in a) left | right;; esac; }; example"
    ));
    assert!(classified(
        "example() { case x in a) ;; esac) ;; }) ;; *) left | right;; esac; }"
    ));
    assert!(classified(
        "example() { case x in (if) ;; for|x) ;; *) left | right;; esac; }"
    ));
    // Arithmetic does not end with a command start; a here-document does.
    assert!(!classified("example() { ((1)) left | right; }"));
    assert!(classified("example() { cat <<E\nx\nE\nleft | right\n}"));
    assert!(classified("cat <<E\nx\nE\nexample() { left | right & }"));
    // A subshell body's close is a frame of its own.
    assert!(classified("example() { (example() (true)) left | right; }"));
}
