use std::{fs, path::Path};

#[test]
fn recurring_ci_uses_prebuilt_tools() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows");
    let install = regex::Regex::new(r#"\bcargo\s+(?:["']?[+-][^;&|\n]*?\s+)?install\b"#).unwrap();
    assert!(install.is_match(r#"cargo "+$NIGHTLY" install cargo-fuzz"#));
    // Only build the pinned cross revision on a cache miss.
    let cached_cross = regex::Regex::new(concat!(
        r"^if ! command -v cross >/dev/null 2>&1; then\s+",
        r"cargo install cross --locked --git https://github\.com/cross-rs/cross ",
        r"--rev [0-9a-f]{40}\s+fi$",
    ))
    .unwrap();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let file = path.file_name().unwrap().to_str().unwrap();
        // Release packaging builds its own tools without trusting CI caches.
        if file == "release.yml" || !(file.ends_with(".yml") || file.ends_with(".yaml")) {
            continue;
        }
        let workflow: serde_yaml::Value = serde_yaml::from_str(&fs::read_to_string(&path).unwrap())
            .unwrap_or_else(|err| panic!("{file}: {err}"));
        for (job, spec) in workflow["jobs"].as_mapping().unwrap() {
            let Some(steps) = spec["steps"].as_sequence() else {
                continue;
            };
            for step in steps {
                let uses = step["uses"].as_str().unwrap_or_default();
                if uses.starts_with("taiki-e/install-action@") {
                    assert_eq!(
                        step["with"]["fallback"], "none",
                        "{file}: {job:?} must disable installer fallback"
                    );
                }
                let run = step["run"].as_str().unwrap_or_default().replace("\\\n", "");
                assert!(
                    !install.is_match(&run)
                        || (file == "ci-ready.yml"
                            && job == "cross-build"
                            && cached_cross.is_match(run.trim())),
                    "{file}: {job:?} should use a prebuilt tool"
                );
            }
        }
    }
}
