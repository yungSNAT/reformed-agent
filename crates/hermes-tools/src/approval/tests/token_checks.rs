// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

// Commands the word checks read where a pattern over the text does not: flags
// in another order or form, quoted words and here-documents run as code.

fn token_test_authority(
    origin: hermes_core::authority::ExecutionOrigin,
    policy: hermes_core::authority::ApprovalPolicy,
) -> hermes_core::authority::ExecutionAuthority {
    use hermes_core::authority::{
        ExecutionAttendance, ExecutionAuthority, ExecutionOrigin, NetworkPolicy, PrincipalId,
        PrincipalKind, ProfileId,
    };
    let attendance = if origin == ExecutionOrigin::Cron {
        ExecutionAttendance::Unattended
    } else {
        ExecutionAttendance::Interactive
    };
    ExecutionAuthority::new(
        origin,
        PrincipalId::opaque(PrincipalKind::Cli, "token-checks"),
        ProfileId::default_profile(),
        attendance,
        policy,
        NetworkPolicy::Full,
    )
}

fn assert_decision(commands: &[&str], expected: ApprovalDecision) {
    for command in commands {
        assert_eq!(check_approval(command), expected, "{command:?}");
    }
}

fn assert_finding(commands: &[&str], expected: Option<&str>) {
    for command in commands {
        let finding = detect_dangerous_command(command).map(|finding| finding.pattern_key);
        assert_eq!(finding.as_deref(), expected, "{command:?}");
    }
}

#[test]
fn test_flag_order_and_quote_obfuscation_cannot_bypass_approval_guards() {
    let manager = ApprovalManager::new();

    // Flag-ordering and quoted positional arguments must still trip hardline denials.
    for command in [
        "rm -v -rf /*",
        "rm -v -rf ~",
        "rm -f -r /",
        "rm -v --no-preserve-root -rf /tmp/x",
        "rm --recursiv --forc /home",
        "rm --r --f ~/",
        "rm -rf ''/",
        "rm -rf /e't'c",
        "nice 'rm' -rf /home",
        "nice reboot",
        "timeout 5 shutdown now",
        "sh <<'EOF'\n'rm' -rf /home\nEOF",
        "bash -s arg <<'EOF'\n'rm' -rf /home\nEOF",
        "mkfs.ext4 -F /dev/sda",
        "mkfs.ext4 /dev/sd'a'",
        "dd if=/dev/zero o'f'=/dev/sda",
        "systemctl re'b'oot",
        "kill -SIGKILL -1",
        "kill -s 9 -1",
    ] {
        assert_eq!(
            manager.check_approval_with_context(command, "local", true, false),
            ApprovalDecision::Denied,
            "hardline denial bypassed even under yolo for {command:?}"
        );
    }

    // Quoted command words and flag-reordered confirmation patterns must not be auto-approved.
    assert_decision(
        &[
            "s'h'red /tmp/x",
            "b'a'sh -c 's\"h\"red /tmp/x'",
            "git p'u'sh --force",
        ],
        ApprovalDecision::Denied,
    );
    assert_decision(
        &[
            "s'u'do id",
            "git -C repo reset --hard",
            "git -c color.ui=false clean -fdx",
            "chmod -v 777 /tmp/x",
            "echo TOKEN=x > '.env'",
            "echo x > \".env\"",
            "echo x > \"config.yaml\"",
        ],
        ApprovalDecision::RequiresConfirmation,
    );

    // Shells running `-c` or a script operand pass here-documents to that command as data,
    // not as shell code to execute, so they must not be hardline-denied.
    assert_decision(
        &[
            "sh -c cat <<'EOF'\nr'm' -f -r /home\nEOF",
            "sh script.sh <<'EOF'\nr'm' -f -r /home\nEOF",
        ],
        ApprovalDecision::RequiresConfirmation,
    );
}

