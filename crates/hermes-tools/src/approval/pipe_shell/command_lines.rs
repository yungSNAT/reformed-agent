//! The simple commands a command runs, one line each, for the hardline and
//! dangerous-command patterns (upstream hermes-agent's wrapper peel, shell
//! `-c` carrier scan and quoted-word pass). It shares the pipe-to-shell
//! lexer, so a word, a quote or a command's end reads the same in both.
//!
//! The patterns still read the raw command; these lines only add matches. A
//! line holds a command's words without its redirections. A quoted word loses
//! its quotes only where the shell passes a command or option word of plain
//! characters (`rm '-rf' /`, `k'ill' -9 '-1'`, `$'\x2drf'` decoded), so data
//! such as `-name 'rm'` or `'-rf /'` keeps them; a program also loses its
//! directory (`/sbin/reboot`). Here-document bodies are not words. Reserved
//! words (`then`, `{`, `!`) and wrappers (`flock x.lock reboot`) before a
//! program give a second line from the program on, for the patterns anchored
//! at a command's start, and a shell's `-c` code (fish's `-C` and
//! `--command` too) is read as a command of its own.
//!
//! Other text the lexer marks opaque keeps its lines, as a misread can only
//! block more; text these lines cannot hold is refused: nesting deeper than
//! the lexer or carrier limits, an opaque reading that may hide a command
//! (a here-document's delimiter or body misplaced, quotes in `"${...}"`),
//! opaque text inside backticks (where bash removes a level of escapes first)
//! and a glob or brace the shell may expand into another program or option
//! (`re{boot,}`, `/sbin/rebo?t`), outside a `case` pattern or an array.
//!
//! Some text is read but its lines may miss a command, so `Lines::ask` names
//! why a person must decide, and the command is not blocked: an expansion in
//! the program, a wrapper's words or a shell's arguments (`"$cmd"`,
//! `$(echo reboot)`, `env -$opts`, `sh -c "$cmd"`), whose text is not known
//! until it runs, and zsh's `-c` code, as its short forms (`for i (1) cmd`,
//! `if [[ c ]] cmd`, `while c { cmd }`) are not modelled. Hardline patterns
//! still match the lines that are read.
//!
//! Out of scope: wrappers outside `WRAPPERS` (`nice`, `timeout`, `xargs`),
//! `su -c` and code a shell reads from a here-document.

use super::lexer::{complete_tokens, Frame, Op, Token, Word};
use super::{is_assignment, CommandName, MAX_CARRIER_DEPTH, PIPE_SHELL_NAMES};

const TOO_DEEP: &str = "shell code nested too deep to check";
const UNREADABLE: &str = "shell code too nested or ambiguous to check";
const BACKTICKS: &str = "escapes inside backticks too unclear to check";
const EXPANDED: &str = "a glob or brace may expand into another command";
const COMPUTED: &str = "an expansion may name another command";
const ZSH: &str = "zsh code may run commands in forms too unclear to check";

/// Unquoted words that may come before a command's program: bash's reserved
/// words, fish's `and`, `or`, `not` and `begin`, and zsh's precommand
/// modifiers.
const RESERVED: &[&str] = &[
    "{",
    "if",
    "while",
    "until",
    "then",
    "do",
    "else",
    "elif",
    "!",
    "coproc",
    "function",
    "and",
    "or",
    "not",
    "begin",
    "noglob",
    "nocorrect",
    "-",
];

/// A wrapper that runs its trailing words as a command.
struct Wrapper {
    name: &'static str,
    /// Short and long options that take the next word as their value.
    short: &'static str,
    long: &'static [&'static str],
    /// Options after which no program runs: a lookup (`sudo -l`) or a reattach
    /// (`screen -r name`).
    query_short: &'static str,
    query_long: &'static [&'static str],
    /// Options whose value is a command string (`env -S`, `flock -c`).
    code_short: &'static str,
    code_long: &'static [&'static str],
    /// Words read before the program: flock's lock file.
    positionals: usize,
}

