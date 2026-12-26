// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Name tables and compiled patterns for stdin classification.

use std::sync::LazyLock;

use regex::Regex;

use super::super::PIPE_SHELL_NAMES;

/// Programs that run nothing named in their arguments, except in an option.
pub(super) const DATA_READERS: &[&str] = &[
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
pub(super) const DATA_SUBCOMMANDS: &[(&str, &[&str])] = &[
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
pub(super) const OTHER_SHELLS: &[&str] = &[
    "mksh", "rbash", "nu", "xonsh", "shell", "su", "sudo", "doas", "runuser", "newgrp", "ssh",
    "eval", "script", "tmux", "screen", "chroot", "nsenter", "unshare", "busybox", "wsl", "xargs",
];

/// As [`OTHER_SHELLS`], but words too common to count anywhere except as the program.
pub(super) const SHELL_PROGRAMS: &[&str] = &[".", "source", "at", "batch", "crontab", "parallel"];

pub(super) const WINDOWS_SHELLS: &[&str] = &["cmd", "powershell", "pwsh"];

/// Interpreters that read a program on stdin. `r` is one only as the program.
pub(super) const INTERPRETERS: &[&str] = &[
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

pub(super) const PYTHONS: &[&str] = &["python", "pypy", "py", "ipython"];

/// How programs that take a script file read their short options: names, letters without a value
/// and letters with one. Any other option, such as one for an inline program, counts as unknown.
pub(super) const SCRIPT_RUNNERS: &[(&[&str], &str, &str)] = &[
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
pub(super) const CODE_LOADING_ENV_VARS: &[&str] = &[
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
pub(super) const READER_EXEC_FLAGS: &[&str] = &[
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
pub(super) const FILE_WRITERS: &[&str] = &["tee", "sort", "uniq", "xxd"];

/// Python modules that read stdin as data.
pub(super) const PYTHON_DATA_MODULES: &[&str] = &["base64", "json", "json.tool"];

/// Words before a program in the same command.
pub(super) const STARTERS: &[&str] = &[
    "{", "}", "!", "if", "then", "elif", "else", "fi", "while", "until", "do", "done", "esac",
    "time", "coproc", "command", "builtin", "exec", "sudo", "doas", "--", "-p",
];

pub(super) static SHELL: LazyLock<Regex> =
    LazyLock::new(|| name_pattern(&[PIPE_SHELL_NAMES, OTHER_SHELLS].concat()));
pub(super) static WINDOWS_SHELL: LazyLock<Regex> = LazyLock::new(|| name_pattern(WINDOWS_SHELLS));
pub(super) static INTERPRETER: LazyLock<Regex> = LazyLock::new(|| name_pattern(INTERPRETERS));
pub(super) static PASSWORD_READER: LazyLock<Regex> =
    LazyLock::new(|| name_pattern(&["su", "ssh", "passwd"]));
/// These read a password from the terminal, and from any other stdin only when told to.
pub(super) static TERMINAL_PASSWORD_READER: LazyLock<Regex> =
    LazyLock::new(|| name_pattern(&["sudo", "doas"]));
pub(super) static PASSWORD_ON_STDIN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\s['"\\]*-(?:\w*S|-st)"#).expect("valid option pattern"));
/// Commands that may give a shell a terminal, or tell it that it has one.
pub(super) static INTERACTIVE: LazyLock<Regex> = LazyLock::new(|| {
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
pub(super) fn names(pattern: &Regex, text: &str) -> bool {
    let unquoted = text.replace(['\'', '"'], "");
    let unescaped = unquoted.replace("\\\n", "").replace('\\', "");
    [text, &unquoted, &unescaped]
        .iter()
        .any(|text| pattern.is_match(text))
}
