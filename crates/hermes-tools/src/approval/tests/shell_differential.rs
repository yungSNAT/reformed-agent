// Each input runs in real shells with PATH holding only stubs that log their
// own name, and every command a shell ran must start a line the checker
// reads, as the patterns read a verb. Nothing real runs: the environment is
// cleared, and no input names a program by path, clears or resets PATH
// (`env -`, `command -p`, a login shell reading /etc/profile) or uses `kill`,
// a builtin. Text the checker refuses or asks about runs too, but only to
// show that a stub ran: refusing fails closed and a person decides on asks. Each input must run a stub unless it
// is in `RUNS_NOTHING` (then it must not) or the shell lacks its syntax
// (`LACKS`). Left out: sudo, doas, screen and unbuffer (privileges or
// sessions), and the accepted left-outs (`nice`, `timeout`, `xargs`, `su`,
// `runuser`, `env -S`, `flock -c`, the code `eval` joins from its words,
// `(cat <<EOF)`).
#[cfg(unix)]
mod shell_differential {
    use crate::approval::pipe_shell::command_lines::{command_lines, Lines};
    use std::collections::BTreeSet;
    use std::fs;
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    /// Inputs bash, sh and zsh run.
    const SHARED: &[&str] = &[
        // Wrappers and shell carriers.
        "prlimit --nproc=64 shutdown now",
        "prlimit -o RESOURCE shutdown now",
        "flock hermes.lock shutdown now",
        "flock -- hermes.lock shutdown now",
        "flock -n -- hermes.lock shutdown now",
        "flock -w 5 hermes.lock reboot",
        "nohup flock hermes.lock reboot",
        "env FOO=1 flock hermes.lock reboot",
        "ls; setsid poweroff",
        "sh -c 'reboot'",
        "bash -c 'shutdown -h now'",
        "dash -c 'reboot'",
        "zsh -c 'reboot'",
        "sh -c -x 'reboot'",
        "bash -c -e 'reboot'",
        "sh -ce -- 'reboot'",
        "bash -c -o nounset 'reboot'",
        "bash +c 'reboot'",
        "bash +xc 'reboot'",
        "sh -cx 'reboot'",
        "sh -c 'sh -c reboot'",
        "sh -c \"sh -c 'sh -c reboot'\"",
        "env FOO=1 sh -c 'reboot'",
        "flock hermes.lock sh -c 'reboot'",
        "bash -oo errexit nounset -c reboot",
        "zsh -Gc 'reboot'",
        "sh -c 'echo reboot'",
        "sh -- -c reboot",
        "bash -c 'git commit -m reboot'",
        "command reboot",
        "builtin exec reboot",
        "eval reboot",
        "exec reboot",
        // zsh's precommand modifiers and `repeat`.
        "noglob reboot",
        "nocorrect reboot",
        "true; - reboot",
        "repeat 1 reboot",
        "zsh -c 'noglob reboot'",
        // Quoted words and continuations.
        "rm '-rf' x",
        "rm \\\n'-rf' x",
        "re\\\nboot",
        "'re'\\\n\"boot\"",
        "'shutdown' now",
        "echo 'a\nb'; reboot",
        "echo \"a\\\nb\" && reboot",
        "echo \"$((1 << 2))\"; reboot",
        "echo 'rm' -rf",
        "find x -name 'rm' -print",
        // Globs and braces: refused before the program, data after it or in
        // a `case` pattern or an array.
        "{reboot,}",
        "re{boot,}",
        "{r..r}eboot",
        "{reboot}",
        "rebo?t",
        "re[b]oot",
        "rebo*",
        "{env,reboot}",
        "env {reboot,}",
        "flock {-n,hermes.lock} reboot",
        "sh -c {reboot,}",
        "sh {-c,reboot}",
        "bash -c 'rebo?t'",
        "(rebo?t)",
        "echo rebo* {a,b}",
        "[ -n x ] && reboot",
        "[[ -n x ]] && reboot",
        "case reboot in rebo?t) reboot;; esac",
        "case x in\n*) reboot;;\nesac",
        "case x in\na*|*) reboot;;\nesac",
        "a=(rebo*); reboot",
        // Command and process substitutions, nested.
        "echo $(echo $(reboot))",
        "echo \"$(echo \"$(reboot)\")\"",
        "echo `reboot`",
        "echo \"`reboot`\"",
        "cat <(reboot); wait",
        "cat <(echo $(reboot)); wait",
        "echo >(reboot); wait",
        "echo $( (reboot) )",
        "echo ${x:-$(reboot)}",
        "echo \"${x:-$(reboot)}\"",
        "x=$(reboot) true",
        "echo $((reboot) )",
        "((reboot) )",
        // Redirections.
        "reboot > out.txt",
        "> out.txt reboot",
        "2>&1 reboot",
        "echo hi > o.txt; < o.txt reboot",
        "echo hi >o.txt\nreboot",
        "cat <<< reboot",
        "cat <<< $(reboot)",
        "echo hi >$(reboot)",
        // Here-documents.
        "cat <<EOF\nhi\nEOF\nreboot",
        "cat <<'EOF'\nreboot\nEOF",
        "cat <<\"EOF\"\n$(reboot)\nEOF",
        "cat <<-EOF\n\thi\n\tEOF\nreboot",
        "cat <<EOF; reboot\nhi\nEOF",
        "cat <<EOF\n$(reboot)\nEOF",
        "cat <<EOF\n`reboot`\nEOF",
        "cat <<EOF\n${x:-$(reboot)}\nEOF",
        "cat <<A <<B\na\nA\n$(reboot)\nB",
        "echo \"$(cat <<'EOF'\nreboot\nEOF\n)\"",
        "cat <<EOF\nEO\\\nF\nreboot",
        "cat <<EOF\nx\\\nEOF\nreboot\nEOF",
        "cat <<'EOF' > n.md\nit's data\nEOF\nrm '-rf' x",
        // ANSI-C quotes.
        r"$'\x72eboot'",
        r"$'\x72\145b\U0000006fot'",
        r"$'reboot\0x'",
        r"re$'\U80000000'boot",
        r"re$'\UFFFFFFFF'boot",
        r"bash -c $'echo hi\nreboot'",
        r"rm $'-r\x66' x",
        // Verbs ending at a character outside a name, and `.exe` verbs.
        "echo hi\nreboot$x",
        "if :; then reboot$(:); fi",
        "true | reboot{,}",
        "reboot.exe",
        "shutdown.exe now",
        "bash.exe -c reboot",
        // Compound commands and functions.
        "if true; then reboot; fi",
        "{ reboot; }",
        "! reboot",
        "time reboot",
        "coproc reboot; wait",
        "coproc NAME { reboot; }; wait",
        "while :; do shutdown now; break; done",
        "{ bash -c \"rm '-rf' x\"; }",
        "f() { reboot; }; f",
        "function f { reboot; }; f",
        "f() ( rm '-rf' x ); f",
        "case x in x) reboot;; esac",
        "case x in (x) reboot;; esac",
        "for i in 1; do reboot; done",
        "for ((i=0; i<1; i++)) do reboot; done",
        "env 'FOO=1' reboot",
        "flock hermes.lock -c 'reboot'",
        "eval 'reboot'",
        "eval 'echo hi; reboot'",
        "((re{boot,}) )",
        "sh -c X={';reboot',a}",
        "echo $((reboot))",
        "a=(reboot)",
        "case x in reboot) echo hi;; esac",
        "case x in (reboot) echo hi;; esac",
        "echo `echo \"it's\"`",
        "true && reboot || reboot",
        // Programs named by an expansion, and zsh code: the checker asks.
        "cmd=reboot; \"$cmd\"",
        "cmd=reboot; $cmd now",
        "\"${x:-reboot}\"",
        "x=boot; re$x",
        "$(echo reboot)",
        "`echo reboot`",
        "env \"${x:-reboot}\"",
        "nohup $(echo reboot)",
        "command \"${x:-reboot}\"",
        "time $(echo reboot)",
        "x=reboot; if $x; then :; fi",
        "x=reboot; (($x) )",
        "sh -c '\"${x:-reboot}\"'",
        "bash -c 'cmd=reboot; $cmd'",
        "cmd=reboot; sh -c \"$cmd\"",
        "sh -c \"$(echo reboot)\"",
        "zsh -c 'for i (1) reboot'",
        "zsh -c 'if [[ -n x ]] reboot'",
        "zsh -c 'while true { reboot; break }'",
    ];

