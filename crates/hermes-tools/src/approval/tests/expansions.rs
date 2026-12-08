// Programs, wrapper words and shell arguments given by an expansion, and zsh
// code: not known until the shell runs, so a person decides (not blocked).

const COMPUTED: &str = "an expansion may name another command";
const ZSH: &str = "zsh code may run commands in forms too unclear to check";

fn assert_asks(commands: &[&str], reason: &str) {
    for command in commands {
        let read = pipe_shell::command_lines::command_lines(command).unwrap();
        assert_eq!(read.ask, Some(reason), "{command:?}");
        assert_eq!(hardline_reason(command, false), None, "{command:?}");
        // A pattern may name it first (`sh -c` is a shell command rule); the
        // reason is the finding when none does.
        assert!(detect_dangerous_command(command).is_some(), "{command:?}");
        assert_eq!(
            check_approval(command),
            ApprovalDecision::RequiresConfirmation,
            "{command:?}"
        );
    }
}

#[test]
fn an_expansion_in_a_program_or_wrapper_word_asks() {
    assert_asks(
        &[
            "\"$VENV/bin/python\" x.py",
            "eval \"$(ssh-agent -s)\"",
            "sudo -u \"$USER\" cmd",
            "command -v \"$x\"",
            "bash script.sh \"$x\"",
            "cmd=ls; \"$cmd\"",
            "$cmd now",
            "\"${x:-ls}\"",
            "re$x",
            "$(echo ls)",
            "`echo ls`",
            "$((1))",
            "<(echo) x",
            "env \"$cmd\"",
            "env FOO=$x",
            "env -$opts",
            "sudo -u $user ls",
            "command \"$cmd\" now",
            "exec nohup $cmd",
            "flock $lock ls",
            "time $cmd",
            "if $cmd; then :; fi",
            "! $cmd",
            "sh -c '\"$cmd\"'",
            "bash -c 'sudo $(echo ls)'",
            "cmd=ls; sh -c \"$cmd\"",
            "sh -c \"$(printf ls)\"",
            "sh $opts",
            "bash -c 'echo \"$1\"' _ \"$x\"",
            "fish -c \"$cmd\"",
            "fish --command=$cmd",
            "(($cmd) )",
            "echo $(($cmd) )",
        ],
        COMPUTED,
    );
    // A command the lines do show still blocks, whatever else is computed.
    assert_hardline(&[
        "\"$cmd\"; r'e'boot",
        "$(echo ls); re{boot,}",
        "sudo bash -c \"reboot $x\"",
        "sh -c \"$x\"; 'reboot'",
    ]);
    // Assignments before the program, its arguments, redirections and
    // arithmetic are not the program.
    for command in [
        "FOO=$x ls",
        "x=$(date) true",
        "echo \"$x\" $(date) `date`",
        "exec >\"$log\" 2>&1",
        "[ -n \"$x\" ] && echo y",
        "for f in $files; do echo \"$f\"; done",
        "case $x in $y) echo y;; esac",
        "a=($x $y)",
        "(( $# > 1 )) && echo many",
        "echo $(( $n + 1 ))",
        "sh -c 'echo \"$HOME\"'",
    ] {
        assert_eq!(
            pipe_shell::command_lines::command_lines(command).unwrap().ask,
            None,
            "{command:?}"
        );
        assert_eq!(hardline_reason(command, false), None, "{command:?}");
    }
}

#[test]
fn zsh_code_asks() {
    assert_asks(
        &[
            "zsh -c 'for i (1) ls'",
            "zsh -c 'if [[ -n x ]] ls'",
            "zsh -c 'while true { ls }'",
            "zsh -c 'echo hi'",
            "zsh -fc ls",
            "sudo zsh -c ls",
            "sh -c \"zsh -c 'ls'\"",
        ],
        ZSH,
    );
    assert_no_hardline(&["zsh", "zsh -f script.zsh", "zsh -c"]);
    assert_eq!(
        pipe_shell::command_lines::command_lines("zsh -f script.zsh")
            .unwrap()
            .ask,
        None
    );
}

#[test]
fn the_first_reason_a_person_must_decide_is_kept() {
    let read = pipe_shell::command_lines::command_lines("zsh -c ls; \"$cmd\"").unwrap();
    assert_eq!(read.ask, Some(ZSH));
}

#[test]
fn a_command_no_pattern_names_is_asked_about_by_its_reason() {
    // zsh's `-c` always matches the shell `-c` pattern first.
    for command in [
        "\"$VENV/bin/python\" x.py",
        "eval \"$(ssh-agent -s)\"",
        "sudo -u \"$USER\" cmd",
        "command -v \"$x\"",
        "bash script.sh \"$x\"",
    ] {
        let finding = detect_dangerous_command(command).unwrap();
        assert_eq!(finding.pattern_key, COMPUTED, "{command:?}");
        assert_eq!(finding.description, COMPUTED, "{command:?}");
    }
}

