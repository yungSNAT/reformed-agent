use super::*;

struct MockCodeBackend;

#[async_trait]
impl CodeExecutionBackend for MockCodeBackend {
    async fn execute(
        &self,
        code: &str,
        _language: Option<&str>,
        _timeout: Option<u64>,
    ) -> Result<String, ToolError> {
        Ok(format!("Output of: {}", code))
    }
}

#[tokio::test]
async fn test_execute_code_schema() {
    let handler = ExecuteCodeHandler::new(Arc::new(MockCodeBackend));
    let schema = handler.schema();
    assert_eq!(schema.name, "execute_code");
    let rendered = serde_json::to_string(&schema.parameters).expect("schema json");
    assert!(!rendered.contains("\"python\""));
    assert!(!rendered.contains("web_search"));
    assert!(!rendered.contains("web_extract"));
    assert!(!rendered.contains("read_file"));
    assert!(rendered.contains("\"language\""));
}

#[tokio::test]
async fn test_execute_code() {
    let handler = ExecuteCodeHandler::new(Arc::new(MockCodeBackend));
    let result = handler
        .execute(json!({"code": "console.log(1+1)", "language": "javascript"}))
        .await
        .unwrap();
    assert!(result.contains("console.log(1+1)"));
}

#[tokio::test]
async fn test_execute_code_requires_language() {
    let handler = ExecuteCodeHandler::new(Arc::new(MockCodeBackend));
    let err = handler
        .execute(json!({"code": "print(1+1)"}))
        .await
        .expect_err("language is required");
    assert!(err.to_string().contains("Missing 'language' parameter"));

    let err = handler
        .execute(json!({"language": "javascript"}))
        .await
        .expect_err("code is required");
    assert!(err.to_string().contains("Missing 'code' parameter"));
}

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, b"fixture").expect("touch");
}

fn rewrite(env: &mut BTreeMap<String, String>, home: Option<&Path>) {
    apply_msix_git_path_in_env(env, Some(';'), home, Path::is_file, Path::is_dir);
}

fn path_list(items: &[&Path]) -> String {
    items
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(";")
}

#[test]
fn path_predicates_and_key_lookup_enforce_local_absolute_boundaries() {
    for bad in [
        "",
        r"\\s\s\G",
        "//s/s/G",
        r"/\s\s\G",
        r"\/s\s\G",
        r"\\?\UNC\s\s",
        r"/\?\UNC\s\s",
        "rel/g",
        "C:rel",
        "1:\\G",
        "C:",
    ] {
        assert!(!is_local_absolute_path(bad), "{bad}");
    }
    assert!(is_local_absolute_path(r"C:\Program Files\Git"));
    assert!(is_local_absolute_path("\"C:/Program Files/Git\""));
    assert_eq!(is_local_absolute_path("/usr/bin"), cfg!(not(windows)));
    assert!(is_local_absolute_path_with("/usr/bin", true));
    assert!(!is_local_absolute_path_with("/usr/bin", false));
    assert!(!is_local_absolute_path_with("//s/s/G", true));
    assert!(!is_local_absolute_path_with(r"/\s\s\G", true));
    assert!(!is_local_absolute_path_with("1:\\G", true));
    assert!(has_path_segment_ci(r"C:\Windows\SYSTEM32", "System32"));
    assert!(!has_path_segment_ci(r"C:\MyWindowsApps\Git", "WindowsApps"));
    assert_eq!(last_path_segment("C:\\Git\\cmd\\"), "cmd");
    let mut env = BTreeMap::new();
    assert_eq!(find_path_key(&env, true), None);
    env.insert("Path".into(), "a".into());
    assert_eq!(find_path_key(&env, false), None);
    assert_eq!(find_path_key(&env, true).as_deref(), Some("Path"));
    env.insert("PATH".into(), "b".into());
    assert_eq!(find_path_key(&env, false).as_deref(), Some("PATH"));
}