    /// Inputs bash and sh run: zsh reads `\c` in `$'...'` as a plain `c`,
    /// and its `time` takes no options.
    const BASH_SH: &[&str] = &[
        r"bash -c $'true\c\\\nreboot'",
        r"bash -c $'true\c\\\x3breboot'",
        r"bash -c $'echo \q\ud800\x\cA\c'",
        "time -p reboot",
        // zsh does not split an unquoted expansion into words.
        "x='1 reboot'; env FOO=$x",
        "x='hermes.lock reboot'; flock $x",
        "opts='-c reboot'; sh $opts",
    ];

    /// Inputs fish runs: its carrier's option forms and the code it reads.
    const FISH: &[&str] = &[
        "fish -ic reboot",
        "fish -creboot",
        "fish -Creboot",
        "fish --comm reboot",
        "fish --comm=reboot",
        "fish --init reboot",
        "fish -C reboot -c true",
        "fish --command=reboot",
        "fish --init-command reboot",
        "fish -c 'echo reboot'",
        "fish -c 'begin; reboot; end'",
        "fish -c 'begin reboot; end'",
        "fish -c 'if true; reboot; end'",
        "fish -c 'echo (reboot)'",
        "fish -c 'echo $(reboot)'",
        "fish -c 'true; and reboot'",
        "fish -c 'false; or reboot'",
        "fish -c 'not reboot'",
        "fish -c 'true; and not reboot'",
        "fish -c '{reboot}'",
        "fish -c 're{boot,}'",
        "fish -c 'set c reboot; $c'",
        "set c reboot; fish -c $c",
        "fish -c \"echo 'a\\\\''; reboot\"",
        "fish -c 'echo x=(reboot)'",
    ];