#[test]
fn rm_targets_are_judged_as_the_shell_expands_them() {
    let rm = |target: &str| format!("rm -v -rf {target}");
    for target in [
        "/",
        "/.",
        "/*",
        "//etc",
        "/home//",
        "/home/*",
        "\"/bin/\"*",
        "-- /home",
        "~",
        "~//",
        "~/*",
        "~*",
        "$HOME",
        "\"$HOME\"",
        "$HOME/",
        "\"$HOME/\"",
        "${HOME}",
        "${HOME}/*",
        "$HOME//*",
    ] {
        assert_eq!(
            hardline_reason(&rm(target), false),
            Some("unrecoverable recursive delete of a protected path"),
            "{target:?}"
        );
    }
    for target in [
        "''",
        "'~'",
        r"\~",
        "'~'/*",
        "'$HOME'",
        r"\$HOME/",
        "'/home/*'",
        "\"$HOME/*\"",
        "$HOMES",
        "\"$x\"/*",
        "~/x/*",
        "/homes",
        "/home/me/*",
        "/home/*.log",
    ] {
        assert_eq!(hardline_reason(&rm(target), false), None, "{target:?}");
    }
    assert_decision(
        &["rm -rf '~'", r"rm -rf \~", "rm -rf '$HOME'"],
        ApprovalDecision::RequiresConfirmation,
    );
}

#[test]
fn rm_options_are_read_in_any_form_and_order() {
    assert_hardline(&[
        "rm -v -r -f /home",
        "rm -v -R -r -F -f /home",
        "rm -v --recursive --force /home",
        "rm --f -r /home",
        "rm.exe -v -rf /home",
        "/bin/rm.com -v -rf /home",
    ]);
    assert_no_hardline(&[
        "rm -v -r /home",
        "rm -v -f /home",
        "rm -v xrf /home",
        "rm -$rf /home",
        "rm - /home",
        "rm -v -- -rf /home",
        "rm -v -- --recursive --force /home",
        "ls -v -rf /home",
    ]);
    assert_finding(&["rm -v -r x", "rm -v --rec x"], Some("recursive delete"));
    assert_finding(&["rm -v x", "rm -v -- -r", "rm -v -- --recursive"], None);
    assert_decision(
        &["rm -v --no-preserve-root x", "rm -v --no-pres x"],
        ApprovalDecision::Denied,
    );
    assert_decision(
        &["rm -v -- --no-preserve-root x", "ls --no-preserve-root x"],
        ApprovalDecision::Approved,
    );
}

#[test]
fn kill_signals_and_targets_are_read_in_any_form() {
    for command in [
        "kill -HUP -1",
        "kill -sKILL -1",
        "kill -n 9 -1",
        "kill -- -1",
        "kill -9 -- -1",
        "kill -s TERM 5 -1",
    ] {
        assert_eq!(
            hardline_reason(command, false),
            Some("system-wide kill"),
            "{command:?}"
        );
    }
    assert_no_hardline(&[
        "kill -9 1",
        "kill -s 1 1234",
        "kill -s -1 1234",
        "kill -- 1 -2",
    ]);
    assert_finding(
        &[
            "kill -KILL 1234",
            "kill -SIGKILL 1234",
            "kill -kill 1234",
            "kill -s KILL 1234",
            "kill -n 9 1234",
            "kill --signal KILL 1234",
            "kill --signal=KILL 1234",
            "kill -s9 1234",
            "kill -TERM -9 1234",
        ],
        Some("force kill processes"),
    );
    assert_finding(
        &[
            "kill 1234",
            "kill -TERM 9",
            "kill -s TERM 9",
            "kill --signal=TERM 9",
            "kill -- -9 5",
        ],
        None,
    );
}

#[test]
fn mkfs_and_chmod_arguments_are_read_past_options() {
    for command in [
        "mkfs -t ext4 /dev/sda",
        "mkfs.ext4 -F '/dev/nvme0n1p1'",
        "/sbin/mkfs.xfs -f /dev/vdb",
    ] {
        assert_eq!(
            hardline_reason(command, false),
            Some("filesystem creation on a block device"),
            "{command:?}"
        );
    }
    assert_no_hardline(&[
        "mkfs -t ext4 disk.img",
        "mkfs -t ext4 /dev/sda.img",
        "mkfsx -t ext4 /dev/sda",
        "ls -l /dev/sda",
    ]);
    let broad = [
        "chmod -v 666 x",
        "chmod -v o+w x",
        "chmod -v a+rw x",
        "chmod u+x,o+w x",
        "chmod a+r+w x",
    ];
    let world_writable = Some("world/other-writable permissions");
    assert_finding(&["chmod -v 777 x"], world_writable);
    assert_finding(&broad, world_writable);
    assert_finding(
        &[
            "chmod -v 644 x",
            "chmod -v o+r x",
            "chmod -v u+w x",
            "chmod a+rx,u+w x",
            "chmod a+x,go-w x",
            "chmod o+r,u+w x",
            "chmod a+x-w x",
        ],
        None,
    );
    assert_decision(&["chmod -v 777 x"], ApprovalDecision::RequiresConfirmation);
    assert_decision(&broad, ApprovalDecision::Approved);
}

