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