// A macro, not a `const fn`: only the compiler evaluates it, so it leaves no
// runtime code that coverage would count as never run.
macro_rules! bare {
    ($name:literal) => {
        Wrapper {
            name: $name,
            short: "",
            long: &[],
            query_short: "",
            query_long: &[],
            code_short: "",
            code_long: &[],
            positionals: 0,
        }
    };
}

const WRAPPERS: &[Wrapper] = &[
    Wrapper {
        short: "ughpUDRTacrtC",
        long: &[
            "user",
            "group",
            "host",
            "prompt",
            "chdir",
            "auth-type",
            "login-class",
            "role",
            "type",
            "chroot",
            "command-timeout",
            "other-user",
            "close-from",
        ],
        query_short: "lvK",
        query_long: &["list", "validate", "remove-timestamp"],
        ..bare!("sudo")
    },
    Wrapper {
        short: "uCa",
        long: &["unset", "chdir", "argv0"],
        code_short: "S",
        code_long: &["split-string"],
        ..bare!("env")
    },
    Wrapper {
        short: "a",
        ..bare!("exec")
    },
    Wrapper {
        short: "auC",
        ..bare!("doas")
    },
    Wrapper {
        query_short: "vV",
        ..bare!("command")
    },
    bare!("builtin"),
    bare!("nohup"),
    bare!("setsid"),
    bare!("unbuffer"),
    // bash's `time` keyword (`time -p`) and GNU time (`/usr/bin/time -o f`).
    Wrapper {
        short: "fo",
        long: &["format", "output"],
        ..bare!("time")
    },
    Wrapper {
        short: "po",
        long: &["pid", "output"],
        ..bare!("prlimit")
    },
    Wrapper {
        short: "wE",
        long: &["wait", "timeout", "conflict-exit-code"],
        code_short: "c",
        code_long: &["command"],
        positionals: 1,
        ..bare!("flock")
    },
    // zsh's `repeat N cmd`.
    Wrapper {
        positionals: 1,
        ..bare!("repeat")
    },
    Wrapper {
        short: "ScehpstT",
        query_short: "rx",
        ..bare!("screen")
    },
];

impl Wrapper {
    /// The index of the first word after this wrapper's options and the
    /// positionals it reads, from `at`; `None` when an option makes it run
    /// nothing or hands a command string to `carrier`.
    fn program<'w>(
        &self,
        words: &[&'w Word],
        mut at: usize,
        carrier: &mut Vec<&'w str>,
    ) -> Option<usize> {
        let mut positionals = self.positionals;
        let mut end_options = false;
        while let Some(word) = words.get(at) {
            if !end_options {
                // A bare `-` is `env -i`; to the others it is a program or a
                // positional.
                let flag = word.value.strip_prefix('-');
                match flag.filter(|flag| !flag.is_empty() || self.name == "env") {
                    Some("-") => {
                        end_options = true;
                        at += 1;
                        continue;
                    }
                    Some(flag) => {
                        let (skip, code) = self.option(flag, words.get(at + 1).copied())?;
                        if let Some(code) = code {
                            carrier.push(code);
                            return None;
                        }
                        at += 1 + skip;
                        continue;
                    }
                    None => {}
                }
            }
            if positionals > 0 {
                positionals -= 1;
                at += 1;
            } else if self.name == "env" && word.value.contains('=') {
                // `env` treats any operand containing `=` (even quoted) as an
                // environment assignment before the command.
                at += 1;
            } else {
                break;
            }
        }
        Some(at)
    }

    /// How many words option `-<flag>` takes after it and any carrier code it
    /// carries; `None` when it makes the wrapper run nothing.
    fn option<'w>(
        &self,
        flag: &'w str,
        next: Option<&'w Word>,
    ) -> Option<(usize, Option<&'w str>)> {
        if let Some(long) = flag.strip_prefix('-') {
            let (name, attached) = long
                .split_once('=')
                .map_or((long, None), |(name, val)| (name, Some(val)));
            if self.query_long.contains(&name) {
                return None;
            }
            if self.code_long.contains(&name) {
                let code = attached.or_else(|| next.map(|word| word.value.as_str()))?;
                return Some((usize::from(attached.is_none()), Some(code)));
            }
            let valued = attached.is_none() && self.long.contains(&name);
            return Some((usize::from(valued), None));
        }
        if self.name == "screen" && screen_lists(flag, self.short) {
            return None;
        }
        for (at, letter) in flag.char_indices() {
            if self.query_short.contains(letter) {
                return None;
            }
            if self.code_short.contains(letter) {
                let rest = &flag[at + letter.len_utf8()..];
                let code = if rest.is_empty() {
                    next.map(|word| word.value.as_str())?
                } else {
                    rest
                };
                return Some((usize::from(rest.is_empty()), Some(code)));
            }
            if self.short.contains(letter) {
                // A valued letter takes the rest of the word, or the next word.
                return Some((usize::from(at + letter.len_utf8() == flag.len()), None));
            }
        }
        Some((0, None))
    }
}

