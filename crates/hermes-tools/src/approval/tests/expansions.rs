// Programs, wrapper words and shell arguments given by an expansion, and zsh
// code: refused, as their text is not known until the shell runs.

#[test]
fn an_expansion_in_a_program_or_wrapper_word_fails_closed() {
    for command in [
        "cmd=reboot; \"$cmd\"",
        "$cmd now",
        "\"${x:-reboot}\"",
        "re$x",
        "$(echo reboot)",
        "`echo reboot`",
        "$((1))",
        "<(echo) x",
        "env \"$cmd\"",
        "env FOO=$x",
        "env -$opts",
        "sudo -u $user reboot",
        "command \"$cmd\" now",
        "exec nohup $cmd",
        "flock $lock reboot",
        "time $cmd",
        "if $cmd; then :; fi",
        "! $cmd",
        "sh -c '\"$cmd\"'",
        "bash -c 'sudo $(echo reboot)'",
        "cmd=reboot; sh -c \"$cmd\"",
        "sh -c \"$(printf reboot)\"",
        "sudo bash -c \"reboot $x\"",
        "sh $opts",
        "bash -c 'echo \"$1\"' _ \"$x\"",
        "fish -c \"$cmd\"",
        "fish --command=$cmd",
        "(($cmd) )",
        "echo $(($cmd) )",
    ] {
        assert_eq!(
            pipe_shell::command_lines::command_lines(command),
            Err("an expansion may name another command"),
            "{command:?}"
        );
    }
    // Assignments before the program, its arguments, redirections and
    // arithmetic are not the program.
    assert_no_hardline(&[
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
    ]);
}

#[test]
fn zsh_code_fails_closed() {
    for command in [
        "zsh -c 'for i (1) reboot'",
        "zsh -c 'if [[ -n x ]] reboot'",
        "zsh -c 'while true { reboot }'",
        "zsh -c 'echo hi'",
        "zsh -fc ls",
        "sudo zsh -c ls",
        "sh -c \"zsh -c 'ls'\"",
    ] {
        assert_eq!(
            pipe_shell::command_lines::command_lines(command),
            Err("zsh code may run commands in forms too unclear to check"),
            "{command:?}"
        );
    }
    assert_no_hardline(&["zsh", "zsh -f script.zsh", "zsh -c"]);
}
