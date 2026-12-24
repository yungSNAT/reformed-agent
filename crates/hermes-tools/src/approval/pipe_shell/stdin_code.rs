//! Whether a command runs its stdin as code, and whether input to it is whole.
//!
//! It reads names, not behaviour. Stdin is data when every program in the
//! command is known to leave it alone: a plain data reader, or a shell or an
//! interpreter given a script file. An inline program (`python3 -c`) may run
//! its stdin in more ways than a list can hold, so it counts as code. Any other command that names a shell or
//! an interpreter, or holds a word computed at run time, counts as code, so a
//! missed form asks too often. A program that starts a shell of its own
//! accord, named nowhere in the command, is out of scope.

use std::sync::LazyLock;

use regex::Regex;

use super::lexer::{tokens, Frame, Op, Token, Word};
use super::{file_name, is_assignment, PIPE_SHELL_NAMES};

/// Programs that run nothing named in their arguments, except in an option.
const DATA_READERS: &[&str] = &[
    "[",
    "base64",
    "cat",
    "cd",
    "cmp",
    "column",
    "comm",
    "cut",
    "date",
    "diff",
    "echo",
    "false",
    "fold",
    "grep",
    "head",
    "jq",
    "ls",
    "md5sum",
    "nl",
    "od",
    "paste",
    "printf",
    "pwd",
    "rev",
    "sha256sum",
    "sleep",
    "sort",
    "tac",
    "tail",
    "tee",
    "test",
    "tr",
    "true",
    "uniq",
    "wc",
    "xxd",
];

/// Programs that are data readers with these subcommands only.
const DATA_SUBCOMMANDS: &[(&str, &[&str])] = &[
    (
        "git",
        &[
            "add",
            "am",
            "apply",
            "commit",
            "diff",
            "hash-object",
            "log",
            "show",
            "status",
        ],
    ),
    ("npm", &["ci", "init", "install", "start", "test"]),
];

/// Names, besides [`PIPE_SHELL_NAMES`], of programs that run stdin as shell code or start a shell.
const OTHER_SHELLS: &[&str] = &[
    "mksh", "rbash", "nu", "xonsh", "shell", "su", "sudo", "doas", "runuser", "newgrp", "ssh",
    "eval", "script", "tmux", "screen", "chroot", "nsenter", "unshare", "busybox", "wsl", "xargs",
];

/// As [`OTHER_SHELLS`], but words too common to count anywhere except as the program.
const SHELL_PROGRAMS: &[&str] = &[".", "source", "at", "batch", "crontab", "parallel"];

const WINDOWS_SHELLS: &[&str] = &["cmd", "powershell", "pwsh"];

/// Interpreters that read a program on stdin. `r` is one only as the program.
const INTERPRETERS: &[&str] = &[
    "python",
    "pypy",
    "py",
    "ipython",
    "node",
    "nodejs",
    "deno",
    "bun",
    "tsx",
    "ruby",
    "irb",
    "perl",
    "php",
    "awk",
    "gawk",
    "mawk",
    "nawk",
    "lua",
    "luajit",
    "tclsh",
    "expect",
    "osascript",
    "rscript",
    "julia",
];

const PYTHONS: &[&str] = &["python", "pypy", "py", "ipython"];

/// How programs that take a script file read their short options: names, letters without a value
/// and letters with one. Any other option, such as one for an inline program, counts as unknown.
const SCRIPT_RUNNERS: &[(&[&str], &str, &str)] = &[
    (PIPE_SHELL_NAMES, "aehilnuvx", "o"),
    (&[".", "source"], "", ""),
    (PYTHONS, "bBdEIOPqRsSuvx.0123456789", "WX"),
    (&["perl"], "nplawsStTuUWX0123456789", "FIMm"),
    (&["ruby"], "alnpswWvS0123456789", "EFIr"),
    (&["node", "nodejs", "ts-node", "tsx"], "", "r"),
    (&["lua", "luajit", "osascript", "rscript", "julia"], "", "l"),
    (&["php"], "n", "dc"),
    (&["irb", "tclsh", "expect"], "", ""),
];

