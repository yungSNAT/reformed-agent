//! Paths a package names: drive prefixes, names the fingerprint leaves out,
//! and server names with surrounding space.

use super::*;

#[test]
fn a_part_with_a_drive_or_colon_never_leaves_the_root_on_any_platform() {
    let root = Path::new("/r");
    let escape = "path escapes its resolved root";
    for relative in ["x/C:Windows/System32", "C:x", "x/c:", "a:b", "x/..\\C:y"] {
        assert_eq!(scoped(root, relative).unwrap_err(), escape, "{relative}");
    }
    assert_eq!(scoped(root, "x/y").unwrap(), root.join("x").join("y"));
    assert_eq!(note(stdio("./x/C:Windows/cmd.exe")), escape);
    assert_eq!(cwd_of(json!("./x/C:Windows")).unwrap_err(), escape);
    assert_eq!(cwd_of(json!("${PLUGIN_DATA}/D:x")).unwrap_err(), escape);
}

#[test]
fn commands_and_working_folders_the_fingerprint_leaves_out_are_refused() {
    let hidden = "path names a file the plugin's fingerprint does not cover";
    for command in [
        "./.git/hooks/run",
        "./.GIT/x",
        "./.Git",
        "./.disabled",
        "./bin/.DS_Store",
        "./thumbs.db",
        "./sub/Desktop.ini",
        "./x/../.git/y",
    ] {
        assert_eq!(note(stdio(command)), hidden, "{command}");
    }
    for cwd in ["./.git", "${PLUGIN_ROOT}/.git/hooks", "./.disabled"] {
        assert_eq!(cwd_of(json!(cwd)).unwrap_err(), hidden, "{cwd}");
    }
    // Only the top `.disabled` file and git's own top folder are left out.
    let (package, _f) = package(
        manifest(json!({})),
        json!({
            "a": stdio("./.disabled/run"),
            "b": stdio("./sub/.git/run"),
            "c": stdio("./.github/run"),
        }),
    );
    assert_eq!(package.servers.len(), 3, "{:?}", package.diagnostics);
    // The data folder is not fingerprinted, so its names are not refused.
    assert!(cwd_of(json!("${PLUGIN_DATA}/.git")).is_ok());
}

#[test]
fn server_names_are_trimmed_and_a_blank_one_is_refused() {
    let (package, _f) = package(
        manifest(json!({})),
        json!({" spaced ": stdio("node"), " ": stdio("node")}),
    );
    let names: Vec<&str> = package.servers.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["spaced"]);
    assert_eq!(
        package.diagnostics,
        vec![Diagnostic {
            scope: "mcp: ".into(),
            message: "invalid server entry".into()
        }]
    );
}

#[test]
fn manifest_amounts_must_survive_conversion_without_rounding() {
    let f = fixture(
        manifest(json!({})),
        Some(mcp(json!({"srv": stdio("node")}))),
    );
    let source = manifest(json!({"extensions": {"com.nousresearch.hermes": {
        "servers": {"srv":{"spend_limit":9007199254740992_u64,
            "costs":{"render":{"credits":[0, "AMOUNT"]}}}}
    }}}))
    .to_string();
    for token in [
        "9007199254740993",
        "0.10000000000000001",
        "1e-400",
        "1.00e-1",
    ] {
        fs::write(
            f.root.join("plugin.json"),
            source.replace("\"AMOUNT\"", token),
        )
        .unwrap();
        let result = load(&f.root, &f.data);
        if token == "1.00e-1" {
            assert_eq!(result.unwrap().servers[0].policy.costs["render"].high, 0.1);
        } else {
            assert!(result.unwrap_err().contains("decimal precision"), "{token}");
        }
    }
}

#[test]
fn package_json_overflow_never_reaches_the_fingerprint_observer() {
    for name in ["plugin.json", "mcp.json"] {
        let f = fixture(manifest(json!({})), None);
        fs::write(f.root.join(name), vec![b' '; MAX_JSON_BYTES + 2]).unwrap();
        let mut inspected = false;
        let result = fingerprint_with(&f.root, |entry, _| inspected |= entry == name);
        assert!(!inspected, "{name} reached the observer");
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::FileTooLarge);
        assert_eq!(
            load(&f.root, &f.data).unwrap_err(),
            format!("{name} is larger than {MAX_JSON_BYTES} bytes")
        );
    }
}

#[test]
fn parsed_commands_use_the_fingerprinted_buffer_even_if_the_file_is_replaced() {
    let f = fixture(
        manifest(json!({})),
        Some(mcp(json!({"srv": stdio("node")}))),
    );
    let expected = fingerprint(&f.root).unwrap();
    let mut parsed = None;
    let captured = fingerprint_with(&f.root, |name, bytes| {
        if name == "mcp.json" {
            fs::write(f.root.join(name), "{}").unwrap();
            parsed = Some(read_json(bytes, name));
        }
    })
    .unwrap();
    assert_eq!(expected, captured);
    assert_ne!(captured, fingerprint(&f.root).unwrap());
    assert_eq!(read_mcp(parsed, &mut Vec::new())["srv"]["command"], "node");
}

#[test]
fn the_fingerprint_is_the_folder_as_it_was_read() {
    let f = fixture(
        manifest(json!({})),
        Some(mcp(json!({"srv": stdio("node")}))),
    );
    let package = load(&f.root, &f.data).unwrap();
    assert_eq!(package.fingerprint, fingerprint(&f.root).unwrap());
    fs::write(f.root.join("extra.txt"), "edited").unwrap();
    assert_ne!(package.fingerprint, fingerprint(&f.root).unwrap());
}