/// screen's list modes (`-ls`, `-list`, `-dls`, `-wipe`) read the next word as
/// a session filter: an `l` then `s` or `i`, before any valued letter.
fn screen_lists(flag: &str, valued: &str) -> bool {
    let end = flag
        .find(|letter: char| valued.contains(letter))
        .unwrap_or(flag.len());
    flag == "wipe"
        || (flag.chars().all(|letter| letter.is_ascii_alphabetic())
            && flag
                .match_indices('l')
                .any(|(at, _)| at < end && flag[at + 1..].starts_with(['s', 'i'])))
}

/// The code word of a shell's `-c` and how many leading words of `args` are
/// shell options or the first operand (script or `-c` code), not arguments
/// passed to the script.
fn shell_code<'w>(args: &[&'w Word]) -> (Option<&'w str>, usize) {
    let (mut at, mut code, mut stdin) = (0, false, false);
    while let Some(value) = args.get(at).map(|word| word.value.as_str()) {
        let Some(letters) = value.strip_prefix(['-', '+']) else {
            break;
        };
        at += 1;
        if value == "--" {
            break;
        }
        if letters.starts_with('-') {
            at += usize::from(matches!(value, "--rcfile" | "--init-file"));
        } else {
            code |= letters.contains('c');
            stdin |= letters.contains('s');
            at += letters.matches(['o', 'O']).count();
        }
    }
    let check_end = if code || !stdin {
        (at + 1).min(args.len())
    } else {
        at.min(args.len())
    };
    let script = args
        .get(at)
        .copied()
        .filter(|_| code)
        .map(|word| word.value.as_str());
    (script, check_end)
}

/// fish's code and how many leading words of `args` are options or the script
/// operand: the value of each short bundle holding `c` or `C` (the rest of the
/// word, else the next word) and of each `--command` or `--init-command`,
/// abbreviated as getopt allows (after `=`, else the next word).
fn fish_code<'w>(args: &[&'w Word]) -> (Vec<&'w str>, usize) {
    let mut codes = Vec::new();
    let mut at = 0;
    while let Some(word) = args.get(at) {
        if word.value == "--" {
            at = (at + 2).min(args.len());
            break;
        }
        let next = args.get(at + 1).copied().map(|next| next.value.as_str());
        if let Some(long) = word.value.strip_prefix("--") {
            let (name, code) = long
                .split_once('=')
                .map_or((long, None), |(name, code)| (name, Some(code)));
            let named = !name.is_empty()
                && ("command".starts_with(name) || "init-command".starts_with(name));
            if named {
                if let Some(code) = code.or(next) {
                    codes.push(code);
                }
                at += 1 + usize::from(code.is_none());
            } else {
                at += 1;
            }
        } else if let Some(letters) = word.value.strip_prefix('-') {
            if let Some(pos) = letters.find(['c', 'C']) {
                let rest = &letters[pos + 1..];
                if let Some(code) = Some(rest).filter(|rest| !rest.is_empty()).or(next) {
                    codes.push(code);
                }
                at += 1 + usize::from(rest.is_empty());
            } else {
                at += 1;
            }
        } else {
            at += 1;
            break;
        }
    }
    (codes, at.min(args.len()))
}

fn reserved(word: &Word) -> bool {
    !word.quoted && RESERVED.contains(&word.value.as_str())
}