/// Python modules that read stdin as data.
const PYTHON_DATA_MODULES: &[&str] = &["base64", "json", "json.tool"];

/// Words before a program in the same command.
const STARTERS: &[&str] = &[
    "{", "}", "!", "if", "then", "elif", "else", "fi", "while", "until", "do", "done", "esac",
    "time", "coproc", "command", "builtin", "exec", "sudo", "doas", "--", "-p",
];

static SHELL: LazyLock<Regex> =
    LazyLock::new(|| name_pattern(&[PIPE_SHELL_NAMES, OTHER_SHELLS].concat()));
static WINDOWS_SHELL: LazyLock<Regex> = LazyLock::new(|| name_pattern(WINDOWS_SHELLS));
static INTERPRETER: LazyLock<Regex> = LazyLock::new(|| name_pattern(INTERPRETERS));
static PASSWORD_READER: LazyLock<Regex> = LazyLock::new(|| name_pattern(&["su", "ssh", "passwd"]));
/// These read a password from the terminal, and from any other stdin only when told to.
static TERMINAL_PASSWORD_READER: LazyLock<Regex> =
    LazyLock::new(|| name_pattern(&["sudo", "doas"]));
static PASSWORD_ON_STDIN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\s['"\\]*-(?:\w*S|-st)"#).expect("valid option pattern"));
/// Commands that may give a shell a terminal, or tell it that it has one.
static INTERACTIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\s\W*-(?:[a-z]*[it]|-interactive)|\b(?:script|expect|unbuffer|tmux|screen|socat)\b",
    )
    .expect("valid terminal pattern")
});

/// Any of `names` as a word, a path's last part or the value of a short option (`-Sbash`), with or
/// without a version. A file extension (`x.sh`) and a folder (`cmd/`) are not names.
fn name_pattern(names: &[&str]) -> Regex {
    Regex::new(&format!(
        r"(?i)(?:^|[^\w.]|(?:^|\s)-[a-z]+)(?:{})(?:$|[^a-z_/\\])",
        names.join("|")
    ))
    .expect("valid name pattern")
}

/// Whether `text` holds a name, whatever quotes or backslashes split it.
fn names(pattern: &Regex, text: &str) -> bool {
    let unquoted = text.replace(['\'', '"'], "");
    let unescaped = unquoted.replace("\\\n", "").replace('\\', "");
    [text, &unquoted, &unescaped]
        .iter()
        .any(|text| pattern.is_match(text))
}

/// Whether `command` holds a program that may read a password from its stdin, which is a terminal
/// or not.
pub(crate) fn reads_password(command: &str, from_terminal: bool) -> bool {
    names(&PASSWORD_READER, command)
        || (names(&TERMINAL_PASSWORD_READER, command)
            && (from_terminal || PASSWORD_ON_STDIN.is_match(command)))
}

/// Whether a shell in `command` may be interactive although its stdin is not a terminal.
pub(crate) fn may_be_interactive(command: &str) -> bool {
    INTERACTIVE.is_match(command)
}

/// Whether `text` names a shell or an interpreter.
fn names_a_runner(text: &str) -> bool {
    [&SHELL, &WINDOWS_SHELL, &INTERPRETER]
        .iter()
        .any(|pattern| names(pattern, text))
}

/// What a command does with its stdin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StdinUse {
    Data,
    /// An interpreter runs it as a program.
    Script,
    /// `cmd` or PowerShell runs it as commands.
    WindowsShell,
    /// Nothing names a shell, but a word known only at run time may be one.
    MaybeShell,
    /// A POSIX shell, or one that is not known, runs it as commands.
    Shell,
}

