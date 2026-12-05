/// Config/state root shared by CLI, `hermes gateway`, cron, and `webhooks.json`.
fn hermes_state_root(cli: &Cli) -> PathBuf {
    state_dir(cli.config_dir.as_deref().map(Path::new))
}

fn gateway_pid_path_for_cli(cli: &Cli) -> PathBuf {
    gateway_pid_path_in(hermes_state_root(cli))
}

const ROUTE_AUTOTUNE_ENV_KEYS: &[&str] = &[
    "HERMES_SMART_ROUTING_LEARNING_ALPHA",
    "HERMES_SMART_ROUTING_LEARNING_CHEAP_BIAS",
    "HERMES_SMART_ROUTING_LEARNING_SWITCH_MARGIN",
    "HERMES_SMART_ROUTING_LEARNING_TTL_SECS",
    "HERMES_SMART_ROUTING_LEARNING_HALF_LIFE_SECS",
];

fn route_autotune_env_path_for_cli(cli: &Cli) -> PathBuf {
    hermes_state_root(cli)
        .join("logs")
        .join("route-autotune.env")
}

fn parse_simple_env_file(path: &Path) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    let Ok(raw) = std::fs::read_to_string(path) else {
        return out;
    };
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let body = trimmed.strip_prefix("export ").unwrap_or(trimmed);
        let Some((key, value)) = body.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let value = value
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .to_string();
        out.insert(key.to_string(), value);
    }
    out
}

fn apply_route_autotune_env_overrides(cli: &Cli) -> Vec<String> {
    let path = route_autotune_env_path_for_cli(cli);
    if !path.exists() {
        return Vec::new();
    }
    let parsed = parse_simple_env_file(&path);
    let mut applied = Vec::new();
    for key in ROUTE_AUTOTUNE_ENV_KEYS {
        if std::env::var(key)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .is_some()
        {
            continue;
        }
        if let Some(value) = parsed.get(*key) {
            std::env::set_var(key, value);
            applied.push((*key).to_string());
        }
    }
    applied
}

fn read_gateway_pid(path: &Path) -> Option<u32> {
    let raw = std::fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(pid) = trimmed.parse::<u32>() {
        return Some(pid);
    }
    let json: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    let pid = json.get("pid")?.as_u64()?;
    u32::try_from(pid).ok()
}

/// Writes the pid file whole, through a sibling temp file renamed into place, so `gateway stop`
/// reading it meanwhile finds the old pid or the new one, never an emptied file.
fn write_gateway_pid(path: &Path, pid: u32) -> std::io::Result<()> {
    hermes_config::atomic_write_bytes(path, format!("{pid}\n").as_bytes())
        .map_err(|e| std::io::Error::other(e.to_string()))
}

/// Why `gateway stop` found no live pid but a run still holds the home's `gateway.lock`: the
/// first stop removed the pid file and the run is still shutting down. A lock that cannot be
/// tested reads as held.
#[cfg(unix)]
fn gateway_still_stopping(home: &Path) -> Option<String> {
    hermes_desktop_gateway::local::lock_held(home).then(|| {
        format!(
            "Gateway stop: a gateway still holds {}/gateway.lock, so it is starting or still stopping (or the lock cannot be tested); run stop again once it has written gateway.pid.",
            home.display()
        )
    })
}

#[cfg(not(unix))]
fn gateway_still_stopping(_home: &Path) -> Option<String> {
    None
}

/// Removes a stale pid file. `gateway.lock` stays: its `flock`, not its presence, says whether
/// an owner runs, and unlinking a live owner's lock would let a second owner claim the home.
fn cleanup_stale_gateway_metadata(pid_path: &Path) {
    let _ = std::fs::remove_file(pid_path);
}