/// The index of the program `words` run, past assignments, reserved words
/// and wrappers, with each wrapper's and the program's index in `commands` and
/// any wrapper carrier code (`env -S`, `flock -c`) in `carrier`; `None` when
/// no program runs directly.
fn program<'w>(
    text: &str,
    words: &[&'w Word],
    commands: &mut Vec<usize>,
    carrier: &mut Vec<&'w str>,
) -> Option<usize> {
    let mut at = 0;
    loop {
        let word = words.get(at)?;
        let raw = &text[word.start..word.end];
        if is_assignment(raw) || reserved(word) {
            // `function` is followed by the function's name, and `coproc`
            // by one when a compound command follows (`coproc NAME { cmd; }`).
            let compound = words.get(at + 2).copied().is_some_and(reserved);
            let named = word.value == "function" || (word.value == "coproc" && compound);
            at += 1 + usize::from(named);
            continue;
        }
        commands.push(at);
        let name = CommandName::new(raw, &word.value);
        match WRAPPERS.iter().find(|wrapper| name.is(&[wrapper.name])) {
            Some(wrapper) => at = wrapper.program(words, at + 1, carrier)?,
            None => return Some(at),
        }
    }
}

/// The word as the shell passes it when it is a command or option word of
/// plain characters, a command without its directory; else as written.
fn render<'a>(text: &'a str, word: &'a Word, command: bool) -> &'a str {
    let plain = !word.computed
        && !word.value.is_empty()
        && word
            .value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_./:@%+=,-".contains(c));
    match (plain, command) {
        (true, true) => word
            .value
            .rsplit_once('/')
            .map_or(word.value.as_str(), |(_, name)| name),
        (true, false) if word.value.starts_with('-') => &word.value,
        _ => &text[word.start..word.end],
    }
}

/// One simple command being read in a frame.
#[derive(Default)]
struct Simple<'t> {
    words: Vec<&'t Word>,
    /// The next word is a redirection's target (`Some(true)` for output
    /// redirections whose decoded target is checked), a here-document's
    /// delimiter or a here-string's text (`Some(false)`).
    redirect: Option<bool>,
    /// The frame it is read in; `None` at the top.
    frame: Option<Frame>,
    /// The frame is an array's elements (`a=(*.txt)`), which do not run.
    array: bool,
    /// The frame is true arithmetic (not a subshell fallback), whose words do
    /// not run.
    arith: bool,
    /// The frame is a parenthesised `case` pattern (`case x in (a)`), whose
    /// words do not run.
    case_pattern: bool,
}

/// Whether the operator first in `tokens` ends a `case` pattern: a `)`,
/// perhaps after more `|` alternatives.
fn ends_pattern(text: &str, tokens: &[Token]) -> bool {
    tokens
        .chunks(2)
        .find_map(|pair| match pair {
            [Token::Op { op: Op::Pipe, .. }, Token::Word(_)] => None,
            [Token::Op {
                op: Op::Terminator,
                at,
            }, ..] => Some(text[*at..].starts_with(')')),
            _ => Some(false),
        })
        .unwrap_or(false)
}

/// Whether an `Open { arith: true }` at `open_at` stays arithmetic rather than
/// falling back to a subshell (which the lexer marks with `Token::Opaque`
/// immediately after its matching `Token::Close`).
fn is_true_arith(tokens: &[Token], open_at: usize) -> bool {
    let mut depth = 1usize;
    for (offset, token) in tokens[open_at + 1..].iter().enumerate() {
        match token {
            Token::Open { .. } => depth += 1,
            Token::Close => {
                depth -= 1;
                if depth == 0 {
                    return !matches!(tokens.get(open_at + 1 + offset + 1), Some(Token::Opaque));
                }
            }
            _ => {}
        }
    }
    true
}

/// Whether the `Op::Redirect` at `at` can write to its target file.
fn is_output_redirect(text: &str, at: usize) -> bool {
    let rest = &text[at..];
    let after_fd = if let Some(after) = rest.strip_prefix('{') {
        after.split_once('}').map_or(rest, |(_, tail)| tail)
    } else {
        rest.trim_start_matches(|c: char| c.is_ascii_digit())
    };
    after_fd.starts_with(['>', '&']) || after_fd.starts_with("<>")
}

