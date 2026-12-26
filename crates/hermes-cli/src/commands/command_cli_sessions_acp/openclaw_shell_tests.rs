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
fn cleaning_keeps_blocks_and_line_endings_and_a_copy_of_the_original() {
    for (name, ending) in [(".bashrc", "\n"), (".zshrc", "\r\n")] {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(name);
        let original = START_UP.replace('\n', ending);
        std::fs::write(&path, &original).unwrap();

        let found = find_openclaw_shell_refs(&[home.path().to_path_buf()]);
        assert_eq!(found, std::slice::from_ref(&path));
        clean_openclaw_shell_refs(&[home.path().join("missing"), path.clone()]);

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