/// Use the CLI's parser so an option value named "gateway" cannot select a service.
#[cfg(any(unix, test))]
fn native_process_cli<S: AsRef<std::ffi::OsStr>>(args: &[S]) -> Option<Cli> {
    let exe = Path::new(args.first()?.as_ref()).file_name()?.to_str()?;
    if !matches!(exe, "reformed" | "reformed-agent" | "hermes") {
        return None;
    }
    Cli::try_parse_from(args.iter().map(|arg| arg.as_ref())).ok()
}

#[cfg(any(unix, test))]
fn hosts_gateway(cli: Cli) -> bool {
    matches!(cli.command, Some(CliCommand::Gateway(args))
        if matches!(args.action.as_deref(), None | Some("run" | "start" | "restart")))
}

#[cfg(any(unix, test))]
fn looks_like_gateway_process<S: AsRef<std::ffi::OsStr>>(args: &[S]) -> bool {
    if let Some(cli) = native_process_cli(args) {
        return hosts_gateway(cli);
    }
    let mut args = args.iter().map(|arg| arg.as_ref());
    let Some(exe) = args
        .next()
        .and_then(|s| Path::new(s).file_name())
        .and_then(|s| s.to_str())
    else {
        return false;
    };
    if exe == "hermes-gateway" {
        return true;
    }
    if !exe
        .strip_prefix("python")
        .is_some_and(|v| v.chars().all(|c| c.is_ascii_digit() || c == '.'))
    {
        return false;
    }
    match args.next() {
        Some(module) if module == "-m" && args.next().is_some_and(|s| s == "hermes_cli.main") => {}
        Some(script) if Path::new(script).ends_with("hermes_cli/main.py")
            || Path::new(script).ends_with("bin/hermes") => {}
        Some(script) => return Path::new(script).ends_with("gateway/run.py"),
        None => return false,
    }
    let argv = std::iter::once(std::ffi::OsStr::new("hermes")).chain(args);
    Cli::try_parse_from(argv).is_ok_and(hosts_gateway)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn process_arguments(pid: u32) -> Option<Vec<std::ffi::OsString>> {
    let base = PathBuf::from(format!("/proc/{pid}"));
    let exe = std::fs::read_link(base.join("exe")).ok()?;
    unpack_process_arguments(exe, &std::fs::read(base.join("cmdline")).ok()?)
}

#[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd", all(unix, test)))]
fn unpack_process_arguments(exe: PathBuf, cmdline: &[u8]) -> Option<Vec<std::ffi::OsString>> {
    use std::os::unix::ffi::OsStrExt;
    let mut args = cmdline.strip_suffix(&[0])?.split(|byte| *byte == 0);
    if args.next()?.is_empty() {
        return None;
    }
    Some(
        std::iter::once(exe.into_os_string())
            .chain(args.map(|arg| std::ffi::OsStr::from_bytes(arg).to_owned()))
            .collect(),
    )
}

/// Darwin's KERN_PROCARGS2 starts with argc and a padded executable path.
/// Decode exactly argc argument strings, preserving spaces and non-UTF-8 paths.
#[cfg(any(target_os = "macos", all(unix, test)))]
fn darwin_process_arguments(bytes: &[u8]) -> Option<Vec<std::ffi::OsString>> {
    use std::os::unix::ffi::OsStrExt;
    let (count, data) = bytes.split_at_checked(size_of::<libc::c_int>())?;
    let count = usize::try_from(libc::c_int::from_ne_bytes(count.try_into().ok()?)).ok()?;
    let end = data.iter().position(|byte| *byte == 0)?;
    let exe = Path::new(std::ffi::OsStr::from_bytes(&data[..end]));
    let first = end + data[end..].iter().position(|byte| *byte != 0)?;
    let mut data = &data[first..];
    let mut args = Vec::new();
    for i in 0..count {
        let end = data.iter().position(|byte| *byte == 0)?;
        if i == 0 {
            args.push(
                exe.canonicalize()
                    .unwrap_or_else(|_| exe.to_owned())
                    .into_os_string(),
            );
        } else {
            args.push(std::ffi::OsStr::from_bytes(&data[..end]).to_owned());
        }
        data = &data[end + 1..];
    }
    (!args.is_empty()).then_some(args)
}

#[cfg(target_os = "macos")]
fn process_arguments(pid: u32) -> Option<Vec<std::ffi::OsString>> {
    let mut mib = [
        libc::CTL_KERN,
        libc::KERN_PROCARGS2,
        i32::try_from(pid).ok()?,
    ];
    // SAFETY: sysconf has no pointer arguments. ARG_MAX bounds the kernel's reply.
    let mut size = usize::try_from(unsafe { libc::sysconf(libc::_SC_ARG_MAX) }).ok()?;
    let mut data = vec![0_u8; size];
    // SAFETY: mib has 3 integers, data has size writable bytes and the null
    // new-value pointer makes this a read-only query.
    let result = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            data.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if result != 0 {
        return None;
    }
    darwin_process_arguments(data.get(..size)?)
}

/// FreeBSD's binary sysctl output preserves the kernel's argument boundaries.
#[cfg(target_os = "freebsd")]
fn process_arguments(pid: u32) -> Option<Vec<std::ffi::OsString>> {
    use std::os::unix::ffi::OsStrExt;
    let read = |field: &str| {
        let output = std::process::Command::new("/sbin/sysctl")
            .args(["-bn", &format!("kern.proc.{field}.{pid}")]).output().ok()?;
        output.status.success().then_some(output.stdout)
    };
    let path = read("pathname")?;
    let path = std::ffi::OsStr::from_bytes(path.strip_suffix(&[0]).unwrap_or(&path));
    let exe = Path::new(path);
    if !exe.is_absolute() { return None; }
    let cmdline = read("args")?;
    let name = Path::new(std::ffi::OsStr::from_bytes(cmdline.split(|&byte| byte == 0).next()?));
    if name.file_name()? != exe.file_name()? { return None; }
    unpack_process_arguments(exe.to_owned(), &cmdline)
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd"))))]
fn process_arguments(pid: u32) -> Option<Vec<std::ffi::OsString>> {
    let ps = |field: &str| {
        let output = std::process::Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", field]).output().ok()?;
        if !output.status.success() { return None; }
        String::from_utf8(output.stdout).ok()
    };
    portable_gateway_arguments(ps("comm=")?.trim(), ps("args=")?.trim())
}

/// A portable ps listing has lost argv boundaries. Accept only complete fixed
/// service invocations. An unrecognised rendering cannot authorise a signal.
#[cfg(all(unix, any(test, not(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd")))))]
fn portable_gateway_arguments(comm: &str, line: &str) -> Option<Vec<std::ffi::OsString>> {
    let exe = Path::new(comm);
    let name = exe.file_name()?.to_str()?;
    if !matches!(name, "reformed" | "reformed-agent" | "hermes" | "hermes-gateway") {
        return Some(vec![exe.as_os_str().to_owned()]);
    }
    for program in [comm, name] {
        let Some(tail) = line.strip_prefix(program) else { continue; };
        if matches!(tail, " gateway" | " gateway run" | " gateway run --quiet" | " gateway start" | " gateway restart")
            || (name == "hermes-gateway" && tail.is_empty())
        {
            return Some(std::iter::once(exe.as_os_str().to_owned())
                .chain(tail.split_ascii_whitespace().map(std::ffi::OsString::from)).collect());
        }
    }
    None
}

#[cfg(unix)]
fn gateway_process_identity(pid: u32) -> Option<bool> {
    if !process_pid_is_alive(pid) {
        return Some(false);
    }
    process_arguments(pid).map(|args| looks_like_gateway_process(&args))
}

#[cfg(not(unix))]
fn gateway_process_identity(_pid: u32) -> Option<bool> {
    Some(false)
}

fn gateway_pid_is_alive(pid: u32) -> bool {
    gateway_process_identity(pid) == Some(true)
}

fn verified_gateway_pid_file(path: &Path) -> Result<Option<u32>, AgentError> {
    match read_gateway_pid(path) {
        Some(pid) if gateway_process_identity(pid).is_none() => Err(AgentError::Config(format!(
            "Cannot verify gateway PID {pid}. Its PID file has been retained."
        ))),
        pid => Ok(pid),
    }
}

/// Whether `pid`, read from `gateway.pid`, is the gateway running for `home`, so `gateway stop`
/// and `restart` may signal it and `run` defers to it. Where the home's `gateway.lock` is in use,
/// only the pid its live holder names is, so a pid the kernel reused for another process is never
/// signalled; it must also pass the liveness and command-line check, as a run rewrites the record
/// only once it holds the lock. A lock that cannot be used, a lock this user cannot write or a
/// home too deep for local mode, whose run claims no lock, keeps only that check.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "android", target_os = "macos"))))]
fn gateway_pid_owns_home(home: &Path, pid: u32) -> bool {
    use hermes_desktop_gateway::local::{lock_holder, LockHolder};
    matches!(lock_holder(home), Ok(LockHolder::Held(Some(holder))) if holder == pid)
        && gateway_pid_is_alive(pid)
}

#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
fn gateway_pid_owns_home(home: &Path, pid: u32) -> bool {
    use hermes_desktop_gateway::local::{self, LockHolder};
    if !local::control_socket_fits(home) || !lock_writable(home) {
        return gateway_pid_is_alive(pid);
    }
    match local::lock_holder(home) {
        Ok(LockHolder::Free) => false,
        Ok(LockHolder::Held(holder)) if holder != Some(pid) => false,
        // The holder's pid, or a lock the run's claim refuses as well.
        _ => gateway_pid_is_alive(pid),
    }
}

/// Whether a run could claim `<home>/gateway.lock`: it is absent, or this user may open it for
/// writing. A run that cannot goes on without the lock.
#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
fn lock_writable(home: &Path) -> bool {
    use std::os::unix::fs::OpenOptionsExt;
    match std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(home.join("gateway.lock"))
    {
        Ok(_) => true,
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

#[cfg(not(unix))]
fn gateway_pid_owns_home(_home: &Path, pid: u32) -> bool {
    gateway_pid_is_alive(pid)
}

#[cfg(unix)]
fn gateway_pid_terminate(pid: u32) -> std::io::Result<()> {
    let r = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
    if r == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(unix))]
fn gateway_pid_terminate(_pid: u32) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "gateway stop is not supported on this platform",
    ))
}

