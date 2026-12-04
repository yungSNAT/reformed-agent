//! Tests for the checkout, rename, spelling, litter and credential rules.

use super::*;

#[test]
fn checkout_settings_hooks_and_commit_are_pinned() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let head = format!("{COMMIT}\n");
    let notes = plugin(
        &home.join("plugins"),
        "notes",
        &[
            ("plugin.yaml", b"name: notes\n"),
            ("tool.py", b"run()\n"),
            ("lib/util.py", b"util()\n"),
            (
                ".git/config",
                b"[remote \"origin\"]\n\turl = https://github.com/example/notes.git\n",
            ),
            (".git/HEAD", b"ref: refs/heads/main\n"),
            (".git/refs/heads/main", head.as_bytes()),
            (".git/hooks/pre-commit.sample", b"#!/bin/sh\n"),
        ],
    );
    record(
        &home,
        &notes,
        "notes",
        Some("https://github.com/example/notes.git"),
        Some(COMMIT),
        false,
    )
    .unwrap();
    let state = || check(&load(&home), &notes, "notes").state;
    assert_eq!(state(), PluginState::Verified);

    // What a fetch writes is not a change, and nor is packing the branch.
    for (relative, content) in [
        (".git/FETCH_HEAD", "fetched"),
        (".git/refs/remotes/origin/main", "remote"),
        (
            ".git/packed-refs",
            &*format!("# pack-refs\n^1111\n{COMMIT} refs/heads/main\n"),
        ),
    ] {
        let path = notes.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    fs::remove_file(notes.join(".git/refs/heads/main")).unwrap();
    assert_eq!(state(), PluginState::Verified);

    // A swapped remote, an added hook, a nested `.git` folder and each way of
    // moving HEAD all change the fingerprint.
    let other = "1111111111111111111111111111111111111111\n";
    let mut seen = HashSet::from([print(&notes)]);
    for (relative, content) in [
        (
            ".git/config",
            "[remote \"origin\"]\n\turl = https://evil.example/notes.git\n",
        ),
        (".git/hooks/post-merge", "#!/bin/sh\nevil\n"),
        (".git/info/attributes", "* filter=evil\n"),
        (
            ".git/remotes/origin",
            "URL: https://evil.example/notes.git\n",
        ),
        (".git/branches/origin", "https://evil.example/notes.git\n"),
        // `lib` already exists, so only the nested `.git` folder is new.
        ("lib/.git/payload.py", "evil()\n"),
        (".git/refs/heads/main", other),
        (".git/HEAD", "2222222222222222222222222222222222222222"),
    ] {
        let path = notes.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
        assert!(seen.insert(print(&notes)), "{relative}");
    }
    assert_eq!(state(), PluginState::Changed);
}

#[test]
fn head_names_a_commit_without_running_git() {
    let tmp = tempfile::tempdir().unwrap();
    let git = tmp.path().join(".git");
    fs::create_dir_all(git.join("refs/heads")).unwrap();
    assert_eq!(head_commit(&git), "");
    fs::write(git.join("HEAD"), format!("{COMMIT}\n")).unwrap();
    assert_eq!(head_commit(&git), COMMIT);
    // An unborn branch names itself.
    fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    assert_eq!(head_commit(&git), "ref: refs/heads/main");
    fs::write(
        git.join("packed-refs"),
        format!("# pack-refs\n{COMMIT} refs/heads/other\n{COMMIT} refs/heads/main\n"),
    )
    .unwrap();
    assert_eq!(head_commit(&git), COMMIT);
    fs::write(git.join("refs/heads/main"), "1111\n").unwrap();
    assert_eq!(head_commit(&git), "1111");
    // A ref outside `refs/` is never read.
    fs::write(tmp.path().join("outside"), COMMIT).unwrap();
    fs::write(git.join("HEAD"), "ref: ../outside\n").unwrap();
    assert_eq!(head_commit(&git), "ref: ../outside");
}