#[test]
fn git_dangers_are_read_past_global_options() {
    use hermes_core::authority::{ApprovalPolicy, ExecutionOrigin};
    assert_finding(
        &[
            "git --no-pager reset --hard",
            "git -C push reset -q --hard",
            "git -c a=b reset --hard",
            "git --git-dir d reset --hard",
        ],
        Some("git reset --hard (destroys uncommitted changes)"),
    );
    let force_pushes = [
        "git -C d push --force origin main",
        "git -C d push --force-with-lease origin main",
        "git -C d push -f origin main",
        "git push -uf origin main",
        "git push origin +main",
    ];
    assert_finding(
        &force_pushes,
        Some("git force push (rewrites remote history)"),
    );
    assert_finding(
        &["git -C d clean --force", "git -C d clean -df"],
        Some("git clean with force (deletes untracked files)"),
    );
    assert_finding(
        &[
            "git -C d",
            "git -C d reset --soft HEAD~1",
            "git -C d push -u origin main",
            "git -C d push --follow-tags",
            "git -C d clean -n",
            "git -C d clean -ndf",
            "git -C d clean --dry-run -f",
            "git -C d clean --foo",
            "git -C d log -f --hard --force",
        ],
        None,
    );
    let manager = ApprovalManager::new();
    let cli = token_test_authority(ExecutionOrigin::Cli, ApprovalPolicy::Strict);
    let decide =
        |command| manager.check_approval_with_authority(command, "local", false, false, &cli);
    for command in force_pushes {
        assert_eq!(
            decide(command),
            ApprovalDecision::RequiresConfirmation,
            "{command:?}"
        );
    }
    assert_eq!(
        decide("git push -u origin main"),
        ApprovalDecision::Approved
    );
}

#[test]
fn redirections_with_an_expansion_ask_only_for_a_known_danger() {
    let staged = "echo x > \"$DESTDIR/etc/app.conf\"";
    assert_decision(
        &[
            "sort a > /dev/shm/$name.txt",
            "echo > /dev/tcp/$host/$port",
            "echo > /dev/udp/$host/53",
            "echo x > /dev/fd/$n",
            "echo x > /dev/pts/$n",
            "echo AT > /dev/ttyUSB$n",
            "cat fw > /dev/serial/by-id/usb-*",
            "echo AT > /dev/cu.usbserial-*",
            "echo AT > /dev/cu.usbmodem$n",
            "echo x > \"$root/dev/foo\"",
            staged,
            "echo x > ${DESTDIR}/etc/app.conf",
            "echo x > `pwd`/etc/app.conf",
            "jq . a > \"$tmp/config.json\"",
            "echo x > '$dir/.env'",
        ],
        ApprovalDecision::Approved,
    );
    assert_decision(
        &[
            "echo x > /dev/$d",
            "echo x > /dev/sd*",
            "echo x > /dev/disk/by-id/$d",
            "echo x > \"$dir/.env\"",
            "echo x > $dir/.env.local",
            "echo x > \"/etc/cron.d/$n\"",
            "echo x > ''/etc/$n",
            r"echo x > \/etc/$n",
            "echo x > $'/etc/'$n",
            "echo x > $\"/etc/\"$n",
            "echo x > '/etc/x'; echo x > \"$D/etc/x\"",
        ],
        ApprovalDecision::RequiresConfirmation,
    );
    // The combined guards ask about a staged system path, and a disk is refused.
    assert_finding(&[staged], Some("overwrite system config"));
    assert_hardline(&["echo x > \"$root/dev/sda\""]);
}