#[test]
fn hardening_fixes_bypasses_in_quotes_loops_wrappers_carriers_and_redirections() {
    // `'` inside `"${...}"` that swallows `}` / `"` or stays unclosed fails closed.
    for command in [
        "echo \"${a:-it's}\" && rm \"-rf\" /",
        "echo \"${a:-'}\" && rm '-rf' /",
    ] {
        assert_eq!(
            hardline_reason(command, false),
            Some("shell code too nested or ambiguous to check"),
            "{command:?}"
        );
    }
    assert_hardline(&["echo \"it's\" && rm \"-rf\" /"]);
    assert_no_hardline(&["echo \"${a:-'x'}\""]);

    // `case ... (a)` and `for ((...)) do` do not leak their prefix onto the body.
    assert_hardline(&[
        "case x in (a) /sbin/reboot;; esac",
        "case x in (a|b) /sbin/reboot;; esac",
        "for ((i=0; i<1; i++)) do /sbin/reboot; done",
        "for ((i=0; i<1; i++)) { /sbin/reboot; }",
    ]);

    // `env 'FOO=1'`, `env -S`, `flock -c` and quoted `eval` are read.
    assert_hardline(&[
        "env 'FOO=1' /sbin/reboot",
        "env -- 'FOO=1' /sbin/reboot",
        "env -S '/sbin/reboot'",
        "env -Sreboot",
        "env --split-string='rm -rf /'",
        "env --split-string 'reboot'",
        "flock /tmp/x -c '/sbin/reboot'",
        "flock -c '/sbin/reboot' /tmp/x",
        "flock /tmp/x --command='/sbin/reboot'",
        "flock /tmp/x --command '/sbin/reboot'",
        "flock /tmp/x -creboot",
        "eval '/sbin/reboot'",
        "eval 'echo hi; /sbin/reboot'",
        "eval -- 'rm -rf /'",
        "eval {reboot,}",
    ]);
    assert_no_hardline(&["env -S", "flock /tmp/x -c 'echo hi'", "eval 'echo hi'"]);
    assert_asks(&["env -S \"$cmd\"", "flock /tmp/x -c \"$cmd\""], COMPUTED);

    // Backtick escapes (including `\"` inside double-quoted backticks).
    for command in [
        r"echo `re\\boot`",
        r"echo `\$cmd`",
        "echo \"`\\\"rm\\\" \\\"-rf\\\" /`\"",
    ] {
        assert_eq!(
            hardline_reason(command, false),
            Some("escapes inside backticks too unclear to check"),
            "{command:?}"
        );
    }

    // Arithmetic fallback with globs/braces and shell `-c` assignment-shaped braces.
    for command in [
        "((re{boot,}) )",
        "((rebo?t) )",
        "echo $((re{boot,}) )",
        "sh -c X={';/sbin/reboot',a}",
        "sh -c X={';rm \"-rf\" /',a}",
        "env X={a,b} ls",
    ] {
        assert_eq!(
            hardline_reason(command, false),
            Some("a glob or brace may expand into another command"),
            "{command:?}"
        );
    }

    // `fish -c` single-quote escapes and `=(...)` command substitutions.
    assert_hardline(&[
        r#"fish -c "echo 'a\''; /sbin/reboot""#,
        r#"fish -c "echo 'a\\\\'; /sbin/reboot""#,
        "fish -c 'echo x=(/sbin/reboot)'",
        "fish -c 'echo x=(re{boot,})'",
    ]);
    assert_asks(&["fish -c 'echo x=($cmd)'"], COMPUTED);
    assert_no_hardline(&[r#"fish -c "echo 'it\'s ok'""#]);

    // Decoded output redirections are not dropped.
    assert_hardline(&[
        r"sh -c $'echo hi >/dev/\x73da'",
        r"echo hi >/dev/$'\x73'da",
        "echo hi > '/dev/sda'",
        "echo hi {fd}>'/dev/sda'",
        "echo hi <>'/dev/sda'",
    ]);
    assert_no_hardline(&["cat < '/dev/sda'"]);
    assert!(detect_dangerous_command(r"sh -c $'echo hi >/etc/\x70asswd'").is_some());
}

#[test]
fn hardening_avoids_false_positives_on_heredocs_globs_data_and_backticks() {
    // Unquoted here-doc lines ending in `\` that cannot form or swallow the delimiter.
    assert_no_hardline(&[
        "cat <<EOF\nhello \\\nworld\nEOF",
        "cat <<-EOF\n\thello \\\n\tworld\n\tEOF",
    ]);
    assert_hardline(&[
        "cat <<EOF\nEO\\\nF\nreboot",
        "cat <<EOF\nx\\\nEOF\nreboot\nEOF",
    ]);

    // Globs after a shell's script or `-c` code operand are script arguments.
    let safe_globs = [
        "bash run.sh *.log",
        "bash -x run.sh *.log",
        "bash -c 'echo \"$@\"' _ *.log",
        "bash -s *.log",
        "fish run.fish *.log",
        "fish -- run.fish *.log",
    ];
    assert_no_hardline(&safe_globs);
    for command in ["bash run.sh *.log", "bash -x run.sh *.log", "fish run.fish *.log"] {
        assert_eq!(detect_dangerous_command(command), None, "{command:?}");
    }
    assert_hardline(&["bash *.sh", "fish -c {reboot,}"]);

    // Arithmetic, arrays and `case` patterns (`data == true`) are not commands.
    let safe_data = [
        "echo $((reboot))",
        "(( reboot = 1 ))",
        "(( a | reboot ))",
        "a=(reboot)",
        "case $x in reboot) echo hi;; esac",
        "case $x in foo|reboot) echo hi;; esac",
        "case $x in (reboot) echo hi;; esac",
        "case $x in (foo|reboot) echo hi;; esac",
        "echo `echo \"it's\"`",
    ];
    assert_no_hardline(&safe_data);
    for command in safe_data {
        assert_eq!(detect_dangerous_command(command), None, "{command:?}");
    }
    // Command substitutions inside data still run and still block.
    assert_hardline(&["a=($(reboot))", "echo $(($(reboot)))"]);
}