#[cfg(target_os = "macos")]
fn gateway_launchd_label() -> &'static str {
    "com.reformed_agent.gateway"
}

#[cfg(target_os = "macos")]
fn gateway_launchd_plist_path() -> Option<PathBuf> {
    let home = dirs::home_dir()?;
    Some(
        home.join("Library")
            .join("LaunchAgents")
            .join(format!("{}.plist", gateway_launchd_label())),
    )
}

#[cfg(target_os = "macos")]
fn launchd_target() -> String {
    let uid = unsafe { libc::geteuid() };
    format!("gui/{uid}")
}

#[cfg(target_os = "macos")]
fn launchctl_bootstrap(plist: &Path) -> Result<(), AgentError> {
    let target = launchd_target();
    let _ = std::process::Command::new("launchctl")
        .args(["bootout", &target])
        .arg(plist)
        .status();
    let status = std::process::Command::new("launchctl")
        .args(["bootstrap", &target])
        .arg(plist)
        .status()
        .map_err(|e| AgentError::Io(format!("launchctl bootstrap: {e}")))?;
    if !status.success() {
        return Err(AgentError::Io(format!(
            "launchctl bootstrap failed for {}",
            plist.display()
        )));
    }
    let label = format!("{target}/{}", gateway_launchd_label());
    let _ = std::process::Command::new("launchctl")
        .args(["kickstart", "-k", &label])
        .status();
    Ok(())
}