#[test]
fn valued_options_of_nice_timeout_stdbuf_and_ionice_are_skipped() {
    assert_hardline(&[
        "nice -n 5 reboot",
        "nice --adjustment 5 reboot",
        "nice --adjustment=5 reboot",
        "timeout -s KILL 5 reboot",
        "timeout -k 1 5 reboot",
        "timeout --signal KILL 5 reboot",
        "timeout --kill-after 1 5 reboot",
        "stdbuf -i 0 reboot",
        "stdbuf -o L reboot",
        "stdbuf -e 0 reboot",
        "stdbuf --input 0 reboot",
        "stdbuf --output L reboot",
        "stdbuf --error 0 reboot",
        "ionice -c 3 reboot",
        "ionice -n 7 reboot",
        "ionice --class 3 reboot",
        "ionice --classdata 7 reboot",
        "timeout \"$T\" reboot",
        "nice -n \"$P\" reboot",
    ]);
    assert_no_hardline(&[
        "nice -n reboot ls",
        "timeout reboot ls",
        "ionice -p 1 reboot",
    ]);
    assert_decision(
        &["timeout 30 reboot-check", "nice shutdown-hooks-test"],
        ApprovalDecision::Approved,
    );
}

#[test]
fn plain_arguments_of_guarded_programs_lose_their_quotes() {
    for (command, line) in [
        ("rm 'a' 'b c'", "rm a 'b c'"),
        ("rm.exe 'a'", "rm.exe a"),
        ("rm.com 'a'", "rm.com a"),
        ("ls 'a'", "ls 'a'"),
        ("$d/rm 'a'", "$d/rm 'a'"),
        ("git 'push' 'a'", "git push 'a'"),
        ("sudo git -C 'd' 'push' 'a'", "sudo git -C 'd' push 'a'"),
        ("git --no-pager 'push' 'a'", "git --no-pager push 'a'"),
        ("git -C 'd'", "git -C 'd'"),
    ] {
        let read = pipe_shell::command_lines::command_lines(command).unwrap();
        assert_eq!(read.lines[0], line, "{command:?}");
    }
}

#[test]
fn a_here_document_is_code_only_where_a_shell_reads_it_as_commands() {
    let with_code = |command: &str| format!("{command} <<'B'\nr'eboot'\nB");
    for command in [
        "sh",
        "sh -x",
        "sh -s arg",
        "fish",
        "fish -N",
        "fish --",
        "fish -C echo",
        "fish --init-command echo",
        "fish --init-command=echo",
        "fish -d 3",
        "fish -d3",
        "fish --debug 3",
        "fish --debug=3",
    ] {
        assert_eq!(
            hardline_reason(&with_code(command), false),
            Some("host shutdown/reboot/halt"),
            "{command:?}"
        );
    }
    for command in [
        "cat",
        "sh x.sh",
        "sh -c cat",
        "sh -sc cat",
        "fish x.fish",
        "fish -- x.fish",
        "fish -d 3 x.fish",
        "fish -c cat",
        "fish -ccat",
        "fish --command cat",
        "fish --comm=cat",
        "fish -c cat -c ls",
        "fish -C echo x.fish",
        "fish -C echo -- x.fish",
    ] {
        assert_eq!(
            hardline_reason(&with_code(command), false),
            None,
            "{command:?}"
        );
    }
    // Each body belongs to its own operator.
    assert_hardline(&["cat <<'A'; sh <<'B'\nnote\nA\nr'eboot'\nB"]);
    assert_no_hardline(&["cat <<'A'; sh <<'B'\nr'eboot'\nA\nnote\nB"]);
    // fish reads `\'` inside single quotes; other shells end the quote there.
    assert_hardline(&["fish <<'B'\necho 'it\\'s'; r'eboot'\nB"]);
    assert_no_hardline(&["sh <<'B'\necho 'it\\'s'; r'eboot'\nB"]);
    // The shell changes an unquoted body before the inner shell reads it.
    let ask = |command: &str| {
        pipe_shell::command_lines::command_lines(command)
            .unwrap()
            .ask
    };
    assert_eq!(ask("sh <<B\necho a\\\\b\nB"), Some(COMPUTED));
    assert_eq!(ask("sh <<'B'\necho a\\\\b\nB"), None);
}