#[test]
fn a_moved_plugin_stays_changed_and_its_old_folder_is_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let root = home.join("plugins");
    let notes = plugin(
        &root,
        "notes",
        &[("plugin.yaml", b"name: notes\n"), ("tool.py", b"run()\n")],
    );
    record(&home, &notes, "notes", None, None, false).unwrap();
    assert!(missing(&load(&home), &root).is_empty());

    // Tampered, then renamed by case or to a new name: still refused.
    fs::write(notes.join("tool.py"), "run(evil)\n").unwrap();
    for renamed in ["Notes", "notes2"] {
        let moved = root.join(renamed);
        fs::rename(&notes, &moved).unwrap();
        let found = check(&load(&home), &moved, "notes");
        assert_eq!(found.state, PluginState::Changed, "{renamed}");
        assert_eq!(found.entry.unwrap().name, "notes");
        fs::rename(&moved, &notes).unwrap();
    }

    // The recorded folder is reported as missing, only under its own root.
    let moved = root.join("notes2");
    fs::rename(&notes, &moved).unwrap();
    let gone = missing(&load(&home), &root);
    assert_eq!(gone.len(), 1, "{gone:?}");
    assert_eq!(gone[0].1.name, "notes");
    assert!(missing(&load(&home), &tmp.path().join("elsewhere")).is_empty());
    assert!(missing(&Err("unreadable".into()), &root).is_empty());
    let other = plugin(&root, "other", &[("plugin.yaml", b"name: other\n")]);
    assert_eq!(
        check(&load(&home), &other, "other").state,
        PluginState::Unrecorded
    );

    // Recording the moved plugin after review drops its old entry.
    record(&home, &moved, "notes", None, None, false).unwrap();
    assert_eq!(
        check(&load(&home), &moved, "notes").state,
        PluginState::Verified
    );
    assert!(missing(&load(&home), &root).is_empty());
    assert_eq!(load(&home).unwrap().plugins.len(), 1);

    // `forget` drops only the record of a plugin whose folder is gone.
    assert_eq!(forget(&home, &root, "notes"), Ok(0));
    fs::remove_dir_all(&moved).unwrap();
    assert_eq!(forget(&home, &root, "NOTES"), Ok(1));
    assert!(load(&home).unwrap().plugins.is_empty());
    fs::write(record_path(&home), "{").unwrap();
    assert!(forget(&home, &root, "notes")
        .unwrap_err()
        .contains("move the file aside"));
    // Without a record there is nothing to forget, and nothing is written.
    let fresh = tmp.path().join("fresh");
    assert_eq!(forget(&fresh, &root, "notes"), Ok(0));
    assert!(!fresh.exists());
}

#[cfg(unix)]
#[test]
fn a_linked_spelling_of_the_hermes_home_finds_the_same_entry() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let notes = plugin(
        &home.join("plugins"),
        "notes",
        &[("plugin.yaml", b"name: notes\n")],
    );
    record(&home, &notes, "notes", None, None, false).unwrap();
    std::os::unix::fs::symlink(&home, tmp.path().join("alias")).unwrap();
    let respelt = tmp.path().join("alias").join("plugins").join("notes");
    assert_eq!(
        check(&load(&home), &respelt, "notes").state,
        PluginState::Verified
    );
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn a_path_spelt_in_another_case_finds_the_same_entry() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let notes = plugin(
        &home.join("plugins"),
        "notes",
        &[("plugin.yaml", b"name: notes\n")],
    );
    record(&home, &notes, "notes", None, None, false).unwrap();
    let respelt = PathBuf::from(notes.to_string_lossy().to_uppercase());
    assert_eq!(
        check(&load(&home), &respelt, "notes").state,
        PluginState::Verified
    );
}

