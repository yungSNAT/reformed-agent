include!("../build.rs");

#[test]
fn worktree_tracks_private_head_and_the_shared_branch() {
    let root = tempfile::tempdir().unwrap();
    let common = root.path();
    let head = common.join("worktrees/topic/HEAD");
    let heads = common.join("refs/heads");
    let branch = heads.join("topic");
    std::fs::create_dir_all(head.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&heads).unwrap();
    std::fs::write(&head, "ref: refs/heads/topic\n").unwrap();
    assert_eq!(
        git_watch_paths(&head, common),
        [head.clone(), heads.clone()]
    );
    std::fs::write(&branch, "a").unwrap();
    assert_eq!(
        git_watch_paths(&head, common),
        [head.clone(), branch.clone()]
    );

    std::fs::remove_file(&branch).unwrap();
    let packed = common.join("packed-refs");
    std::fs::write(&packed, "a refs/heads/topic\n").unwrap();
    assert_eq!(
        git_watch_paths(&head, common),
        [head.clone(), heads, packed]
    );

    std::fs::write(&head, "a\n").unwrap();
    assert_eq!(git_watch_paths(&head, common), [head]);
}

#[test]
fn reftable_watches_shared_branches_and_private_head_updates() {
    let root = tempfile::tempdir().unwrap();
    let common = root.path();
    let head = common.join("worktrees/topic/HEAD");
    let shared = common.join("reftable/tables.list");
    let private = head.parent().unwrap().join("reftable/tables.list");
    for file in [&shared, &private] {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "0001.ref\n").unwrap();
    }
    std::fs::write(&head, "ref: refs/heads/.invalid\n").unwrap();
    assert_eq!(git_watch_paths(&head, common), [head, shared, private]);
}

#[test]
fn source_archives_have_no_derived_revision() {
    let root = tempfile::tempdir().unwrap();
    assert_eq!(checkout_sha(root.path()), None);
}