fn install_gateway_service(force: bool, dry_run: bool) -> Result<(), AgentError> {
    #[cfg(target_os = "macos")]
    {
        let Some(plist_path) = gateway_launchd_plist_path() else {
            return Err(AgentError::Io(
                "unable to resolve launchd plist path".into(),
            ));
        };
        if plist_path.exists() && !force {
            println!(
                "Gateway service already installed at {} (use --force to overwrite).",
                plist_path.display()
            );
            return Ok(());
        }
        let agents_dir = plist_path
            .parent()
            .ok_or_else(|| AgentError::Io("invalid launch agents path".into()))?;
        if dry_run {
            println!(
                "Dry-run: would install gateway service plist at {}",
                plist_path.display()
            );
            return Ok(());
        }
        std::fs::create_dir_all(agents_dir)
            .map_err(|e| AgentError::Io(format!("mkdir {}: {e}", agents_dir.display())))?;
        let exe = std::env::current_exe()
            .map_err(|e| AgentError::Io(format!("current_exe failed: {e}")))?;
        let logs_dir = hermes_home().join("logs");
        std::fs::create_dir_all(&logs_dir)
            .map_err(|e| AgentError::Io(format!("mkdir {}: {e}", logs_dir.display())))?;
        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
  <dict>
    <key>Label</key><string>{label}</string>
    <key>ProgramArguments</key>
    <array>
      <string>{exe}</string>
      <string>gateway</string>
      <string>run</string>
    </array>
    <key>RunAtLoad</key><true/>
    <key>KeepAlive</key><true/>
    <key>StandardOutPath</key><string>{stdout}</string>
    <key>StandardErrorPath</key><string>{stderr}</string>
  </dict>
</plist>
"#,
            label = gateway_launchd_label(),
            exe = exe.display(),
            stdout = logs_dir.join("gateway-service.log").display(),
            stderr = logs_dir.join("gateway-service.err.log").display(),
        );
        std::fs::write(&plist_path, plist)
            .map_err(|e| AgentError::Io(format!("write {}: {e}", plist_path.display())))?;
        launchctl_bootstrap(&plist_path)?;
        println!(
            "Installed gateway launchd service at {}",
            plist_path.display()
        );
        return Ok(());
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (force, dry_run);
        println!("Gateway install is currently implemented for macOS launchd only.");
        Ok(())
    }
}