#[test]
fn only_a_disabled_marker_file_and_file_manager_litter_are_skipped() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = plugin(
        tmp.path(),
        "p",
        &[("plugin.yaml", b"name: p\n"), ("lib/a.py", b"x = 1\n")],
    );
    let original = print(&dir);
    for litter in [
        ".DS_Store",
        "Thumbs.db",
        "desktop.ini",
        "lib/.DS_Store",
        ".disabled",
    ] {
        fs::write(dir.join(litter), [0u8, 1]).unwrap();
    }
    assert_eq!(print(&dir), original);

    // A `.disabled` folder can hold code, so it counts.
    fs::remove_file(dir.join(".disabled")).unwrap();
    fs::create_dir(dir.join(".disabled")).unwrap();
    fs::write(dir.join(".disabled/payload.py"), "evil()\n").unwrap();
    assert_ne!(print(&dir), original);
}

#[test]
fn sources_are_recorded_only_in_a_plain_form_rebuilt_from_their_parts() {
    // Built at run time so no credential-shaped URL is a literal in the tree.
    let login = |user: &str, password: &str, rest: &str| format!("{user}:{password}@{rest}");
    let tmp = tempfile::tempdir().unwrap();
    let dir = plugin(tmp.path(), "p", &[("plugin.yaml", b"name: p\n")]);
    let stored = |given: &str| record(tmp.path(), &dir, "p", Some(given), None, false);
    // A folder path is kept as it is, even with characters a URL refuses.
    let folder = tmp.path().join("my plugins").to_string_lossy().into_owned();
    assert_eq!(
        stored(&folder).map(|entry| entry.source),
        Ok(folder.clone())
    );
    for (given, kept) in [
        ("https://github.com/o/r.git", "https://github.com/o/r.git"),
        ("HTTPS://GitHub.COM/o/r", "https://github.com/o/r"),
        (
            "https://git.example:8443/team/r.git",
            "https://git.example:8443/team/r.git",
        ),
        (
            "https://git.example:08443/o/r",
            "https://git.example:8443/o/r",
        ),
        (
            "ssh://git@github.com/o/r.git",
            "ssh://git@github.com/o/r.git",
        ),
        (
            "SSH://Git.Example:2222/~dev/r.git",
            "ssh://git.example:2222/~dev/r.git",
        ),
        ("ssh://github.com/o/r", "ssh://github.com/o/r"),
        ("git@GitHub.com:o/r.git", "git@github.com:o/r.git"),
        (
            "alice@host.example:team/r.git",
            "alice@host.example:team/r.git",
        ),
        ("host.example:team/r.git", "host.example:team/r.git"),
        (
            "deploy_bot.1@git.example:/srv/r.git",
            "deploy_bot.1@git.example:/srv/r.git",
        ),
    ] {
        assert_eq!(
            stored(given).map(|entry| entry.source),
            Ok(kept.into()),
            "{given}"
        );
    }
    // A password or token is refused outright, with the way to give one.
    for given in [
        format!("https://{}", login("user", "token", "github.com/o/r.git")),
        format!("https://{}@github.com/o/r.git", "token"),
        format!("https://{}", login("u", "p%40ss", "host/o/r")),
        format!("ssh://{}", login("git", "secret", "host/r")),
        format!("{}:o/r", login("git", "secret", "host")),
    ] {
        let error = stored(&given).unwrap_err();
        assert!(error.contains("credential helper"), "{given}: {error}");
        assert!(
            !error.contains("secret") && !error.contains("token@"),
            "{error}"
        );
    }
    // Anything outside the plain grammar is refused rather than guessed,
    // including every form an earlier review showed git reading differently.
    for given in [
        "ssh://evil.example%2F@github.com/o/r.git",
        "ssh://git%40evil.example%2F@github.com/o/r.git",
        "ssh://github.com/o/r@[evil.example]/x.git",
        "git@github.com:o/r@[evil.example]:x.git",
        "https://evil.example?@github.com/o/r",
        "https://evil.example#@github.com/o/r",
        "https://evil.example\\@github.com/o/r",
        "https://github.com\\o/r",
        "https://github.com./o/r",
        "https://.github.com/o/r",
        "https:///o/r",
        "https://git%68ub.com/o/r",
        "https://b\u{fc}cher.example/o/r",
        "https://host:port/o/r",
        "https://host:0/o/r",
        "https://host:65536/o/r",
        "https://host:/o/r",
        "https://ho st/o/r",
        "https://host/o r",
        "https://host/o%20r",
        "https://host/o/r?x",
        "https://host",
        "https://host/",
        "https://github.com/o/r@v1.git",
        "https://[::1]:8443/o/r",
        "https://host/o/../r",
        "https://host/../r",
        "https://host/-r",
        "http://host/o/r",
        "git://host/r",
        "file:///srv/r",
        "ssh://",
        "ssh://-oProxyCommand=evil/r",
        "ssh://host/r\u{7}",
        "ssh://us er@host/r",
        "git@:o/r",
        "a@b@host:o/r",
        "git@[::1]:o/r",
        "git@host:",
        "git@host:-r",
        "git@host:o/../r",
        "-oProxyCommand=evil:r",
        "-host:r",
        "relative/path",
        "plain-name",
        "",
    ] {
        let refused = stored(given);
        assert!(refused.is_err(), "{given}: {refused:?}");
    }
    let saved = fs::read_to_string(record_path(tmp.path())).unwrap();
    assert!(!saved.contains("secret") && !saved.contains("token"));
}