/// What `command` does with its stdin; the strictest use of any program in it.
pub(crate) fn stdin_use(command: &str) -> StdinUse {
    let tokens = tokens(command);
    if tokens.iter().any(|token| matches!(token, Token::Opaque)) {
        return StdinUse::Shell;
    }
    let commands = simple_commands(&tokens);
    let runs = |programs: &[&str]| {
        commands.iter().any(|words| {
            program_words(words)
                .first()
                .is_some_and(|program| programs.contains(&program_name(program).as_str()))
        })
    };
    let moved = runs(&["cd", "chdir", "pushd", "popd"]);
    if commands
        .iter()
        .all(|words| leaves_stdin_as_data(command, words, moved))
    {
        return StdinUse::Data;
    }
    let computed = tokens
        .iter()
        .any(|token| matches!(token, Token::Word(word) if word.computed || word.pattern));
    if names(&SHELL, command) || runs(SHELL_PROGRAMS) {
        StdinUse::Shell
    } else if computed {
        StdinUse::MaybeShell
    } else if names(&WINDOWS_SHELL, command) {
        StdinUse::WindowsShell
    } else if names(&INTERPRETER, command) || runs(&["r"]) {
        StdinUse::Script
    } else {
        StdinUse::Data
    }
}

/// The words of each simple command, without redirection targets and arithmetic.
fn simple_commands(tokens: &[Token]) -> Vec<Vec<&Word>> {
    let mut commands = Vec::new();
    let mut outer = Vec::new();
    let mut words = Vec::new();
    let mut target = false;
    let mut in_arithmetic = false;
    for token in tokens {
        match token {
            Token::Word(_) if target || in_arithmetic => target = false,
            Token::Word(word) => {
                if word.value == "{" && !word.quoted {
                    // A function's body starts after its name.
                    commands.push(std::mem::take(&mut words));
                }
                words.push(word);
            }
            Token::Op {
                op: Op::Pipe | Op::Terminator,
                ..
            } => {
                commands.push(std::mem::take(&mut words));
                target = false;
            }
            Token::Op { .. } => target = true,
            Token::Open { frame, arith, .. } => {
                if *frame == Frame::Subshell {
                    commands.push(std::mem::take(&mut words));
                }
                outer.push((std::mem::take(&mut words), target, in_arithmetic));
                (target, in_arithmetic) = (false, *arith);
            }
            Token::Close => {
                commands.push(std::mem::take(&mut words));
                (words, target, in_arithmetic) = outer.pop().unwrap_or_default();
            }
            Token::Body { .. } | Token::Opaque => {}
        }
    }
    commands.push(words);
    commands
}

/// `words` from the program on, after any assignments and [`STARTERS`].
fn program_words<'a, 'b>(words: &'b [&'a Word]) -> &'b [&'a Word] {
    let before = words
        .iter()
        .take_while(|word| is_assignment(&word.value) || STARTERS.contains(&word.value.as_str()))
        .count();
    &words[before..]
}

/// The file name of a program in lower case without `.exe`, or nothing when it is computed.
fn program_name(word: &Word) -> String {
    if word.computed || word.pattern {
        return String::new();
    }
    let name = file_name(&word.value).to_ascii_lowercase();
    name.strip_suffix(".exe").unwrap_or(&name).to_string()
}

/// Whether text may name stdin or a descriptor.
fn may_be_stdin(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    ["stdin", "/dev/", "/proc/", "fd"]
        .iter()
        .any(|part| text.contains(part))
}