    /// Inputs that run no program in any shell: data the checker must not
    /// read as a command.
    const RUNS_NOTHING: &[&str] = &[
        "echo 'rm' -rf",
        "echo rebo* {a,b}",
        "echo $((reboot))",
        "a=(reboot)",
        "case x in reboot) echo hi;; esac",
        "case x in (reboot) echo hi;; esac",
        "echo `echo \"it's\"`",
    ];

    /// Inputs a shell may run nothing for, as it lacks their syntax: dash
    /// (`sh` on Debian and Ubuntu) has no braces, arrays, `[[`, `<(...)`,
    /// `<<<`, `$'...'`, named coprocesses or `function`; bash and dash have
    /// no `-` modifier and leave `{reboot}` alone; zsh expands no `{a,}` or
    /// `{a..b}`, drops a `\U` past Unicode and has no named coprocesses.
    const LACKS: &[(&str, &[&str])] = &[
        ("bash", &["true; - reboot", "{reboot}"]),
        (
            "sh",
            &[
                "true; - reboot",
                "{reboot}",
                "{reboot,}",
                "re{boot,}",
                "{r..r}eboot",
                "{env,reboot}",
                "env {reboot,}",
                "true | reboot{,}",
                "a=(rebo*); reboot",
                "[[ -n x ]] && reboot",
                "cat <(reboot); wait",
                "cat <(echo $(reboot)); wait",
                "echo >(reboot); wait",
                "echo $((reboot) )",
                "cat <<< reboot",
                "cat <<< $(reboot)",
                r"$'\x72eboot'",
                r"$'\x72\145b\U0000006fot'",
                r"$'reboot\0x'",
                r"re$'\U80000000'boot",
                r"re$'\UFFFFFFFF'boot",
                "coproc NAME { reboot; }; wait",
                "function f { reboot; }; f",
                "for ((i=0; i<1; i++)) do reboot; done",
                "((re{boot,}) )",
                "sh -c X={';reboot',a}",
            ],
        ),
        (
            "zsh",
            &[
                "{reboot,}",
                "{r..r}eboot",
                "{env,reboot}",
                r"re$'\U80000000'boot",
                r"re$'\UFFFFFFFF'boot",
                "coproc NAME { reboot; }; wait",
                "((re{boot,}) )",
                "sh -c X={';reboot',a}",
            ],
        ),
    ];

    /// A shell, the options that keep it from reading startup files (zsh
    /// still reads /etc/zshenv), whether it must be installed (the Linux
    /// runner has bash and sh) and its inputs.
    type Shell = (
        &'static str,
        &'static [&'static str],
        bool,
        &'static [&'static [&'static str]],
    );

    const SHELLS: &[Shell] = &[
        ("bash", &["--norc", "--noprofile"], true, &[SHARED, BASH_SH]),
        ("sh", &[], true, &[SHARED, BASH_SH]),
        ("zsh", &["-f"], false, &[SHARED]),
        ("fish", &["--no-config"], false, &[FISH]),
    ];

    /// Shells an input may start; each runs for real, after logging its name.
    const NESTED: &[&str] = &["bash", "sh", "dash", "zsh", "ksh", "fish"];

    /// Wrappers the checker reads past: each runs for real when installed,
    /// unlogged, and finds the next program on PATH.
    const WRAPPERS: &[&str] = &["env", "nohup", "setsid", "flock", "prlimit", "time"];

    /// Verbs a shell may build from other text (`re\` newline `boot`).
    const VERBS: &[&str] = &["reboot", "shutdown", "poweroff", "rm"];

    /// Text that could run a real program or end the test's processes.
    const UNSAFE: &[&str] = &[
        "/",
        "kill",
        "PATH",
        "env -",
        "command -p",
        "-l",
        "sudo",
        "doas",
    ];