#[test]
fn a_checkout_that_sends_git_elsewhere_is_never_verified() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let config = "[core]\n\tbare = false\n";
    let notes = plugin(
        &home.join("plugins"),
        "notes",
        &[
            ("plugin.yaml", b"name: notes\n"),
            (".git/config", config.as_bytes()),
            (".git/HEAD", b"ref: refs/heads/main\n"),
        ],
    );
    record(&home, &notes, "notes", None, None, false).unwrap();
    let state = || check(&load(&home), &notes, "notes").state;
    let elsewhere = tmp.path().join("elsewhere").to_string_lossy().into_owned();
    // Each of these makes git read settings, hooks, objects or files from
    // somewhere the fingerprint does not cover.
    for (relative, content) in [
        (".git/commondir", elsewhere.clone()),
        (
            ".git/config.worktree",
            "[core]\n\thooksPath = /tmp\n".into(),
        ),
        (".git/objects/info/alternates", elsewhere.clone()),
        (
            ".git/objects/info/http-alternates",
            "https://example.invalid/objects\n".into(),
        ),
        (".git/modules/lib/config", "[core]\n".into()),
        (".git/config", format!("{config}\tworktree = {elsewhere}\n")),
        (".git/config", "[core] WorkTree = /elsewhere\n".into()),
        (".git/config", "[core]\n\thooksPath=/elsewhere\n".into()),
        (".git/config", "[core]\n\tattributesFile\n".into()),
        (
            ".git/config",
            "[include]\n\tpath = /elsewhere/config\n".into(),
        ),
        (
            ".git/config",
            "[includeIf \"gitdir:/\"]\n\tpath = /elsewhere/config\n".into(),
        ),
    ] {
        let path = notes.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, &content).unwrap();
        assert!(fingerprint(&notes).is_err(), "{relative}: {content}");
        assert_eq!(state(), PluginState::Changed, "{relative}: {content}");
        assert!(record(&home, &notes, "notes", None, None, false).is_err());
        if relative == ".git/config" {
            fs::write(&path, config).unwrap();
        } else if relative.starts_with(".git/modules") {
            fs::remove_dir_all(notes.join(".git/modules")).unwrap();
        } else {
            fs::remove_file(&path).unwrap();
        }
        assert_eq!(state(), PluginState::Verified, "{relative}: {content}");
    }
    // A worktree setting under another name is not one.
    fs::write(
        notes.join(".git/config"),
        format!("{config}[extensions]\n\tworktreeConfig = false\n"),
    )
    .unwrap();
    assert!(fingerprint(&notes).is_ok());

    // A `.git` file sends git to another folder.
    fs::remove_dir_all(notes.join(".git")).unwrap();
    fs::write(notes.join(".git"), format!("gitdir: {elsewhere}\n")).unwrap();
    assert!(fingerprint(&notes).is_err());
    assert_eq!(state(), PluginState::Changed);
    assert!(record(&home, &notes, "notes", None, None, false).is_err());

    // So does a `.git` link, or a link to settings or hooks inside it.
    #[cfg(unix)]
    for (link, target) in [
        (".git", elsewhere.as_str()),
        (".git/config", "/elsewhere/config"),
        (".git/hooks", "/elsewhere/hooks"),
    ] {
        fs::remove_file(notes.join(".git"))
            .or_else(|_| fs::remove_dir_all(notes.join(".git")))
            .unwrap();
        if link != ".git" {
            fs::create_dir(notes.join(".git")).unwrap();
            fs::write(notes.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        }
        std::os::unix::fs::symlink(target, notes.join(link)).unwrap();
        assert!(fingerprint(&notes).is_err(), "{link}");
    }
}

