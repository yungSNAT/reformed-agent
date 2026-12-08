use super::*;

#[test]
fn ahead_behind_counts_nothing_when_git_cannot_compare_the_refs() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        ahead_behind(dir.path(), "HEAD", "w6r4-missing-upstream"),
        Ok((0, 0))
    );
}