#[test]
fn msix_git_path_swaps_packaged_dirs_in_place_and_keeps_order() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let pkg = join_segments(root, &["WindowsApps", "Pkg", "git"]);
    let copy = join_segments(root, &["ProgramFiles", "Git"]);
    touch(&join_segments(&pkg, &["cmd", "git.exe"]));
    touch(&join_segments(&copy, &["cmd", "git.exe"]));
    let (pu, pb, pc) = (
        join_segments(&pkg, &["usr", "bin"]),
        pkg.join("bin"),
        pkg.join("cmd"),
    );
    let (ca, cu, c) = (
        join_segments(root, &["client", "WindowsApps"]),
        join_segments(&copy, &["usr", "bin"]),
        root.join("client"),
    );
    for dir in [&pu, &pb, &ca, &cu] {
        std::fs::create_dir_all(dir).expect("mkdir");
    }
    let empty = Path::new("");
    let raw = path_list(&[&c, &pu, empty, &ca, &pb, &pc]);
    let mut env = BTreeMap::from([("Path".into(), raw.clone())]);
    rewrite(&mut env, None);
    assert_eq!(env["Path"], raw);
    for unc in [r"\\evil\share", r"/\evil\share", r"\/evil\share"] {
        env.insert("ProgramFiles".into(), unc.into());
        rewrite(&mut env, None);
        assert_eq!(env["Path"], raw);
    }
    env.insert(
        "ProgramFiles".into(),
        root.join("ProgramFiles").to_string_lossy().into(),
    );
    rewrite(&mut env, None);
    assert_eq!(
        env["Path"],
        path_list(&[&c, &cu, empty, &ca, &pb, &copy.join("cmd")])
    );
}

#[test]
fn msix_git_path_handles_shared_alias_and_noops() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let mut env = BTreeMap::new();
    apply_msix_git_path_in_env(&mut env, None, None, Path::is_file, Path::is_dir);
    rewrite(&mut env, None);
    let plain = root.join("plain").to_string_lossy().into_owned();
    env.insert("PATH".into(), plain.clone());
    rewrite(&mut env, None);
    assert_eq!(env["PATH"], plain);
    let apps = join_segments(root, &["Microsoft", "WindowsApps"]);
    std::fs::create_dir_all(&apps).expect("apps");
    env.insert("PATH".into(), apps.to_string_lossy().into_owned());
    rewrite(&mut env, None);
    assert_eq!(env["PATH"], apps.to_string_lossy());
    touch(&apps.join("git.exe"));
    let hermes = root.join("hermes-home");
    let copy_cmd = join_segments(&hermes, &["tools", "git", "cmd"]);
    touch(&copy_cmd.join("git.exe"));
    rewrite(&mut env, Some(&hermes));
    let with_copy = path_list(&[&copy_cmd, &apps]);
    assert_eq!(env["PATH"], with_copy);
    rewrite(&mut env, Some(&hermes));
    assert_eq!(env["PATH"], with_copy);
}

#[test]
fn msix_git_path_prefers_existing_non_msix_git_on_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let pkg_bin = join_segments(root, &["WindowsApps", "Pkg", "git", "bin"]);
    let non_git_bin = join_segments(root, &["WindowsApps", "Pkg", "other", "bin"]);
    let path_git = root.join("PathGit");
    touch(&pkg_bin.join("git.exe"));
    touch(&join_segments(&path_git, &["cmd", "git.exe"]));
    let (other_cmd, misc) = (join_segments(root, &["Other", "cmd"]), root.join("misc"));
    let (pg_cmd, pg_bin) = (path_git.join("cmd"), path_git.join("bin"));
    for dir in [&pg_bin, &other_cmd, &non_git_bin] {
        std::fs::create_dir_all(dir).expect("mkdir");
    }
    let mut env = BTreeMap::from([(
        "PATH".into(),
        path_list(&[&misc, &other_cmd, &non_git_bin, &pkg_bin, &pg_cmd]),
    )]);
    rewrite(&mut env, None);
    assert_eq!(
        env["PATH"],
        path_list(&[&misc, &other_cmd, &non_git_bin, &pg_bin, &pg_cmd])
    );
}

#[test]
fn msix_git_bin_with_direct_git_prepends_cmd_when_copy_lacks_bin() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let pkg_bin = join_segments(root, &["WindowsApps", "Pkg", "git", "bin"]);
    let pkg_cmd = join_segments(root, &["WindowsApps", "Pkg", "git", "cmd"]);
    touch(&pkg_bin.join("git.exe"));
    touch(&pkg_cmd.join("git.exe"));

    let hermes = root.join("hermes-home");
    let copy_cmd = join_segments(&hermes, &["tools", "git", "cmd"]);
    touch(&copy_cmd.join("git.exe"));

    let mut env = BTreeMap::from([("PATH".into(), path_list(&[&pkg_bin, &pkg_cmd]))]);
    rewrite(&mut env, Some(&hermes));
    assert_eq!(env["PATH"], path_list(&[&copy_cmd, &pkg_bin, &copy_cmd]));

    // Re-running when copy_cmd is already ahead of pkg_bin does not duplicate copy_cmd.
    let mut already = BTreeMap::from([("PATH".into(), path_list(&[&copy_cmd, &pkg_bin]))]);
    rewrite(&mut already, Some(&hermes));
    assert_eq!(already["PATH"], path_list(&[&copy_cmd, &pkg_bin]));
}