/// Whether the simple command `words` of `command` is known to run none of its stdin. `moved`:
/// the command changes folder, so a relative path may be `/dev/stdin`.
fn leaves_stdin_as_data(command: &str, words: &[&Word], moved: bool) -> bool {
    let is_runner = |word: &Word| names_a_runner(&command[word.start..word.end]);
    let program = program_words(words);
    let before = &words[..words.len() - program.len()];
    // `BASH_ENV=/dev/stdin` and `PYTHONINSPECT=1` make a script's runner read stdin.
    let assigns_a_runner = before.iter().any(|word| {
        is_assignment(&word.value)
            && (may_be_stdin(&word.value)
                || word.value.to_ascii_lowercase().contains("inspect")
                || is_runner(word))
    });
    if assigns_a_runner {
        return false;
    }
    let Some((program, args)) = program.split_first() else {
        return true;
    };
    let name = program_name(program);
    let is_reader = DATA_READERS.contains(&name.as_str())
        || DATA_SUBCOMMANDS.iter().any(|(program, subcommands)| {
            *program == name
                && args
                    .first()
                    .is_some_and(|arg| subcommands.contains(&arg.value.as_str()))
        });
    if is_reader {
        // `sort --compress-program=bash`
        return !args
            .iter()
            .any(|arg| arg.value.starts_with('-') && is_runner(arg));
    }
    let unversioned = name.trim_end_matches(|c: char| c.is_ascii_digit() || ".-".contains(c));
    let Some(&(programs, flags, valued)) = SCRIPT_RUNNERS.iter().find(|(programs, ..)| {
        programs.contains(&name.as_str()) || programs.contains(&unversioned)
    }) else {
        return false;
    };
    // `BASH_ENV=${A}v/std$B bash x.sh`
    if before.iter().any(|word| word.computed) {
        return false;
    }
    let is_script = |word: &Word| !moved && is_script_file(command, word);
    if let (true, [module, tool, ..]) = (programs == PYTHONS, args) {
        if module.value == "-m" && PYTHON_DATA_MODULES.contains(&tool.value.as_str()) {
            return true;
        }
    }
    is_given_a_script(args, flags, valued, is_script)
}

/// Whether a shell or an interpreter called with `args`, its options read as [`SCRIPT_RUNNERS`]
/// says, runs a script file and leaves stdin alone.
fn is_given_a_script(
    args: &[&Word],
    flags: &str,
    valued: &str,
    is_script: impl Fn(&Word) -> bool,
) -> bool {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg.computed {
            return false;
        }
        let Some(letters) = arg.value.strip_prefix('-') else {
            return is_script(arg);
        };
        if letters.starts_with('-') {
            let known = ["-", "-login", "-norc", "-noprofile", "-posix"].contains(&letters);
            if known || (letters.contains('=') && !may_be_stdin(letters)) {
                continue;
            }
            return false;
        }
        let Some((at, letter)) = letters.char_indices().find(|(_, c)| !flags.contains(*c)) else {
            // Flags alone, or `-`, which is stdin.
            if letters.is_empty() {
                return false;
            }
            continue;
        };
        let attached = &letters[at + letter.len_utf8()..];
        let (value, computed) = if attached.is_empty() {
            let Some(next) = args.next() else {
                return false;
            };
            (next.value.as_str(), next.computed)
        } else {
            (attached, false)
        };
        if !valued.contains(letter)
            || computed
            || value.starts_with('-')
            || may_be_stdin(value)
            // zsh's `-o shin_stdin` reads stdin after the script.
            || (letter == 'o' && value != "pipefail")
        {
            return false;
        }
    }
    false
}

/// Whether `word` of `command` is a script file that cannot be stdin.
fn is_script_file(command: &str, word: &Word) -> bool {
    let value = word.value.to_ascii_lowercase();
    let name = file_name(&value);
    // `cat > x.sh; bash x.sh` runs its stdin.
    let is_written = || {
        let text = command.replace(['\'', '"'], "").to_ascii_lowercase();
        [">", "tee", "sort", "uniq", "xxd"]
            .iter()
            .any(|writer| text.contains(writer))
            && text.matches(name).count() > 1
    };
    !word.computed
        && !word.pattern
        && value.starts_with(|c: char| c.is_ascii_alphanumeric() || "./_~".contains(c))
        && !value.contains(';')
        && !may_be_stdin(&value)
        // In `/dev` and `/proc/self/fd`: `pts/0`, `0` and `tty`. On Windows: `con`.
        && !name.chars().all(|c| c.is_ascii_digit())
        && !name.starts_with("tty")
        && name != "con"
        && !is_written()
}

