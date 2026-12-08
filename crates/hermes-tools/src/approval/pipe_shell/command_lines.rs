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
//! `su -c`, `flock -c`, `env -S`, the code `eval` joins from its words and
//! code a shell reads from a here-document.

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
    /// Options after which no program runs: a lookup (`sudo -l`), a reattach
    /// (`screen -r name`) or `env -S`, whose text is the command itself.
    query_short: &'static str,
    query_long: &'static [&'static str],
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
        query_short: "S",
        query_long: &["split-string"],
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
    // Its words joined are code; read as words, `eval reboot` at least.
    bare!("eval"),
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
    /// nothing.
    fn program(&self, words: &[&Word], mut at: usize) -> Option<usize> {
        let mut positionals = self.positionals;
        while let Some(word) = words.get(at) {
            // A bare `-` is `env -i`; to the others it is a program or a
            // positional.
            let flag = word.value.strip_prefix('-');
            match flag.filter(|flag| !flag.is_empty() || self.name == "env") {
                // `--` ends the options, not the positionals: `flock -- file cmd`.
                Some("-") => return Some(at + 1 + positionals),
                Some(flag) => at += 1 + self.option(flag)?,
                None if positionals > 0 => {
                    positionals -= 1;
                    at += 1;
                }
                None => break,
            }
        }
        Some(at)
    }

    /// How many words option `-<flag>` takes after it; `None` when it makes
    /// the wrapper run nothing.
    fn option(&self, flag: &str) -> Option<usize> {
        if let Some(long) = flag.strip_prefix('-') {
            let name = long.split_once('=').map_or(long, |(name, _)| name);
            if self.query_long.contains(&name) {
                return None;
            }
            let valued = !long.contains('=') && self.long.contains(&name);
            return Some(usize::from(valued));
        }
        if self.name == "screen" && screen_lists(flag, self.short) {
            return None;
        }
        for (at, letter) in flag.char_indices() {
            if self.query_short.contains(letter) {
                return None;
            }
            if self.short.contains(letter) {
                // A valued letter takes the rest of the word, or the next word.
                return Some(usize::from(at + letter.len_utf8() == flag.len()));
            }
        }
        Some(0)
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

/// The code word of a shell's `-c`: the first word after all its options, as
/// shells keep reading options after `-c` (`sh -c -x 'reboot'`); `+c` sets it
/// too, and each `o` or `O` in a bundle, `--rcfile` and `--init-file` take a
/// value word. Any bundle holding `c` counts, as the shells' alphabets differ
/// (`zsh -Gc`).
fn shell_code<'w>(args: &[&'w Word]) -> Option<&'w str> {
    let (mut at, mut code) = (0, false);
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
            at += letters.matches(['o', 'O']).count();
        }
    }
    args.get(at)
        .copied()
        .filter(|_| code)
        .map(|word| word.value.as_str())
}

/// fish's code: the value of each short bundle holding `c` or `C` (the rest
/// of the word, else the next word) and of each `--command` or
/// `--init-command`, abbreviated as getopt allows (after `=`, else the next
/// word).
fn fish_code<'w>(args: &[&'w Word]) -> Vec<&'w str> {
    args.iter()
        .copied()
        .enumerate()
        .filter_map(|(at, word)| {
            let next = args.get(at + 1).copied().map(|next| next.value.as_str());
            if let Some(long) = word.value.strip_prefix("--") {
                let (name, code) = long
                    .split_once('=')
                    .map_or((long, None), |(name, code)| (name, Some(code)));
                let named = !name.is_empty()
                    && ("command".starts_with(name) || "init-command".starts_with(name));
                return named.then(|| code.or(next)).flatten();
            }
            let letters = word.value.strip_prefix('-')?;
            let rest = &letters[letters.find(['c', 'C'])? + 1..];
            Some(rest).filter(|rest| !rest.is_empty()).or(next)
        })
        .collect()
}

fn reserved(word: &Word) -> bool {
    !word.quoted && RESERVED.contains(&word.value.as_str())
}