#[test]
fn find_git_sibling_shell_requires_both_cmd_segment_and_git_exe() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();

    let fake_cmd = join_segments(root, &["fake", "cmd"]);
    let fake_bash = join_segments(root, &["fake", "usr", "bin", "bash.exe"]);
    std::fs::create_dir_all(&fake_cmd).expect("fake cmd");
    touch(&fake_bash);
    assert_eq!(
        find_git_sibling_shell(&fake_cmd, "bash.exe", Path::is_file),
        None
    );

    let non_cmd = join_segments(root, &["other", "tools"]);
    let other_bash = join_segments(root, &["other", "bin", "bash.exe"]);
    touch(&non_cmd.join("git.exe"));
    touch(&other_bash);
    assert_eq!(
        find_git_sibling_shell(&non_cmd, "bash.exe", Path::is_file),
        None
    );

    let real_cmd = join_segments(root, &["real", "cmd"]);
    let real_bash = join_segments(root, &["real", "bin", "bash.exe"]);
    touch(&real_cmd.join("git.exe"));
    touch(&real_bash);
    assert_eq!(
        find_git_sibling_shell(&real_cmd, "bash.exe", Path::is_file).as_deref(),
        Some(real_bash.to_string_lossy().as_ref())
    );
}

#[test]
fn msix_git_entry_enforces_local_windowsapps_and_usr_bin_git_root() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();

    let non_msix_cmd = join_segments(root, &["PathGit", "cmd"]);
    touch(&non_msix_cmd.join("git.exe"));
    assert_eq!(
        msix_git_entry(&non_msix_cmd.to_string_lossy(), Path::is_file),
        None
    );

    assert_eq!(msix_git_entry("WindowsApps/Pkg/git/cmd", |_| true), None);
    assert_eq!(
        msix_git_entry(r"\\srv\share\WindowsApps\Pkg\git\cmd", |_| true),
        None
    );

    let non_git_usr_bin = join_segments(root, &["WindowsApps", "Pkg", "other", "usr", "bin"]);
    std::fs::create_dir_all(&non_git_usr_bin).expect("usr bin");
    assert_eq!(
        msix_git_entry(&non_git_usr_bin.to_string_lossy(), Path::is_file),
        None
    );

    let non_usr_bin = join_segments(root, &["WindowsApps", "Pkg", "git", "extra", "bin"]);
    touch(&join_segments(
        root,
        &["WindowsApps", "Pkg", "git", "cmd", "git.exe"],
    ));
    std::fs::create_dir_all(&non_usr_bin).expect("extra bin");
    assert_eq!(
        msix_git_entry(&non_usr_bin.to_string_lossy(), Path::is_file),
        None
    );

    let empty_cmd = join_segments(root, &["WindowsApps", "Pkg", "empty", "cmd"]);
    std::fs::create_dir_all(&empty_cmd).expect("empty cmd");
    assert_eq!(
        msix_git_entry(&empty_cmd.to_string_lossy(), Path::is_file),
        None
    );

    let misc_pkg = join_segments(root, &["WindowsApps", "Pkg", "misc"]);
    assert_eq!(msix_git_entry(&misc_pkg.to_string_lossy(), |_| true), None);
}

#[test]
fn non_msix_git_root_from_entry_accepts_bin_and_rejects_misc_or_windowsapps() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let git_root = root.join("PathGit");
    let git_cmd = git_root.join("cmd");
    let git_bin = git_root.join("bin");
    let git_misc = git_root.join("misc");
    touch(&git_cmd.join("git.exe"));
    std::fs::create_dir_all(&git_bin).expect("bin");
    std::fs::create_dir_all(&git_misc).expect("misc");

    assert_eq!(
        non_msix_git_root_from_entry(&git_cmd.to_string_lossy(), Path::is_file),
        Some(git_root.clone())
    );
    assert_eq!(
        non_msix_git_root_from_entry(&git_bin.to_string_lossy(), Path::is_file),
        Some(git_root)
    );
    assert_eq!(
        non_msix_git_root_from_entry(&git_misc.to_string_lossy(), Path::is_file),
        None
    );

    let msix_cmd = join_segments(root, &["WindowsApps", "Pkg", "git", "cmd"]);
    touch(&msix_cmd.join("git.exe"));
    assert_eq!(
        non_msix_git_root_from_entry(&msix_cmd.to_string_lossy(), Path::is_file),
        None
    );
    assert_eq!(non_msix_git_root_from_entry("rel/cmd", |_| true), None);
    assert_eq!(non_msix_git_root_from_entry("//cmd", |_| true), None);
}