/// Whether a shell may run an earlier command in place of `input`: bash would expand a `!` outside
/// single quotes or a leading `^`, or `fc`, `r` in zsh and ksh, is a command.
pub(crate) fn replays_history(input: &str) -> bool {
    let tokens = tokens(input);
    let is_replay = |word: &&Word| {
        word.value
            .split_whitespace()
            .any(|word| matches!(word, "fc" | "r"))
    };
    let runs_replay = simple_commands(&tokens)
        .iter()
        .any(|words| match program_words(words) {
            [program, args @ ..] if program.value == "eval" => args.iter().any(is_replay),
            words => words.first().is_some_and(is_replay),
        });
    let text = input.strip_prefix("#!/").unwrap_or(input);
    // A quote left open by a comment or a here-document hides nothing on the next line.
    runs_replay
        || std::iter::once(text)
            .chain(text.lines())
            .any(expands_history)
}

/// Whether bash expands history in `text`, read from outside any quote.
fn expands_history(text: &str) -> bool {
    let mut quote = None;
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        match c {
            '\\' if quote != Some('\'') => {
                chars.next();
            }
            '\'' | '"' if quote == Some(c) => quote = None,
            '\'' | '"' if quote.is_none() => quote = Some(c),
            '!' if quote != Some('\'') => {
                let is_parameter = text[..at].ends_with('$') || text[..at].ends_with("${");
                let is_literal = chars.peek().is_none_or(|(_, next)| {
                    next.is_whitespace() || *next == '=' || (*next == '"' && quote == Some('"'))
                });
                if !is_parameter && !is_literal {
                    return true;
                }
            }
            _ => {}
        }
    }
    text.starts_with('^')
}

/// Whether a command that puts `input` to `input_use` has whole lines to run, so that what it runs
/// does not depend on input sent later. For a POSIX shell no quote, here-document, parenthesis,
/// pipe or compound command may stay open either. Control characters other than a newline are never
/// whole: a terminal's line editor acts on them, so the line that runs is not the text sent.
pub(crate) fn is_whole_input(input: &str, input_use: StdinUse) -> bool {
    let body = input.trim_end_matches('\n');
    if body.len() == input.len() || body.chars().any(|c| c.is_control() && c != '\n') {
        return false;
    }
    match input_use {
        StdinUse::WindowsShell => !body.ends_with(['^', '`']),
        StdinUse::Shell => !body.ends_with('\\') && leaves_a_shell_at_a_new_command(body),
        StdinUse::Data | StdinUse::Script | StdinUse::MaybeShell => !body.ends_with('\\'),
    }
}

/// Whether a word on the line after `body` is the first of a command of its own, outside any
/// compound command, in a reading the lexer is sure of.
fn leaves_a_shell_at_a_new_command(body: &str) -> bool {
    let probe = format!("{body}\n:");
    let tokens = tokens(&probe);
    let Some((Token::Word(last), before)) = tokens.split_last() else {
        return false;
    };
    let ended = matches!(
        before.last(),
        None | Some(
            Token::Close
                | Token::Op {
                    op: Op::Terminator,
                    ..
                }
        )
    );
    ended
        && last.start == body.len() + 1
        && !before.iter().any(|token| matches!(token, Token::Opaque))
        && closes_every_compound_command(before)
}

