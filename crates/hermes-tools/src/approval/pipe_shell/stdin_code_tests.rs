// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;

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
    for command in [
        "sudo '-S' x",
        "sudo -'S' x",
        r"sudo -\S x",
        "sudo --s't'din x",
        "sudo -\\\nS x",
        "sudo -kS x",
        "sudo --stdin x",
        r"sudo -$'\x53' id",
        "sudo $(printf -- -S) id",
        "sudo `printf -- -S` id",
        "F=-S; sudo $F id",
        "sudo ${FLAG:--S} id",
    ] {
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
        "coproc MYPROC { ls; }\n",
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
        "bash -'i'",
        r"bash -\i",
        "bash -\\\ni",
        r"bash -$'\x69'",
        "bash $(printf -- -i)",
        "bash `printf -- -i`",
        "bash $(printf flag)",
        "bash `printf flag`",
        "python3 -c 'import pty; pty.spawn(\"/bin/bash\")'",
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
        "coproc { ls\n",
        "coproc MYPROC { ls\n",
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
        "eval 'ls;fc -s'\n",
        "eval 'a&&r'\n",
        "eval \"'fc' -s\"\n",
        "eval '\\fc -s'\n",
        r"eval $'\x66\x63' -s",
        "cat <<$X\nhi\n$X\neval $'\\x66\\x63' -s",
        "eval \"$(printf '\\x66\\x63')\" -s",
        "cat <<$X\nhi\n$X\neval \"$(printf '\\x66\\x63')\" -s",
        "eval 'fc</dev/null'",
        "eval 'r>out'",
        r"echo \$!x",
        r"echo \${!x}",
        "echo $$!x\n",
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
        "echo \\!x $! ${!name} \\\\$!x a^b\n",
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

#[test]
fn sort_attached_output_parses_long_and_short_forms() {
    assert_eq!(hooks::sort_attached_output("--out=x.sh"), Some("x.sh"));
    assert_eq!(hooks::sort_attached_output("--output=x.sh"), Some("x.sh"));
    assert_eq!(hooks::sort_attached_output("--order=x.sh"), None);
    assert_eq!(hooks::sort_attached_output("--=x.sh"), None);
    assert_eq!(hooks::sort_attached_output("--output="), None);
    assert_eq!(hooks::sort_attached_output("-ox.sh"), Some("x.sh"));
    assert_eq!(hooks::sort_attached_output("-o"), None);
}
