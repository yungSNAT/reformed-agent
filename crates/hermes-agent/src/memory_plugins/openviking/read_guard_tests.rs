//! `viking_add_resource` refuses what upstream's `raise_if_read_blocked` refuses
//! before any byte leaves the machine.

use super::*;

fn refusal(source: &str) -> String {
    add_resource_payload_for_source(source, &json!({}))
        .expect_err("read-blocked source must be refused")
}

#[test]
fn add_resource_refuses_project_env_files_anywhere() {
    let tmp = tempfile::tempdir().expect("tempdir");
    for name in [".env", ".env.local", ".envrc", ".ENV.Production"] {
        let path = tmp.path().join(name);
        std::fs::write(&path, "OPENAI_API_KEY=fixture\n").expect("write env");
        let error = refusal(path.to_str().expect("utf-8 path"));
        assert!(error.starts_with("Access denied: "), "{name}: {error}");
        assert!(error.contains("environment file"), "{name}: {error}");
    }
    let example = tmp.path().join(".env.example");
    std::fs::write(&example, "OPENAI_API_KEY=\n").expect("write example");
    let (_, upload) =
        add_resource_payload_for_source(example.to_str().expect("utf-8 path"), &json!({}))
            .expect(".env.example stays uploadable");
    assert_eq!(upload.as_deref(), Some(example.as_path()));
}

#[test]
fn add_resource_refuses_nt_namespace_paths_before_touching_them() {
    for source in [
        r"\\?\UNC\fixture-host\share\notes.md",
        r"\\?\GLOBALROOT\Device\HarddiskVolume1\notes.md",
        r"\\.\PhysicalDrive0",
        r"\??\C:\notes.md",
        "//./pipe/fixture",
    ] {
        let error = refusal(source);
        assert!(
            error.contains("NT or device namespace"),
            "{source}: {error}"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn add_resource_refuses_process_files() {
    for source in [
        "/proc/self/environ",
        "/proc/self/cmdline",
        "/proc/self/maps",
    ] {
        let error = refusal(source);
        assert!(
            error.contains("device or process file"),
            "{source}: {error}"
        );
    }
}

#[test]
fn add_resource_directory_zip_leaves_out_read_blocked_files() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let docs = tmp.path().join("docs");
    std::fs::create_dir_all(docs.join("nested")).expect("mkdir");
    std::fs::write(docs.join("guide.md"), "# Guide\n").expect("write guide");
    std::fs::write(docs.join(".env"), "TOKEN=fixture\n").expect("write env");
    std::fs::write(docs.join("nested").join(".env.local"), "TOKEN=fixture\n").expect("write env");

    let (_, upload) =
        add_resource_payload_for_source(docs.to_str().expect("docs path"), &json!({}))
            .expect("payload");
    let zip_path = upload.expect("zip path");
    let mut archive =
        zip::ZipArchive::new(std::fs::File::open(&zip_path).expect("open zip")).expect("zip");
    let names: Vec<String> = (0..archive.len())
        .map(|idx| {
            archive
                .by_index(idx)
                .expect("entry")
                .name()
                .expect("name")
                .into_owned()
        })
        .collect();
    std::fs::remove_file(&zip_path).expect("cleanup zip");
    assert_eq!(names, ["guide.md"]);
}