/// Whether any word holds an unquoted glob or brace.
fn expands(words: &[&Word]) -> bool {
    words.iter().any(|word| word.pattern)
}

/// What `command_lines` read: each simple command, one line each, and the
/// reason a person must decide when the lines may not show every command.
#[derive(Debug, Default)]
pub(in crate::approval) struct Lines {
    pub lines: Vec<String>,
    pub ask: Option<&'static str>,
}

/// Each simple command `command` runs, one line each, or the reason it
/// cannot be read.
pub(in crate::approval) fn command_lines(command: &str) -> Result<Lines, &'static str> {
    let mut out = Lines::default();
    read(command, 0, false, &mut out)?;
    Ok(out)
}

fn read_carrier(code: &str, depth: usize, fish: bool, out: &mut Lines) -> Result<(), &'static str> {
    if depth == MAX_CARRIER_DEPTH {
        return Err(TOO_DEEP);
    }
    read(code, depth + 1, fish, out)
}

fn read(text: &str, depth: usize, fish: bool, out: &mut Lines) -> Result<(), &'static str> {
    let tokens = complete_tokens(text, fish).ok_or(UNREADABLE)?;
    let mut current = Simple::default();
    let mut outer = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        match token {
            Token::Word(word) => match current.redirect.take() {
                Some(true) if word.value.contains(['/', '.']) => {
                    out.lines.push(format!(">{}", word.value));
                }
                Some(_) => {}
                None => current.words.push(word),
            },
            Token::Op {
                op: Op::Pipe | Op::Terminator,
                ..
            } => {
                current.redirect = None;
                let words = std::mem::take(&mut current.words);
                let data = current.array
                    || current.arith
                    || current.case_pattern
                    || ends_pattern(text, &tokens[index..]);
                add_command(text, &words, data, depth, out)?;
            }
            Token::Op { op, at } => {
                current.redirect = Some(*op == Op::Redirect && is_output_redirect(text, *at));
            }
            // Arithmetic frames are read too: bash runs `((reboot) )` as
            // subshells, while true arithmetic words are data.
            Token::Open { frame, arith, at } => {
                let next = open_frame(text, &tokens, index, &current, *frame, *arith, *at, fish);
                outer.push(std::mem::replace(&mut current, next));
            }
            Token::Close => {
                let inner = std::mem::replace(&mut current, outer.pop().unwrap_or_default());
                close_frame(text, &mut current, &inner, depth, out)?;
            }
            // The lexer does not model backticks nested in backticks.
            Token::Opaque
                if std::iter::once(&current)
                    .chain(&outer)
                    .any(|simple| simple.frame == Some(Frame::Backtick)) =>
            {
                return Err(BACKTICKS)
            }
            Token::Body { .. } | Token::Opaque => {}
        }
    }
    add_command(text, &current.words, false, depth, out)
}

#[allow(clippy::too_many_arguments)]
fn open_frame<'t>(
    text: &str,
    tokens: &[Token],
    index: usize,
    current: &Simple<'t>,
    frame: Frame,
    arith: bool,
    at: usize,
    fish: bool,
) -> Simple<'t> {
    let case_pattern = !fish
        && frame == Frame::Subshell
        && !arith
        && current
            .words
            .first()
            .is_some_and(|w| !w.quoted && w.value == "case");
    Simple {
        frame: Some(frame),
        array: !fish && frame == Frame::Subshell && text[..at].ends_with('='),
        arith: arith && is_true_arith(tokens, index),
        case_pattern,
        ..Simple::default()
    }
}

fn close_frame(
    text: &str,
    current: &mut Simple<'_>,
    inner: &Simple<'_>,
    depth: usize,
    out: &mut Lines,
) -> Result<(), &'static str> {
    if inner.frame == Some(Frame::Subshell)
        && (inner.words.is_empty()
            || inner.case_pattern
            || (!inner.array
                && current
                    .words
                    .first()
                    .is_some_and(|w| !w.quoted && w.value == "for")))
    {
        // `f()`, `case ... in (pat)` or `for ((...))`: clear the header so the
        // body starts a fresh command.
        current.words.clear();
    }
    add_command(
        text,
        &inner.words,
        inner.array || inner.arith || inner.case_pattern,
        depth,
        out,
    )
}

