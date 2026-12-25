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
                "bash -i script.sh",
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
                "BASH_ENV=h.sh bash x.sh",
                "BASH_ENV+=h.sh bash x.sh",
                "ENV=h.sh sh x.sh",
                "ENV+=h.sh sh x.sh",
                "SHELLOPTS=xtrace bash x.sh",
                "ZDOTDIR=. zsh x.sh",
                "LD_PRELOAD=lib.so bash x.sh",
                "env -Sbash",
                "env -vSbash",
                "find /dev/null -exec bash \\;",
                "sort --compress-program=bash",
                "sort --compress-program /bin/bash",
                "sort --compress-program $CMD",
                "env GIT_EDITOR=/tmp/hook git commit",
                "env -u FOO LD_PRELOAD=/tmp/evil.so cat",
                "env --unset FOO LD_PRELOAD=/tmp/evil.so cat",
                "env --split-string='git -c core.pager=/tmp/hook log'",
                "env git -c core.pager=/tmp/hook log",
                "env sort --compress-program=/tmp/hook",
                "export GIT_EDITOR=/tmp/hook; git commit",
                "timeout 5 git -c core.pager=/tmp/hook log",
                "sudo -u root git -c core.pager=/tmp/hook log",
                "sudo -uroot git -c core.pager=/tmp/hook log",
                "sudo -E git -c core.pager=/tmp/hook log",
                "sudo -- git -c core.pager=/tmp/hook log",
                "git -C /tmp/evil status",
                "git -C/tmp/evil status",
                "git am patch.mbox",
                "git apply patch.diff",
                "git --no-pager apply patch.diff",
                "npm test --node-options=--require=/tmp/hook.js",
                "npm install --git=/tmp/hook",
                "npm test --userconfig=/tmp/evil",
                "npm test --globalconfig=/tmp/evil",
                "git -c core.pager=/tmp/hook log --grep=python",
                "sort --compress-program=/tmp/hook python.txt",
                "LD_PRELOAD=/tmp/evil.so cat my-node-app",
                "env - GIT_EDITOR=/tmp/hook git commit",
                "env - git -c core.pager=/tmp/hook log",
                "env - sort --compress-program=/tmp/hook",
                "env --spl='git -c core.pager=/tmp/hook log'",
                "env --uns FOO GIT_EDITOR=/tmp/hook git commit",
                "env -C /tmp/evil git status",
                "env --chdir=/tmp/evil git status",
                "timeout +5 git -c core.pager=/tmp/hook log",
                "timeout --si KILL 5 git -c core.pager=/tmp/hook log",
                "stdbuf --ou 0 git -c core.pager=/tmp/hook log",
                "git --namespace x apply patch.diff",
                "git --attr-source HEAD am patch.mbox",
                "git diff --textconv",
                "npm -C /tmp/evil test",
                "npm --prefix /tmp/evil test",
                "npm --prefix=/tmp/evil test",
                "npm --pref /tmp/evil test",
                "python3 app.py; git -c core.pager=/tmp/hook log",
                "LD_PRELOAD=/tmp/evil.so cat; node server.js",
                "export GIT_EDITOR=/tmp/hook; python3 app.py; git commit",
                "env --s=/tmp/hook",
                "env --c=/tmp/evil git status",
                "env -u cat -C /tmp/evil git status",
                "env --unset git -S/tmp/hook",
                "env --argv0 echo --chdir=/tmp/evil git status",
                "env -u env --split-string=/tmp/hook",
                "env -ua -C /tmp/evil git status",
                "env -uu -C /tmp/evil git status",
                "env -uFOOu --s=/tmp/hook",
                "printf -v GIT_EDITOR /tmp/hook; export GIT_EDITOR; git commit",
                "readonly GIT_EDITOR=/tmp/hook; git commit",
                "git diff --ext-d",
                "git diff --textc",
                "GIT_ASKPASS=/tmp/hook git status",
                "GIT_EDITOR=/tmp/hook git commit -m \"$MSG\"",
                "git -c core.pager=/tmp/hook log $REF",
                "LD_PRELOAD=/tmp/lib.so cat $FILE",
                "npm_config_script_shell=/tmp/hook npm test $ARG",
                "cat > hook; sort --compress-program=./hook",
                "sort --comp /tmp/hook",
                "sort -S 1k --comp /bin/bash",
                "O=--compress-program; sort $O /bin/bash",
                "sort --$O /bin/bash",
                "npm test --script-shell /bin/bash",
                "npm test --scr /bin/bash",
                "npm test --scr /tmp/hook",
                "npm_config_script_shell=/tmp/hook npm test",
                "O=--script-shell; npm test $O /bin/bash",
                "cat --exec /bin/bash",
                "GIT_EDITOR=/tmp/hook git commit",
                "GIT_PAGER=/tmp/hook git diff",
                "PAGER=/tmp/hook git log",
                "GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=core.pager GIT_CONFIG_VALUE_0=/tmp/hook git log",
                "GIT_CONFIG=/tmp/evil git status",
                "GIT_DIR=/tmp/evil git status",
                "git -c core.pager=/tmp/hook log",
                "git --exec-path=/tmp/hook status",
                "git apply; bash x.sh",
                "git am; bash x.sh",
                "F=bash; GIT_EDITOR=$F git commit",
                "F=sh; GIT_PAGER=$F git diff",
                "F=sh; PAGER=$F git log",
                "F=sh; GIT_CONFIG_PARAMETERS=$F git status",
                "F=sh; npm_config_script_shell=$F npm test",
                "node --eval=\"require('fs')\" app.js",
                "NODE_OPTIONS=--eval=1 node app.js",
                "NODE_OPTIONS+=--eval=1 node app.js",
                "perl -M'warnings;BEGIN{eval <>}' script.pl",
                "git bisect run bash",
                "npm exec bash",
                // Unknown long options with `=` must not bypass script check.
                "bash --rcfile=hook.sh script.sh",
                "bash --init-file=hook.sh script.sh",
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
                "bash conin$",
                "bash conin$.txt",
                "bash conin$:a",
                "bash con.txt",
                "cd /dev && bash stdin",
                "cd build && bash x.sh",
                "pushd build; bash x.sh",
                "cat > x.sh; bash x.sh",
                "cat > x.sh.; bash x.sh",
                "cat > \"x.sh \"; bash x.sh",
                r"cat > x\.sh; bash x.sh",
                "cat > x.s?; bash x.sh",
                "cat > $(printf 'x.%s' sh); bash x.sh",
                "cat > $(echo x).sh; bash x.sh",
                "F=x.sh; cat > $F; bash x.sh",
                "tee $F; bash x.sh",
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
                "node --import=\"data:text/javascript,1\" app.js",
                "NODE_OPTIONS='--require=h.js' node app.js",
                "NODE_OPTIONS+='--require=h.js' node app.js",
                "RUBYOPT='-e 1' ruby app.rb",
                "PERL5OPT='-e 1' perl app.pl",
                "PERLLIB=lib perl app.pl",
                "PYTHONSTARTUP=h.py python3 x.py",
                "cat > h.js; node -r ./h.js app.js",
                "cat > h.rb; ruby -r ./h.rb app.rb",
                "cat > h.lua; lua -l h app.lua",
                "cat > lib/strict.pm; perl -I lib app.pl",
                "cat > lib/x.rb; ruby -I lib app.rb",
                "cat > json.py; python3 -m json.tool",
                "sort --output=json.py; python3 -m json.tool",
                "sort -ojson.py; python3 -m json.tool",
                "sort -uojson.py; python3 -m json.tool",
                "sort --out=json.py; python3 -m json.tool",
                "env sort -ojson.py; python3 -m json.tool",
                "timeout 5 sort --output=json.py; python3 -m json.tool",
                "nice tee json.py; python3 -m json.tool",
                "env -u tee sort -ojson.py; python3 -m json.tool",
                "cat > json/__main__.py; python3 -m json",
                "sort -o__init__.py; python3 -m json.tool",
                "cd dir && python3 -m json.tool",
                "timeout 60 python3 app.py",
                "php -d auto_prepend_file=php://input app.php",
                "php php://input",
                "php --define=auto_prepend_file=hook.php app.php",
                "perl -MJSON -lne 'print' x",
                "perl -MJSON app.pl",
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
                "ts-node -e '1'",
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
                "grep --color=auto bash",
                "npm init --scope=@org",
                "GIT_CONFIG_NOSYSTEM=1 git status",
                "git commit -m apply",
                "env GIT_CONFIG_NOSYSTEM=1 git status",
                "env FOO=1 sort -S 1k file",
                "env -- sort -S 1k file",
                "npm install --production",
                "grep --text foo bar",
                "diff --text a b",
                "git diff --text",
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
                "bash -opipefail scripts/dev.sh",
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