/// Whether `tokens` closes exactly the compound commands (`if`, `{`) it opens.
fn closes_every_compound_command(tokens: &[Token]) -> bool {
    let mut open = 0_usize;
    let mut at_command = true;
    for token in tokens {
        let word = match token {
            Token::Word(word) => word,
            Token::Op {
                op: Op::Redirect | Op::HereDoc | Op::HereString,
                ..
            } => {
                at_command = false;
                continue;
            }
            _ => {
                at_command = true;
                continue;
            }
        };
        let reserved = if at_command && !word.quoted {
            word.value.as_str()
        } else {
            ""
        };
        match reserved {
            "if" | "for" | "while" | "until" | "case" | "select" | "{" => open += 1,
            "fi" | "done" | "esac" | "}" if open == 0 => return false,
            "fi" | "done" | "esac" | "}" => open -= 1,
            _ => {}
        }
        at_command = matches!(
            reserved,
            "if" | "while" | "until" | "{" | "then" | "elif" | "else" | "do" | "!" | "time"
        );
    }
    open == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_form_has_its_stdin_use() {
        let table: [(StdinUse, &[&str]); 5] = [
            (
                StdinUse::Shell,
                &[
                    "bash",
                    "/bin/sh",
                    "b'a'sh -i",
                    r"ba\sh",
                    r"C:\msys\bin\bash.exe --login",
                    "bash-5.2",
                    "BASH",
                    "cd /srv && zsh",
                    "cat | bash",
                    "tee x; bash",
                    "bash < /dev/stdin",
                    "env FOO=1 bash -s arg",
                    "docker exec -i box sh",
                    "script -qc 'bash -i' /dev/null",
                    "nix-shell",
                    "ssh host",
                    "ssh host powershell",
                    "sudo -i",
                    "sudo -S systemctl restart nginx",
                    "python3 app.py; bash",
                    "xargs env",
                    // Computed.
                    "$SHELL",
                    "exec $SHELL",
                    "bash $script",
                    "bash *.sh",
                    "timeout 5 /bin/b?sh",
                    "env -S'${SHELL}'",
                    "A=/de; B=in; BASH_ENV=${A}v/std$B bash x.sh",
                    "sort -o q.sh; bash q.sh",
                    "uniq - q.sh; bash q.sh",
                    "sudo -s",
                    "sudo -p x bash",
                    "sudo bash",
                    "perl -e 'exec \"bash\"'",
                    "python3 -c 'import pty; pty.spawn(\"/bin/bash\")'",
                    "python3 -m xonsh",
                    "cat \"${x:-'a'}\"",
                    // Named in an assignment, an option or an argument.
                    "B=bash; timeout 5 $B",
                    "GIT_EDITOR=bash git commit",
                    "BASH_ENV=/dev/stdin bash x.sh",
                    "env -Sbash",
                    "env -vSbash",
                    "find /dev/null -exec bash \\;",
                    "sort --compress-program=bash",
                    "git bisect run bash",
                    "npm exec bash",
                    // Not a script file, or one that is stdin.
                    "bash +x",
                    "bash ''",
                    "bash -x",
                    "bash -o pipefail",
                    "bash -O extglob",
                    "bash -o",
                    "bash -o shin_stdin x.sh",
                    "bash -o -x x.sh",
                    "bash -xs x.sh",
                    "bash --rcfile x",
                    "bash -",
                    "bash 'a;b'",
                    "bash /dev/stdin",
                    "bash /./dev/stdin",
                    "bash 0",
                    "bash pts/0",
                    "bash tty",
                    "bash con",
                    "cd /dev && bash stdin",
                    "cd build && bash x.sh",
                    "pushd build; bash x.sh",
                    "cat > x.sh; bash x.sh",
                    "tee ./'x'.sh && bash x.sh",
                    // `source` and `.` wherever a command starts.
                    "source /dev/stdin",
                    ". /proc/self/fd/0",
                    "{ . /dev/stdin; }",
                    "(. /dev/stdin)",
                    "f() { . /dev/stdin; }; f",
                    "command . /dev/stdin",
                    "command -p . /dev/stdin",
                    "builtin source /dev/stdin",
                    "if . /dev/stdin; then ls; fi",
                    "ls > x | . /dev/stdin",
                    "at now",
                ],
            ),
            (
                StdinUse::MaybeShell,
                &[
                    "A=1 $program",
                    "./serve > $LOG",
                    "./run $((1+2))",
                    "gh api --input - repos/$OWNER/x",
                    "python3 -c \"$X\"",
                ],
            ),
            (
                StdinUse::WindowsShell,
                &["cmd /k", "powershell", "pwsh -NoProfile", "cmd.exe; python"],
            ),
            (
                StdinUse::Script,
                &[
                    "python3 -c 'exec(input())'",
                    "python3 -c 'import ast, sys; print(ast.literal_eval(sys.stdin.read()))'",
                    "perl -ne 'print if /x/'",
                    "python3 -c 'print(1)' -i",
                    "node -e 'run()'",
                    "perl -MJSON -lne 'print' x",
                    "php -r 'run();'",
                    "perl -ne 'print qx($_)'",
                    "ruby -e 'binding.irb'",
                    "python3 -c 'import subprocess; print(subprocess.getoutput(input()))'",
                    "python3 -c 'breakpoint()'",
                    "php -r 'echo shell_exec(fgets(STDIN));'",
                    "lua -e 'dofile()'",
                    "awk '{ system($0) }'",
                    "python3 -m http.server",
                    "python3 -c 'import code; code.interact()'",
                    "node -e 'require(\"repl\").start()'",
                    "ruby -e 'exec(gets)'",
                    "python3",
                    "python3.12 -i",
                    "python3 -i app.py",
                    "python3 -ui app.py",
                    "/usr/bin/python3 -",
                    "python3 -u -",
                    "python3 -W ignore",
                    "python3 -W - app.py",
                    "python3 -W",
                    "python3 -c",
                    "python3 -m code",
                    "python3 -mpdb app.py",
                    "python3 -m runpy /dev/stdin",
                    "PYTHONINSPECT=1 python3 app.py",
                    "node",
                    "node --require=/dev/stdin app.js",
                    "node --interactive app.js",
                    "node -r ./hook",
                    "perl -de1",
                    "perl -I lib",
                    "lua -e x=1 -",
                    "deno repl",
                    "deno run -",
                    "timeout 60 ruby",
                    "python3 && ls",
                    "R --no-save",
                    "cd app && python3 app.py",
                ],
            ),
            (
                StdinUse::Data,
                &[
                    "",
                    "cat",
                    "./deploy",
                    "./deploy.sh",
                    "go run ./cmd/server",
                    "npm init",
                    "git commit -F - bash.md",
                    "grep ssh",
                    "grep -r bash src",
                    r"tr -d '\r'",
                    "tail -f /var/log/bash.log",
                    "tail -f $LOG",
                    "head -n $((1+2)) x",
                    "cd $APP && npm start",
                    "PORT=$PORT npm start",
                    "{ cat; }",
                    "if true; then cat; fi",
                    "python3 app.py",
                    "python3 -u app.py",
                    "sudo tee /etc/systemd/system/x.service",
                    "python3 src/processor.py",
                    "bash scripts/dev.sh",
                    "py -3 app.py",
                    "python3 -W ignore -Xdev app.py",
                    "python3 app.py $(date)",
                    "python3 app.py > app.log",
                    "python3 m.py migrate && python3 m.py serve",
                    "python3 -m json.tool --indent 2",
                    "node server.js",
                    "node --max-old-space-size=4096 server.js",
                    "bash ./install.sh",
                    "bash -eu -- install.sh",
                    "bash -euo pipefail install.sh",
                    "bash --login install.sh",
                    "source venv/bin/activate && python app.py",
                ],
            ),
        ];
        for (expected, commands) in table {
            for command in commands {
                assert_eq!(stdin_use(command), expected, "{command}");
            }
        }
    }

    #[test]
    fn password_readers_are_found_by_name() {
        for command in [
            "ssh host",
            "/usr/bin/sudo -S x",
            "su - bob",
            "doas x",
            "passwd bob",
        ] {
            assert!(reads_password(command, true), "{command}");
            let on_stdin = command != "doas x";
            assert_eq!(reads_password(command, false), on_stdin, "{command}");
        }
        for command in ["cat x_su", "bash", "ls sudoers ssh/"] {
            assert!(!reads_password(command, true), "{command}");
        }
        for command in ["sudo tee x", "sudo -u bob tee S"] {
            assert!(!reads_password(command, false), "{command}");
        }
        for command in ["sudo '-S' x", "sudo -kS x", "sudo --stdin x"] {
            assert!(reads_password(command, false), "{command}");
        }
    }

    #[test]
    fn whole_lines_are_whole_input() {
        for input in [
            "\n",
            "ls\n",
            "echo 'a b' && ls\n\n",
            "cat <<EOF\nhi\nEOF\n",
            "for f in *; do if ! test -f $f; then echo $f; fi; done\n",
            "f() { case $1 in a) ls;; esac; }\n",
            "echo if {\n",
            "(cd x; ls)\n",
            "# it's a comment\n",
        ] {
            assert!(is_whole_input(input, StdinUse::Shell), "{input:?}");
        }
        assert!(is_whole_input("print('it\\'s'\n", StdinUse::Script));
        for input in [
            "if (Test-Path x) { ls }\n",
            "if exist x del x\n",
            "cd C:\\\n",
            "echo don't\n",
        ] {
            assert!(is_whole_input(input, StdinUse::WindowsShell), "{input:?}");
        }
        assert!(is_whole_input("{\"a\": [\n", StdinUse::MaybeShell));
    }

    #[test]
    fn a_shell_is_interactive_only_with_an_option_or_a_terminal() {
        for command in [
            "bash -i",
            "bash -li",
            "ssh -tt host",
            "script -qc bash x",
            "bash '-i'",
        ] {
            assert!(may_be_interactive(command), "{command}");
        }
        for command in ["bash", "bash -s", "sudo bash", "ssh host 'bash -s'"] {
            assert!(!may_be_interactive(command), "{command}");
        }
    }

    #[test]
    fn input_that_later_input_can_change_is_not_whole() {
        for input in [
            "",
            "rm -rf ",
            "rm \\\n",
            "echo 'open\n",
            "echo \"open\n",
            "cat <<EOF\nhi\n",
            "(ls\n",
            "echo $(ls\n",
            "ls |\n",
            "for f in *; do\n",
            "{ ls\n",
            "} | bash\n",
            "done | bash\n",
            "cat <<$X\nhi\n$X\n",
            "r\u{8}m\n",
            "shutd\t\n",
            "ls\r\n",
        ] {
            assert!(!is_whole_input(input, StdinUse::Shell), "{input:?}");
        }
        for input in ["shutil.", "shutil.\\\n", "x\t\n"] {
            assert!(!is_whole_input(input, StdinUse::Script), "{input:?}");
        }
        for input in ["del x", "rd ^\n", "rm `\n", "de\u{8}l\n"] {
            assert!(!is_whole_input(input, StdinUse::WindowsShell), "{input:?}");
        }
    }

    #[test]
    fn history_replay_is_found() {
        for input in [
            "!!\n",
            "ls; !git\n",
            "echo \"it's !!\"\n",
            "echo '\\'!!\n",
            "echo {!!}\n",
            "echo \"a\nit's !!\"\n",
            "# it's\n!!\n",
            "^soft^hard\n",
            "ls\n^soft^hard\n",
            "fc -s\n",
            "ls && command fc -s\n",
            "eval fc -s\n",
            "eval 'fc -s'\n",
            "r\n",
        ] {
            assert!(replays_history(input), "{input:?}");
        }
        for input in [
            "ls\n",
            "",
            "#!/bin/sh\nls\n",
            "if ! test a != b; then echo hi! ; fi\n",
            "echo \"done!\"\n",
            "awk '!seen[$0]++' x\n",
            "echo \\!x $! ${!name} a^b\n",
            "grep fc r\n",
            "eval ls\n",
        ] {
            assert!(!replays_history(input), "{input:?}");
        }
    }

    #[test]
    fn lexer_and_program_name_edge_cases() {
        assert!(!replays_history("cat <<EOF\nhi\nEOF\n"));
        assert!(!replays_history("cat <<$X\nhi\n$X\n"));
        assert!(replays_history("f() { fc; }"));
        assert!(!replays_history("echo \"{\" fc"));
        assert_ne!(stdin_use("${dir}/cat"), StdinUse::Data);
        assert_ne!(stdin_use("*/cat"), StdinUse::Data);
        assert_eq!(stdin_use("bash -o errexit script.sh"), StdinUse::Shell);
        assert!(is_whole_input("echo hi > if\n", StdinUse::Shell));
    }
}
