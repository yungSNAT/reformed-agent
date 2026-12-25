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

use super::lexer::{complete_tokens, tokens, Frame, Op, Token, Word};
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
    "ts-node",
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
    (PIPE_SHELL_NAMES, "aehlnuvx", "o"),
    (&[".", "source"], "", ""),
    (PYTHONS, "bBdEIOPqRsSuvx.0123456789", "WX"),
    (&["perl"], "nplawsStTuUWX0123456789", ""),
    (&["ruby"], "alnpswWvS0123456789", "EF"),
    (&["node", "nodejs", "ts-node", "tsx"], "", ""),
    (&["lua", "luajit", "osascript", "rscript", "julia"], "", ""),
    (&["php"], "n", ""),
    (&["irb", "tclsh", "expect"], "", ""),
];

/// Environment variables that make a shell or runtime load hook code or inline options.
const CODE_LOADING_ENV_VARS: &[&str] = &[
    "bash_env",
    "env",
    "cdpath",
    "prompt_command",
    "ps4",
    "node_options",
    "node_path",
    "rubyopt",
    "rubylib",
    "perl5opt",
    "perlopt",
    "perl5lib",
    "pythonstartup",
    "pythonpath",
    "zdotdir",
    "ld_preload",
    "ld_library_path",
    "dyld_insert_libraries",
    "dyld_library_path",
    "php_ini_scan_dir",
    "phprc",
    "lua_init",
    "lua_init_5_1",
    "lua_init_5_2",
    "lua_init_5_3",
    "lua_init_5_4",
    "lua_path",
    "lua_cpath",
    "perllib",
    "perl5db",
    "ld_audit",
    "dyld_force_flat_namespace",
    "dyld_framework_path",
    "pythonhome",
    "pythonuserbase",
    "rubypath",
    "shellopts",
    "bashopts",
    "ifs",
    "git_editor",
    "git_pager",
    "git_sequence_editor",
    "git_external_diff",
    "git_ssh_command",
    "git_exec_path",
    "editor",
    "visual",
    "pager",
    "npm_config_script_shell",
    "npm_config_node_options",
    "git_dir",
    "git_common_dir",
    "git_work_tree",
    "git_ssh",
    "r_profile",
    "r_profile_user",
    "r_environ",
    "r_environ_user",
    "awkpath",
    "tcllibpath",
    "fpath",
    "lua_init_5_5",
    "git_askpass",
    "git_proxy_command",
    "awklibpath",
    "lua_path_5_2",
    "lua_path_5_3",
    "lua_path_5_4",
    "lua_path_5_5",
    "lua_cpath_5_2",
    "lua_cpath_5_3",
    "lua_cpath_5_4",
    "lua_cpath_5_5",
];

/// Long options on data readers that can invoke another program.
const READER_EXEC_FLAGS: &[&str] = &[
    "--compress-program",
    "--script-shell",
    "--exec",
    "--shell",
    "--pager",
    "--editor",
    "--node-options",
    "--userconfig",
    "--globalconfig",
];

/// Commands that may write or copy files whose names could later be executed.
const FILE_WRITERS: &[&str] = &["tee", "sort", "uniq", "xxd"];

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
        r"(?i)\s\W*-(?:[a-z]*[it]|-interactive)|\b(?:script|expect|unbuffer|tmux|screen|socat)\b|\bpty\.spawn\b",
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

fn has_flag_expansion(command: &str) -> bool {
    command.contains("$'") || command.contains("$(") || command.contains('`')
}

/// Whether `command` holds a program that may read a password from its stdin, which is a terminal
/// or not.
pub(crate) fn reads_password(command: &str, from_terminal: bool) -> bool {
    names(&PASSWORD_READER, command)
        || (names(&TERMINAL_PASSWORD_READER, command)
            && (from_terminal
                || names(&PASSWORD_ON_STDIN, command)
                || command.contains('$')
                || command.contains('`')))
}