/// The index of the program `words` run, past assignments, reserved words
/// and wrappers, with each wrapper's and the program's index in `commands`;
/// `None` when no program runs.
fn program(text: &str, words: &[&Word], commands: &mut Vec<usize>) -> Option<usize> {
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
            Some(wrapper) => at = wrapper.program(words, at + 1)?,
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
    /// The next word is a redirection's target, a here-document's delimiter
    /// or a here-string's text.
    skip: bool,
    /// The frame it is read in; `None` at the top.
    frame: Option<Frame>,
    /// The frame is an array's elements (`a=(*.txt)`), which do not run.
    array: bool,
    /// The frame is arithmetic, whose words do not run.
    arith: bool,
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

/// Whether a word other than an assignment holds a glob or brace.
fn expands(text: &str, words: &[&Word]) -> bool {
    words
        .iter()
        .any(|word| word.pattern && !is_assignment(&text[word.start..word.end]))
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
    read(command, 0, &mut out)?;
    Ok(out)
}

fn read(text: &str, depth: usize, out: &mut Lines) -> Result<(), &'static str> {
    let tokens = complete_tokens(text).ok_or(UNREADABLE)?;
    let mut current = Simple::default();
    let mut outer = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        match token {
            Token::Word(word) => {
                if !std::mem::take(&mut current.skip) {
                    current.words.push(word);
                }
            }
            Token::Op {
                op: Op::Pipe | Op::Terminator,
                ..
            } => {
                current.skip = false;
                let words = std::mem::take(&mut current.words);
                let data = current.array || ends_pattern(text, &tokens[index..]);
                add_command(text, &words, data, depth, out)?;
            }
            Token::Op { .. } => current.skip = true,
            // Arithmetic frames are read too: bash runs `((reboot) )` as
            // subshells, and arithmetic words match no pattern.
            Token::Open { frame, arith, at } => outer.push(std::mem::replace(
                &mut current,
                Simple {
                    frame: Some(*frame),
                    array: *frame == Frame::Subshell && text[..*at].ends_with('='),
                    arith: *arith,
                    ..Simple::default()
                },
            )),
            Token::Close => {
                let inner = std::mem::replace(&mut current, outer.pop().unwrap_or_default());
                if inner.frame == Some(Frame::Subshell) && inner.words.is_empty() {
                    // `f()`: the words before it are a function's header
                    // (anything else is a syntax error); its body follows.
                    current.words.clear();
                }
                // Arithmetic words are data (`$(( $n + 1 ))`), unless bash
                // reads the text as subshells after all (`(($cmd) )`), which
                // the lexer marks opaque next.
                let arith = inner.arith && !matches!(tokens.get(index + 1), Some(Token::Opaque));
                add_command(text, &inner.words, inner.array || arith, depth, out)?;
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

/// Adds one simple command's lines: its words, then its words from the
/// program on when reserved words, wrappers or assignments come first. A
/// shell's `-c` code is read in turn. `data`: the words are a `case`
/// pattern, an array's elements or arithmetic, which the shell does not
/// expand into a command.
fn add_command(
    text: &str,
    words: &[&Word],
    data: bool,
    depth: usize,
    out: &mut Lines,
) -> Result<(), &'static str> {
    if words.is_empty() {
        return Ok(());
    }
    let mut commands = Vec::new();
    let start = program(text, words, &mut commands);
    let end = start.map_or(words.len(), |at| at + 1);
    if !data && expands(text, &words[..end]) {
        return Err(EXPANDED);
    }
    // From the first wrapper on, an expansion may split into other words or
    // options (`env FOO=$x`, `flock $x`), or be the program itself (`"$cmd"`);
    // assignments before it (`FOO=$x reboot`) are not split.
    let first = commands.first().copied().unwrap_or(end);
    if !data && words[first..end].iter().any(|word| word.computed) {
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
    let Some(at) = start else {
        return Ok(());
    };
    if at > 0 {
        out.lines.push(line(at));
    }
    let word = words[at];
    let name = CommandName::new(&text[word.start..word.end], &word.value);
    if !name.is(PIPE_SHELL_NAMES) {
        return Ok(());
    }
    let args = &words[at + 1..];
    if expands(text, args) {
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
    let codes = if name.is(&["fish"]) {
        fish_code(args)
    } else {
        shell_code(args).into_iter().collect()
    };
    // zsh's short forms (`for i (1) cmd`, `if [[ c ]] cmd`, `while c { cmd }`)
    // run commands that this bash reading does not find.
    if name.is(&["zsh"]) && !codes.is_empty() {
        out.ask.get_or_insert(ZSH);
    }
    for code in codes {
        if depth == MAX_CARRIER_DEPTH {
            return Err(TOO_DEEP);
        }
        read(code, depth + 1, out)?;
    }
    Ok(())
}