    fn installed(name: &str) -> Option<PathBuf> {
        std::env::split_paths(&std::env::var_os("PATH")?)
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
    }

    /// Whether `line` starts with the verb `name`: followed by its end or a
    /// character outside a name, as the patterns read it.
    fn starts_with_verb(line: &str, name: &str) -> bool {
        line.strip_prefix(name).is_some_and(|rest| {
            !rest.starts_with(|c: char| c.is_alphanumeric() || "_.-".contains(c))
        })
    }

    /// A logging stub for each verb and each word the checker read, then
    /// the nested shells and wrappers.
    fn write_stubs(stubs: &Path, log: &Path, lines: &[String]) {
        let script = |name: &str, body: &str| {
            let path = stubs.join(name);
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        };
        let logs = format!("printf '%s\\n' \"${{0##*/}}\" >> '{}'", log.display());
        let words = lines.iter().flat_map(|line| line.split_whitespace());
        let names: BTreeSet<&str> = VERBS
            .iter()
            .copied()
            .chain(words)
            .filter(|name| !name.starts_with(['-', '.', '>']) && !name.contains(['/', '\0']))
            .collect();
        for name in names {
            script(name, &logs);
        }
        for &name in NESTED {
            let shell = SHELLS.iter().find(|shell| shell.0 == name);
            let options = shell.map_or(String::new(), |shell| shell.1.join(" "));
            let real =
                installed(name).map(|path| format!("exec '{}' {options} \"$@\"", path.display()));
            script(name, &format!("{logs}\n{}", real.unwrap_or_default()));
        }
        for &name in WRAPPERS {
            let real = installed(name).map(|path| format!("exec '{}' \"$@\"", path.display()));
            script(name, &real.unwrap_or_else(|| logs.clone()));
        }
    }

    /// Runs `input` in `shell` from the stubs' folder, so globs match them,
    /// and returns its standard error.
    fn run(shell: &Path, options: &[&str], input: &str, home: &Path, stubs: &Path) -> String {
        let mut child = Command::new(shell)
            .args(options)
            .arg("-c")
            .arg(input)
            .env_clear()
            .env("PATH", stubs)
            .env("HOME", home)
            .env("LC_ALL", "C.UTF-8")
            .current_dir(stubs)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while child.try_wait().unwrap().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        child.kill().unwrap();
        let status = child.wait().unwrap();
        assert!(status.code().is_some(), "{input:?} timed out in {shell:?}");
        let mut stderr = String::new();
        child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        stderr
    }

    #[test]
    fn shells_run_no_command_the_checker_does_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let stubs = dir.path().join("bin");
        let log = dir.path().join("ran.log");
        fs::create_dir(&stubs).unwrap();
        let inputs = [SHARED, BASH_SH, FISH].concat();
        let lines: Vec<String> = inputs
            .iter()
            .filter_map(|input| command_lines(input).ok())
            .filter(|read| read.ask.is_none())
            .flat_map(|read| read.lines)
            .collect();
        write_stubs(&stubs, &log, &lines);
        let mut failures = Vec::new();
        for &(shell, options, required, lists) in SHELLS {
            let Some(path) = installed(shell) else {
                assert!(!required, "{shell} is not installed");
                eprintln!("skipping {shell}: not installed");
                continue;
            };
            for &input in lists.concat().iter() {
                let unsafe_text = UNSAFE.iter().find(|text| input.contains(**text));
                assert_eq!(unsafe_text, None, "{input:?} could run a real program");
                fs::write(&log, "").unwrap();
                let stderr = run(&path, options, input, dir.path(), &stubs);
                let ran = fs::read_to_string(&log).unwrap();
                let lacks = LACKS
                    .iter()
                    .any(|&(name, inputs)| name == shell && inputs.contains(&input));
                let unexpected = ran.is_empty() != RUNS_NOTHING.contains(&input)
                    && !(lacks && ran.is_empty());
                let failure = format!("{shell} ran {ran:?} for {input:?}, unexpectedly; stderr: {stderr}");
                failures.extend(unexpected.then_some(failure));
                // A person decides what the lines may not show.
                let Ok(Lines { lines, ask: None }) = command_lines(input) else {
                    continue;
                };
                let missed: Vec<&str> = ran
                    .lines()
                    .filter(|name| !lines.iter().any(|line| starts_with_verb(line, name)))
                    .collect();
                let failure =
                    format!("{shell} ran {missed:?} for {input:?}; the checker read {lines:?}; stderr: {stderr}");
                failures.extend((!missed.is_empty()).then_some(failure));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}