/// Whether a shell in `command` may be interactive although its stdin is not a terminal.
pub(crate) fn may_be_interactive(command: &str) -> bool {
    names(&INTERACTIVE, command) || (names(&SHELL, command) && has_flag_expansion(command))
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum DataCheck {
    Data,
    Unknown,
    ExecutesHook,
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
    let writes = written_targets(&tokens, &commands);
    let mut all_data = true;
    let mut non_interpreter_hook = false;
    for words in &commands {
        match check_stdin_data(command, words, moved, &writes) {
            DataCheck::Data => {}
            DataCheck::Unknown => all_data = false,
            DataCheck::ExecutesHook => {
                all_data = false;
                if !is_interpreter_command(words) {
                    non_interpreter_hook = true;
                }
            }
        }
    }
    if all_data {
        return StdinUse::Data;
    }
    let computed = tokens
        .iter()
        .any(|token| matches!(token, Token::Word(word) if word.computed || word.pattern));
    if names(&SHELL, command) || runs(SHELL_PROGRAMS) || non_interpreter_hook {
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
    ["stdin", "/dev/", "/proc/", "fd", "php://"]
        .iter()
        .any(|part| text.contains(part))
}

fn normalised_file_name(path: &str) -> String {
    file_name(path)
        .trim_end_matches(['.', ' '])
        .to_ascii_lowercase()
}

/// Targets written by redirections or file-writing commands, plus whether any target is computed
/// or a glob pattern that could match a script file executed later.
struct WrittenTargets {
    ambiguous: bool,
    names: Vec<String>,
}

fn written_targets(tokens: &[Token], commands: &[Vec<&Word>]) -> WrittenTargets {
    let mut ambiguous = false;
    let mut names = Vec::new();
    let mut expect_redirect = false;
    let mut outer_redirect = Vec::new();
    for token in tokens {
        match token {
            Token::Op {
                op: Op::Redirect, ..
            } => expect_redirect = true,
            Token::Open { .. } => {
                if expect_redirect {
                    ambiguous = true;
                }
                outer_redirect.push(expect_redirect);
                expect_redirect = false;
            }
            Token::Close => {
                expect_redirect = outer_redirect.pop().unwrap_or(false);
            }
            Token::Word(word) if expect_redirect => {
                expect_redirect = false;
                if word.computed || word.pattern {
                    ambiguous = true;
                } else {
                    names.push(normalised_file_name(&word.value));
                }
            }
            _ => expect_redirect = false,
        }
    }
    for words in commands {
        let mut i = 0;
        while i < words.len() {
            let v = words[i].value.as_str();
            if is_assignment(v)
                || (STARTERS.contains(&v) && !super::LAUNCHERS.iter().any(|(l, _, _)| *l == v))
            {
                i += 1;
            } else {
                break;
            }
        }
        let Some(first) = words.get(i) else {
            continue;
        };
        let first_name = program_name(first);
        let writer_positions: Vec<usize> = if FILE_WRITERS.contains(&first_name.as_str()) {
            vec![i]
        } else if super::LAUNCHERS.iter().any(|(l, _, _)| *l == first_name) {
            words[i + 1..]
                .iter()
                .enumerate()
                .filter(|(_, w)| FILE_WRITERS.contains(&program_name(w).as_str()))
                .map(|(off, _)| i + 1 + off)
                .collect()
        } else {
            Vec::new()
        };
        for pos in writer_positions {
            let prog = program_name(words[pos]);
            for arg in &words[pos + 1..] {
                if arg.computed || arg.pattern {
                    ambiguous = true;
                } else if prog == "sort" && arg.value.starts_with('-') {
                    if let Some((opt, out)) = arg.value.split_once('=') {
                        let opt = opt.to_ascii_lowercase();
                        if opt.starts_with("--o") && "--output".starts_with(&opt) && !out.is_empty()
                        {
                            names.push(normalised_file_name(out));
                        }
                    } else if let Some(flags) =
                        arg.value.strip_prefix('-').filter(|f| !f.starts_with('-'))
                    {
                        if let Some((_, out)) = flags.split_once('o') {
                            if !out.is_empty() {
                                names.push(normalised_file_name(out));
                            }
                        }
                    }
                } else if !arg.value.starts_with('-') {
                    names.push(normalised_file_name(&arg.value));
                }
            }
        }
    }
    WrittenTargets { ambiguous, names }
}

/// Whether the simple command `words` of `command` is known to run none of its stdin. `moved`:
/// the command changes folder, so a relative path may be `/dev/stdin`.
fn is_interpreter_command(words: &[&Word]) -> bool {
    program_words(words).first().is_some_and(|program| {
        let name = program_name(program);
        let unversioned = name.trim_end_matches(|c: char| c.is_ascii_digit() || ".-".contains(c));
        name == "r" || INTERPRETERS.contains(&name.as_str()) || INTERPRETERS.contains(&unversioned)
    })
}

fn is_code_loading_env_key(raw_key: &str) -> bool {
    let key = raw_key
        .strip_suffix('+')
        .unwrap_or(raw_key)
        .to_ascii_lowercase();
    key.contains("inspect")
        || CODE_LOADING_ENV_VARS.contains(&key.as_str())
        || key == "git_config"
        || (key.starts_with("git_config_") && key != "git_config_nosystem")
        || key.starts_with("npm_config_")
}

fn is_code_loading_assignment(word: &Word) -> bool {
    if !is_assignment(&word.value) {
        return false;
    }
    let raw_key = word.value.split_once('=').map_or("", |(k, _)| k);
    may_be_stdin(&word.value) || is_code_loading_env_key(raw_key)
}

fn executes_hook_words(words: &[&Word]) -> bool {
    let mut i = 0;
    while i < words.len() {
        let value = words[i].value.as_str();
        if is_assignment(value) {
            if is_code_loading_assignment(words[i]) {
                return true;
            }
            i += 1;
            continue;
        }
        if STARTERS.contains(&value) && !super::LAUNCHERS.iter().any(|(l, _, _)| *l == value) {
            i += 1;
            continue;
        }
        break;
    }
    let Some((first, rest)) = words[i..].split_first() else {
        return false;
    };
    let name = program_name(first);
    if matches!(
        name.as_str(),
        "export" | "declare" | "typeset" | "local" | "readonly"
    ) {
        return rest.iter().any(|w| {
            is_code_loading_assignment(w)
                || (!w.value.starts_with('-') && is_code_loading_env_key(&w.value))
        });
    }
    if super::LAUNCHERS.iter().any(|(l, _, _)| *l == name) {
        for (offset, word) in words[i..].iter().enumerate() {
            if is_code_loading_assignment(word) {
                return true;
            }
            let wname = program_name(word);
            let tail = &words[i + offset + 1..];
            if wname == "env" {
                // Inspect `env`'s own flags before any wrapped command (stops before
                // known command names so `env FOO=1 grep -C 3` / `sort -S 1k` stay clean).
                let mut skip_next = false;
                for arg in tail {
                    if skip_next {
                        skip_next = false;
                        continue;
                    }
                    let aname = program_name(arg);
                    if DATA_READERS.contains(&aname.as_str())
                        || matches!(aname.as_str(), "git" | "npm")
                        || super::LAUNCHERS.iter().any(|(l, _, _)| *l == aname)
                    {
                        break;
                    }
                    let v = arg.value.as_str();
                    if v == "--" {
                        break;
                    }
                    if v.starts_with("--s")
                        || v.starts_with("--c")
                        || (v.starts_with('-') && !v.starts_with("--") && v.contains(['S', 'C']))
                    {
                        return true;
                    }
                    if !v.contains('=')
                        && (v.starts_with("--u")
                            || v.starts_with("--a")
                            || v.strip_prefix('-')
                                .and_then(|s| s.strip_suffix('u'))
                                .is_some_and(|prefix| {
                                    prefix.bytes().all(|b| matches!(b, b'i' | b'0' | b'v'))
                                }))
                    {
                        skip_next = true;
                    }
                }
            } else if executes_hook_program(&wname, tail) {
                return true;
            }
        }
        return false;
    }
    executes_hook_program(&name, rest)
}

fn executes_hook_program(name: &str, args: &[&Word]) -> bool {
    if name == "git" {
        let safe_first = args.first().is_some_and(|a| {
            DATA_SUBCOMMANDS
                .iter()
                .any(|(p, subs)| *p == "git" && subs.contains(&a.value.as_str()))
        });
        if !safe_first
            && args
                .iter()
                .any(|a| matches!(a.value.as_str(), "am" | "apply"))
        {
            return true;
        }
        if args.iter().any(|arg| {
            let v = arg.value.as_str();
            let opt = v.split_once('=').map_or(v, |(k, _)| k).to_ascii_lowercase();
            v == "-c"
                || (v.starts_with("-c") && v.contains('='))
                || v.starts_with("-C")
                || matches!(
                    opt.as_str(),
                    "--config-env" | "--exec-path" | "--git-dir" | "--work-tree"
                )
                || opt.starts_with("--ext-d")
                || opt.starts_with("--textc")
        }) {
            return true;
        }
    }
    if !DATA_READERS.contains(&name) && !matches!(name, "npm" | "git") {
        return false;
    }
    args.iter().any(|arg| {
        let value = arg.value.as_str();
        if !value.starts_with('-') {
            return false;
        }
        let opt = value
            .split_once('=')
            .map_or(value, |(k, _)| k)
            .to_ascii_lowercase();
        (name == "sort" && opt.starts_with("--co"))
            || (name == "npm"
                && (value.starts_with("-C")
                    || opt.starts_with("--scr")
                    || opt == "--git"
                    || opt.starts_with("--pref")))
            || (opt.len() >= 5 && READER_EXEC_FLAGS.iter().any(|f| f.starts_with(&opt)))
    })
}

fn check_stdin_data(
    command: &str,
    words: &[&Word],
    moved: bool,
    writes: &WrittenTargets,
) -> DataCheck {
    if executes_hook_words(words) {
        return DataCheck::ExecutesHook;
    }
    let is_runner = |word: &Word| names_a_runner(&command[word.start..word.end]);
    let program = program_words(words);
    let before = &words[..words.len() - program.len()];
    if before
        .iter()
        .any(|word| is_assignment(&word.value) && is_runner(word))
    {
        return DataCheck::Unknown;
    }
    let Some((program, args)) = program.split_first() else {
        return DataCheck::Data;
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
        let has_runner_or_computed_flag = args.iter().any(|arg| {
            (matches!(name.as_str(), "sort" | "npm" | "git")
                && arg.computed
                && (arg.value.is_empty() || arg.value.starts_with('-')))
                || (arg.value.starts_with('-') && is_runner(arg))
        });
        return if has_runner_or_computed_flag {
            DataCheck::Unknown
        } else {
            DataCheck::Data
        };
    }
    let unversioned = name.trim_end_matches(|c: char| c.is_ascii_digit() || ".-".contains(c));
    let Some(&(programs, flags, valued)) = SCRIPT_RUNNERS.iter().find(|(programs, ..)| {
        programs.contains(&name.as_str()) || programs.contains(&unversioned)
    }) else {
        return DataCheck::Unknown;
    };
    // `BASH_ENV=${A}v/std$B bash x.sh`
    if before.iter().any(|word| word.computed) {
        return DataCheck::Unknown;
    }
    let is_script = |word: &Word| !moved && is_script_file(command, word, writes);
    if let (true, [module, tool, ..]) = (programs == PYTHONS, args) {
        if module.value == "-m" && PYTHON_DATA_MODULES.contains(&tool.value.as_str()) {
            let root = tool.value.split('.').next().unwrap_or(&tool.value);
            let module_file = format!("{root}.py");
            let shadowed = moved
                || writes.ambiguous
                || writes
                    .names
                    .iter()
                    .any(|w| w == &module_file || w == "__init__.py" || w == "__main__.py");
            if !shadowed {
                return DataCheck::Data;
            }
        }
    }
    if is_given_a_script(args, flags, valued, is_script) {
        DataCheck::Data
    } else {
        DataCheck::Unknown
    }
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
            let node_heap = letters
                .strip_prefix("-max-old-space-size=")
                .is_some_and(|value| {
                    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
                });
            if known || node_heap {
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
fn is_script_file(command: &str, word: &Word, writes: &WrittenTargets) -> bool {
    let value = word.value.to_ascii_lowercase();
    let name = normalised_file_name(&value);
    let win_con = name == "con"
        || name.starts_with("con.")
        || name.starts_with("con:")
        || name == "conin$"
        || name.starts_with("conin$.")
        || name.starts_with("conin$:");
    // `cat > x.sh; bash x.sh` runs its stdin.
    let is_written = || {
        if writes.ambiguous || writes.names.iter().any(|written| written == &name) {
            return true;
        }
        let text = command.replace(['\'', '"', '\\'], "").to_ascii_lowercase();
        (text.contains('>') || FILE_WRITERS.iter().any(|writer| text.contains(writer)))
            && text.matches(&name).count() > 1
    };
    !word.computed
        && !word.pattern
        && value.starts_with(|c: char| c.is_ascii_alphanumeric() || "./_~".contains(c))
        && !value.contains(';')
        && !may_be_stdin(&value)
        // In `/dev` and `/proc/self/fd`: `pts/0`, `0` and `tty`. On Windows: `con`/`conin$`.
        && !name.chars().all(|c| c.is_ascii_digit())
        && !name.starts_with("tty")
        && !win_con
        && !is_written()
}

/// Whether a shell may run an earlier command in place of `input`: bash would expand a `!` outside
/// single quotes or a leading `^`, or `fc`, `r` in zsh and ksh, is a command.
pub(crate) fn replays_history(input: &str) -> bool {
    let decoded = complete_tokens(input, false);
    if decoded.is_none() && (input.contains("$'") || input.contains("eval")) {
        return true;
    }
    let tokens = decoded.unwrap_or_else(|| tokens(input));
    let is_replay = |word: &&Word| {
        word.value
            .split(|c: char| c.is_whitespace() || ";|&()`{}<>".contains(c))
            .any(|part| {
                let clean = part.replace(['\'', '"', '\\'], "");
                matches!(clean.as_str(), "fc" | "r")
            })
    };
    let runs_replay = simple_commands(&tokens)
        .iter()
        .any(|words| match program_words(words) {
            [program, args @ ..] if program.value == "eval" => {
                args.iter().any(|w| w.computed || is_replay(w))
            }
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
                let prefix = &text[..at];
                let param_prefix = prefix
                    .strip_suffix("${")
                    .or_else(|| prefix.strip_suffix('$'));
                let is_parameter = param_prefix.is_some_and(|before| {
                    let bs = before.bytes().rev().take_while(|&b| b == b'\\').count();
                    bs % 2 == 0 && !before.ends_with('$')
                });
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
    let mut after_coproc = false;
    for token in tokens {
        let word = match token {
            Token::Word(word) => word,
            Token::Op {
                op: Op::Redirect | Op::HereDoc | Op::HereString,
                ..
            } => {
                at_command = false;
                after_coproc = false;
                continue;
            }
            _ => {
                at_command = true;
                after_coproc = false;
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
        let named_coproc = after_coproc
            && !matches!(
                reserved,
                "if" | "for" | "while" | "until" | "case" | "select" | "{"
            )
            && !word.quoted;
        after_coproc = reserved == "coproc";
        at_command = named_coproc
            || matches!(
                reserved,
                "if" | "while"
                    | "until"
                    | "{"
                    | "then"
                    | "elif"
                    | "else"
                    | "do"
                    | "!"
                    | "time"
                    | "coproc"
            );
    }
    open == 0
}

#[cfg(test)]
#[path = "stdin_code_tests.rs"]
mod tests;