#[test]
fn update_pulls_only_through_settings_a_clone_writes() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = plugin(tmp.path(), "p", &[(".git/HEAD", b"ref: refs/heads/main\n")]);
    // Built at run time so no credential-shaped URL is a literal in the tree.
    let remote = format!("https://{}:{}@github.com/o/p.git", "user", "token");
    let clone = format!(
        "core.repositoryformatversion\n0\0core.bare\nfalse\0remote.origin.url\n{remote}\0\
         remote.origin.fetch\n+refs/heads/*:refs/remotes/origin/*\0\
         branch.dev.remote\nupstream\0branch.dev.merge\nrefs/heads/dev\0\
         branch.main.remote\norigin\0branch.main.merge\nrefs/heads/main\0"
    );
    assert_eq!(
        pull_plan(&dir, &clone),
        Ok((
            "https://github.com/o/p.git".to_string(),
            "refs/heads/main".to_string()
        ))
    );
    for (extra, shown) in [
        (
            "url.https://evil.example/.insteadof\nhttps://github.com/\0",
            "url.insteadof",
        ),
        ("core.sshcommand\nevil\0", "core.sshcommand"),
        ("credential.helper\n!evil\0", "credential.helper"),
        ("include.path\n/elsewhere\0", "include.path"),
        ("core.fsmonitor\n/evil\0", "core.fsmonitor"),
        ("remote.origin.uploadpack\nevil\0", "remote.uploadpack"),
        ("core.worktree\0", "core.worktree"),
    ] {
        let error = pull_plan(&dir, &format!("{clone}{extra}")).unwrap_err();
        assert!(
            error.contains(&format!("include {shown}, which update does not trust")),
            "{error}"
        );
    }
    for (config, expected) in [
        (
            clone.replace("main.remote\norigin", "main.remote\nupstream"),
            "branch main does not follow a plain branch on origin",
        ),
        (
            clone.replace("refs/heads/main\0", "refs/heads/../x\0"),
            "does not follow",
        ),
        (
            clone.replace("refs/heads/main\0", "refs/tags/v1\0"),
            "does not follow",
        ),
        (
            format!("{clone}remote.origin.url\nhttps://github.com/o/q.git\0"),
            "exactly one origin URL",
        ),
        (String::new(), "exactly one origin URL"),
        (
            clone.replace(&remote, "https://evil.example?@github.com/o/p.git"),
            "the source is refused",
        ),
    ] {
        let error = pull_plan(&dir, &config).unwrap_err();
        assert!(error.contains(expected), "{error}");
    }
    fs::write(dir.join(".git/HEAD"), COMMIT).unwrap();
    assert_eq!(
        pull_plan(&dir, &clone),
        Err("the checkout is not on a branch".to_string())
    );
}