fn uninstall_gateway_service(dry_run: bool) -> Result<(), AgentError> {
    #[cfg(target_os = "macos")]
    {
        let Some(plist_path) = gateway_launchd_plist_path() else {
            return Err(AgentError::Io(
                "unable to resolve launchd plist path".into(),
            ));
        };
        if dry_run {
            println!(
                "Dry-run: would uninstall gateway service plist {}",
                plist_path.display()
            );
            return Ok(());
        }
        if plist_path.exists() {
            let target = launchd_target();
            let _ = std::process::Command::new("launchctl")
                .args(["bootout", &target])
                .arg(&plist_path)
                .status();
            std::fs::remove_file(&plist_path)
                .map_err(|e| AgentError::Io(format!("remove {}: {e}", plist_path.display())))?;
            println!("Removed gateway launchd service {}", plist_path.display());
        } else {
            println!("Gateway service is not installed.");
        }
        return Ok(());
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = dry_run;
        println!("Gateway uninstall is currently implemented for macOS launchd only.");
        Ok(())
    }
}

fn try_start_gateway_service() -> Result<bool, AgentError> {
    #[cfg(target_os = "macos")]
    {
        let Some(plist_path) = gateway_launchd_plist_path() else {
            return Ok(false);
        };
        if !plist_path.exists() {
            return Ok(false);
        }
        launchctl_bootstrap(&plist_path)?;
        return Ok(true);
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(false)
    }
}