/// Adds one simple command's lines: its words, then its words from the
/// program on when reserved words, wrappers or assignments come first. A
/// shell's `-c` code, `eval`'s joined words and wrapper carriers (`env -S`,
/// `flock -c`) are read in turn. `data`: the words are a `case` pattern, an
/// array's elements or arithmetic, which the shell does not run.
fn add_command(
    text: &str,
    words: &[&Word],
    data: bool,
    depth: usize,
    out: &mut Lines,
) -> Result<(), &'static str> {
    if data || words.is_empty() {
        return Ok(());
    }
    let mut commands = Vec::new();
    let mut carrier = Vec::new();
    let start = program(text, words, &mut commands, &mut carrier);
    let end = start.map_or(words.len(), |at| at + 1);
    // From the first wrapper on, an expansion or glob/brace may split into
    // other words or options (`env FOO=$x`, `env -{u,x}`, `flock $x`), or be
    // the program itself (`"$cmd"`, `re{boot,}`); assignments before it
    // (`FOO=$x reboot`, `FILES=*.rs cargo test`) are not expanded as commands.
    let first = commands.first().copied().unwrap_or(end);
    if expands(&words[first..end]) {
        return Err(EXPANDED);
    }
    if words[first..end].iter().any(|word| word.computed) {
        out.ask.get_or_insert(COMPUTED);
    }
    let line = |from: usize| {
        words[from..]
            .iter()
            .zip(from..)
            .map(|(word, at)| render(text, word, commands.contains(&at)))
            .collect::<Vec<_>>()
            .join(" ")
    };
    out.lines.push(line(0));
    for code in carrier {
        read_carrier(code, depth, false, out)?;
    }
    let Some(at) = start else {
        return Ok(());
    };
    if at > 0 {
        out.lines.push(line(at));
    }
    let word = words[at];
    let name = CommandName::new(&text[word.start..word.end], &word.value);
    if name.is(&["eval"]) {
        return scan_eval(&words[at + 1..], depth, out);
    }
    if name.is(PIPE_SHELL_NAMES) {
        return scan_shell(text, &name, &words[at + 1..], depth, out);
    }
    Ok(())
}

fn scan_eval(args: &[&Word], depth: usize, out: &mut Lines) -> Result<(), &'static str> {
    if expands(args) {
        return Err(EXPANDED);
    }
    if args.iter().any(|word| word.computed) {
        out.ask.get_or_insert(COMPUTED);
    }
    let code_words = match args.first() {
        Some(first) if first.value == "--" && !first.quoted => &args[1..],
        _ => args,
    };
    let joined = code_words
        .iter()
        .map(|word| word.value.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    if !joined.is_empty() {
        read_carrier(&joined, depth, false, out)?;
    }
    Ok(())
}

fn scan_shell(
    text: &str,
    name: &CommandName,
    args: &[&Word],
    depth: usize,
    out: &mut Lines,
) -> Result<(), &'static str> {
    let is_fish = name.is(&["fish"]);
    let (codes, check_end) = if is_fish {
        fish_code(args)
    } else {
        let (code, check_end) = shell_code(args);
        (code.into_iter().collect(), check_end)
    };
    if expands(&args[..check_end]) {
        return Err(EXPANDED);
    }
    // An expansion may be the code itself (`sh -c "$cmd"`) or options that
    // carry it (`sh $opts`), whose text is not known until the shell runs. A
    // word that starts with a process substitution names a file instead
    // (`bash <(curl ...)`), which the patterns ask about.
    if args
        .iter()
        .any(|word| word.computed && !text[word.start..].starts_with(['<', '>']))
    {
        out.ask.get_or_insert(COMPUTED);
    }
    // zsh's short forms (`for i (1) cmd`, `if [[ c ]] cmd`, `while c { cmd }`)
    // run commands that this bash reading does not find.
    if name.is(&["zsh"]) && !codes.is_empty() {
        out.ask.get_or_insert(ZSH);
    }
    for code in codes {
        read_carrier(code, depth, is_fish, out)?;
    }
    Ok(())
}