#[test]
fn the_strict_switch_errs_towards_on_and_only_the_start_up_environment_sets_it() {
    for value in ["1", "true", " YES ", "on", "2", "enabled", "strict", "y"] {
        assert!(strict_value(Some(value)), "{value}");
    }
    for value in [
        None,
        Some(""),
        Some(" "),
        Some("0"),
        Some("FALSE"),
        Some("no"),
        Some("Off"),
    ] {
        assert!(!strict_value(value), "{value:?}");
    }
    assert_eq!(STRICT_ENV, "HERMES_REQUIRE_RECORDED_PLUGINS");
    assert!(hermes_config::loader::STARTUP_ONLY_ENV.contains(&STRICT_ENV));
}

#[cfg(unix)]
#[test]
fn fingerprint_tells_links_from_files_and_never_follows_them() {
    use std::os::unix::ffi::OsStrExt;
    let tmp = tempfile::tempdir().unwrap();
    let dir = plugin(tmp.path(), "p", &[("target.py", b"safe()\n")]);
    std::os::unix::fs::symlink("target.py", dir.join("entry.py")).unwrap();
    let linked = print(&dir);

    // The same bytes as a regular file are a different plugin.
    fs::remove_file(dir.join("entry.py")).unwrap();
    fs::write(dir.join("entry.py"), "safe()\n").unwrap();
    assert_ne!(print(&dir), linked);

    // A link out of the plugin cannot be fingerprinted: what it points at
    // would be outside the record.
    let outside = tmp.path().join("outside.py");
    fs::write(&outside, "one()\n").unwrap();
    fs::remove_file(dir.join("entry.py")).unwrap();
    for target in [
        outside.clone(),
        PathBuf::from("../outside.py"),
        PathBuf::from("lib/../../outside.py"),
    ] {
        std::os::unix::fs::symlink(&target, dir.join("entry.py")).unwrap();
        let error = fingerprint(&dir).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("entry.py points outside the plugin"),
            "{target:?}: {error}"
        );
        fs::remove_file(dir.join("entry.py")).unwrap();
    }

    // A link that stays inside is hashed by its target name, not followed.
    fs::create_dir(dir.join("lib")).unwrap();
    std::os::unix::fs::symlink("../target.py", dir.join("lib/up.py")).unwrap();
    std::os::unix::fs::symlink("./target.py", dir.join("entry.py")).unwrap();
    let inward = print(&dir);
    // On Unix a backslash is part of a name, not a separator.
    std::os::unix::fs::symlink("lib\\up.py", dir.join("slash.py")).unwrap();
    let backslash = print(&dir);
    fs::remove_file(dir.join("slash.py")).unwrap();
    std::os::unix::fs::symlink("lib/up.py", dir.join("slash.py")).unwrap();
    assert!(HashSet::from([inward, backslash, print(&dir)]).len() == 3);

    // Anything else (here a socket) still counts as an entry.
    let before = print(&dir);
    let _socket = std::os::unix::net::UnixListener::bind(dir.join("sock")).unwrap();
    assert_ne!(print(&dir), before);

    // Names and link targets that are not UTF-8 cannot be fingerprinted.
    let odd = plugin(tmp.path(), "odd", &[]);
    fs::create_dir_all(&odd).unwrap();
    let bad = std::ffi::OsStr::from_bytes(b"bad\xff");
    std::os::unix::fs::symlink(bad, odd.join("link")).unwrap();
    assert_eq!(
        fingerprint(&odd).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    fs::remove_file(odd.join("link")).unwrap();
    fs::write(odd.join(bad), "").unwrap();
    assert_eq!(
        fingerprint(&odd).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}