fn try_stop_gateway_service() -> Result<bool, AgentError> {
    #[cfg(target_os = "macos")]
    {
        let Some(plist_path) = gateway_launchd_plist_path() else {
            return Ok(false);
        };
        if !plist_path.exists() {
            return Ok(false);
        }
        let target = launchd_target();
        let status = std::process::Command::new("launchctl")
            .args(["bootout", &target])
            .arg(plist_path)
            .status()
            .map_err(|e| AgentError::Io(format!("launchctl bootout: {e}")))?;
        return Ok(status.success());
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(false)
    }
}

fn try_restart_gateway_service() -> Result<bool, AgentError> {
    #[cfg(target_os = "macos")]
    {
        let Some(plist_path) = gateway_launchd_plist_path() else {
            return Ok(false);
        };
        if !plist_path.exists() {
            return Ok(false);
        }
        launchctl_bootstrap(&plist_path)?;
        return Ok(true);
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(false)
    }
}

fn gateway_service_status() -> Result<Option<String>, AgentError> {
    #[cfg(target_os = "macos")]
    {
        let Some(plist_path) = gateway_launchd_plist_path() else {
            return Ok(None);
        };
        if !plist_path.exists() {
            return Ok(Some("Gateway service: not installed".to_string()));
        }
        let label = format!("{}/{}", launchd_target(), gateway_launchd_label());
        let out = std::process::Command::new("launchctl")
            .args(["print", &label])
            .output()
            .map_err(|e| AgentError::Io(format!("launchctl print: {e}")))?;
        if out.status.success() {
            return Ok(Some(format!(
                "Gateway service: installed (launchd label {}, running)",
                gateway_launchd_label()
            )));
        }
        Ok(Some(format!(
            "Gateway service: installed (launchd label {}, stopped)",
            gateway_launchd_label()
        )))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(None)
    }
}

fn migrate_legacy_gateway_services(dry_run: bool, yes: bool) -> Result<(), AgentError> {
    #[cfg(target_os = "macos")]
    {
        let home = dirs::home_dir().ok_or_else(|| AgentError::Io("home dir not found".into()))?;
        let agents = home.join("Library").join("LaunchAgents");
        if !agents.exists() {
            println!("No LaunchAgents directory found; nothing to migrate.");
            return Ok(());
        }
        let mut legacy_plists: Vec<PathBuf> = Vec::new();
        for entry in std::fs::read_dir(&agents)
            .map_err(|e| AgentError::Io(format!("read {}: {e}", agents.display())))?
        {
            let entry = entry.map_err(|e| AgentError::Io(e.to_string()))?;
            let path = entry.path();
            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            let lower = file_name.to_ascii_lowercase();
            if lower.contains("hermes")
                && lower.contains("gateway")
                && file_name != format!("{}.plist", gateway_launchd_label())
            {
                legacy_plists.push(path);
            }
        }
        if legacy_plists.is_empty() {
            println!("No legacy gateway launchd units detected.");
            return Ok(());
        }
        println!("Legacy gateway units detected:");
        for p in &legacy_plists {
            println!("  - {}", p.display());
        }
        if !yes && !dry_run {
            return Err(AgentError::Config(
                "Refusing to remove legacy units without --yes (or use --dry-run).".into(),
            ));
        }
        if dry_run {
            println!("Dry-run complete; no files removed.");
            return Ok(());
        }
        let target = launchd_target();
        for p in legacy_plists {
            let _ = std::process::Command::new("launchctl")
                .args(["bootout", &target])
                .arg(&p)
                .status();
            let _ = std::fs::remove_file(&p);
            println!("Removed {}", p.display());
        }
        return Ok(());
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (dry_run, yes);
        println!("Legacy gateway migration is currently implemented for macOS launchd only.");
        Ok(())
    }
}
