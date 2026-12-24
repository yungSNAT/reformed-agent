use super::mount_guard_tests::SavedEnv;
use super::*;

pub(super) fn assert_build_run_args_include_terminal_config_env_and_resource_flags() {
    let _lock = hermes_config::managed_gateway::test_lock::lock();
    let _env = SavedEnv::set(&[("HERMES_DOCKER_FORWARD_TEST", Some(Path::new("forwarded")))]);
    let backend = DockerBackend::new(
        None,
        Some("rust:1.90".to_string()),
        true,
        true,
        Some(2),
        Some(4096),
        Some(51200),
        true,
        Some("FOO=bar,BAZ=qux".to_string()),
        vec!["HERMES_DOCKER_FORWARD_TEST".to_string()],
        vec!["/host/cache:/cache".to_string()],
        120,
        1_048_576,
    );
    let args = backend.build_run_args("rust:1.90");
    assert!(args.windows(2).any(|w| w == ["--cpus", "2"]));
    assert!(args.windows(2).any(|w| w == ["--memory", "4096m"]));
    assert!(args
        .windows(2)
        .any(|w| w == ["--storage-opt", "size=51200m"]));
    assert!(args.windows(2).any(|w| w == ["-e", "FOO=bar"]));
    assert!(args.windows(2).any(|w| w == ["-e", "BAZ=qux"]));
    assert!(args
        .windows(2)
        .any(|w| w == ["-e", "HERMES_DOCKER_FORWARD_TEST=forwarded"]));
    assert!(args.windows(2).any(|w| w == ["-v", "/host/cache:/cache"]));
    let cwd = std::env::current_dir().expect("current working directory");
    let workspace_mount = format!("{}:/workspace", cwd.display());
    let image_index = args
        .iter()
        .position(|arg| arg == "rust:1.90")
        .expect("image argument position");
    let options = &args[..image_index];
    assert!(options
        .windows(2)
        .any(|w| w == ["-v", workspace_mount.as_str()]));
    assert!(options.windows(2).any(|w| w == ["-w", "/workspace"]));
    assert!(!args.iter().any(|arg| arg == "--rm"));
    #[cfg(unix)]
    assert!(args.iter().any(|arg| arg == "--user"));
}
