// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

const START_UP: &str = r#"# OpenClaw completion
export OPENCLAW_HOME="$HOME/.openclaw"
if [ -d "$HOME/.openclaw" ]; then
  source "$HOME/.openclaw/env"
fi
alias oc='clawdbot'
export KEEP=1"#;

const CLEANED: &str = r#"# OpenClaw completion
: # export OPENCLAW_HOME="$HOME/.openclaw"
if [ -d "$HOME/.openclaw" ]; then
  : # source "$HOME/.openclaw/env"
fi
: # alias oc='clawdbot'
export KEEP=1"#;

fn backups(home: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(home)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_string_lossy().contains(".bak."))
        .collect()
}

#[test]
fn cleanup_leaves_a_shared_search_path_for_manual_review() {
    let original = "export PATH=\"$HOME/.openclaw/bin:$HOME/bin:$PATH\"\n";
    assert_eq!(turn_off_openclaw(original), (original.to_owned(), vec![1]));
}

#[test]
fn cleanup_preserves_commands_that_share_a_line_with_a_reference() {
    let original = "export KEEP=1 # used before OpenClaw\n\
                    alias oc=clawdbot && echo ready\n\
                    source ~/.openclaw/env | cat\n\
                    export KEEP=1 OPENCLAW_HOME=~/.openclaw\n\
                    export PATH+=:~/.openclaw/bin\n";
    let (cleaned, left) = turn_off_openclaw(original);
    assert_eq!(left, [1, 2, 3, 4, 5]);
    assert_eq!(cleaned, original);
}

#[test]
fn cleanup_disables_direct_commands_but_never_edits_heredoc_text() {
    let script = "openclaw start\nclawdbot\ncat <<'END'\nalias oc=clawdbot\nEND\n";
    let (cleaned, left) = turn_off_openclaw(script);
    assert_eq!(left, [4]);
    assert_eq!(
        cleaned,
        ": # openclaw start\n: # clawdbot\ncat <<'END'\nalias oc=clawdbot\nEND\n"
    );
    let parameter = "PS1=${#x}\"\nalias oc=clawdbot\n\"\n";
    assert_eq!(
        turn_off_openclaw(parameter),
        (parameter.to_owned(), vec![2])
    );
    for prefix in [
        "# documentation <<END\n",
        "printf '<<quoted'\n",
        "cat <<< input\n",
        "echo $((1<<2))\n",
        "cat <<EOF\nexample\nEOF\n",
        "cat <<-'END'\ndata\n\tEND\n",
    ] {
        let script = format!("{prefix}openclaw start\n");
        assert_eq!(
            turn_off_openclaw(&script),
            (format!("{prefix}: # openclaw start\n"), vec![])
        );
    }
    let script = "cat <<EOF # ((text\nopenclaw start\nEOF\nopenclaw stop\n";
    assert_eq!(
        turn_off_openclaw(script),
        (
            script.replace("openclaw stop", ": # openclaw stop"),
            vec![2]
        )
    );
    let script = "cat <<'END OF TEXT'\nEND\nopenclaw start\nEND OF TEXT\n";
    assert_eq!(turn_off_openclaw(script), (script.to_owned(), vec![3]));
}

#[test]
fn cleanup_reports_references_inside_a_multiline_prompt_without_editing_them() {
    let original = "# OpenClaw\nPS1=\"\n# $(openclaw --version)\nsource ~/.openclaw/env\n\"\n";
    assert!(shell_lines(original).any(uses_openclaw));
    assert_eq!(
        turn_off_openclaw(original),
        (original.to_owned(), vec![3, 4])
    );
    let quoted = "export KEEP=\"a\\\"b\"\nalias oc=clawdbot\n";
    assert!(turn_off_openclaw(quoted)
        .0
        .ends_with(": # alias oc=clawdbot\n"));
}

#[test]
fn cleanup_keeps_the_source_until_shell_edits_succeed() {
    let home = tempfile::tempdir().unwrap();
    let source = home.path().join("old");
    std::fs::create_dir(&source).unwrap();
    let config = home.path().join(".bashrc");
    assert_eq!(
        save_shell_file(&config, "do not recreate").unwrap_err(),
        "file disappeared before backup"
    );
    assert!(!config.exists());
    let cleanup = || super::super::finish_claw_cleanup(&source, std::slice::from_ref(&config));
    assert!(cleanup().is_err());
    assert!(source.is_dir());
    std::fs::write(&config, "alias oc=clawdbot\n").unwrap();
    cleanup().unwrap();
    assert!(!source.exists());
    assert_eq!(backups(home.path()).len(), 1);
}

#[test]
fn cleaning_keeps_blocks_and_line_endings_and_a_copy_of_the_original() {
    for (name, ending) in [(".bashrc", "\n"), (".zshrc", "\r\n")] {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(name);
        let original = START_UP.replace('\n', ending);
        std::fs::write(&path, &original).unwrap();

        let found = find_openclaw_shell_refs(&[home.path().to_path_buf()]);
        assert_eq!(found, std::slice::from_ref(&path));
        clean_openclaw_shell_refs(std::slice::from_ref(&path)).unwrap();

        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            CLEANED.replace('\n', ending)
        );
        assert!(clean_file(&path).unwrap().0.is_none(), "cleaned twice");
        let kept = backups(home.path());
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(std::fs::read_to_string(&kept[0]).unwrap(), original);
        #[cfg(unix)]
        if ending == "\n" {
            let checked = std::process::Command::new("bash")
                .arg("-n")
                .arg(&path)
                .status();
            assert!(checked.map_or(true, |status| status.success()));
        }
    }
}
