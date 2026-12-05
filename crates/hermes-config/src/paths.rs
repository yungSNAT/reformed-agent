//! Path management for the hermes home directory and its files.

use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// hermes_home
// ---------------------------------------------------------------------------

const DEFAULT_HOME_DIR: &str = ".reformed-agent";
/// Upstream Hermes Agent's home. Never chosen implicitly: its config, sessions
/// and keys belong to upstream, and `uninstall` removes whatever home is in use.
const UPSTREAM_HOME_DIR: &str = ".hermes";

/// Protect the canonical profile even when a different one is active, plus earlier installations.
pub fn protected_agent_homes(user_home: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut homes = vec![user_home.join(DEFAULT_HOME_DIR)];
    let mut budget = crate::file_safety::ReadChainBudget::default();
    let entries = match std::fs::read_dir(budget.local_profile_path(user_home)?) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(homes),
        entries => entries?,
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if !name.starts_with(".hermes-") && !name.starts_with(".reformed-agent-") {
            continue;
        }
        // Charged only for candidates, so a crowded home folder is still listed.
        budget.visit_profile_entry()?;
        let path = entry.path();
        if crate::file_safety::contains_profile_data(&path, &mut budget)? {
            homes.push(user_home.join(entry.file_name()));
        }
    }
    Ok(homes)
}

/// Return the hermes home directory.
///
/// - If `HERMES_HOME` is set, use that.
/// - Else `REFORMED_AGENT_HOME`, else the earlier `HERMES_AGENT_ULTRA_HOME`.
/// - Otherwise `~/.reformed-agent`, even when upstream's `~/.hermes`
///   exists; set `HERMES_HOME` to use that one. [`select_home_at_start`]
///   puts an adopted earlier home in `HERMES_HOME` first.
pub fn hermes_home() -> PathBuf {
    explicit_home().unwrap_or_else(|| user_home_dir().join(DEFAULT_HOME_DIR))
}

/// First explicitly selected profile, using the same expansion as the main CLI.
pub fn explicit_home() -> Option<PathBuf> {
    HOME_VARS.into_iter().find_map(env_var_path)
}

/// The variables that select a home, in precedence order. The last one named
/// this fork's home before the rename and is still honoured.
const HOME_VARS: [&str; 3] = [
    "HERMES_HOME",
    "REFORMED_AGENT_HOME",
    "HERMES_AGENT_ULTRA_HOME",
];

/// What a binary prints when [`needs_profile_choice`] stops it; it names the
/// earlier home when that folder exists.
pub fn profile_choice_message() -> String {
    format!(
        "Choose a profile before starting Reformed Agent. Set HERMES_HOME to your existing profile directory or run reformed setup to create the default profile.{}",
        earlier_home_hint()
    )
}

/// An unselected, unconfigured home needs a choice before opening a session or starting a service.
pub fn needs_profile_choice() -> bool {
    if explicit_home().is_some() {
        return false;
    }
    let home = user_home_dir().join(DEFAULT_HOME_DIR);
    ![
        "config.yaml",
        "cli-config.yaml",
        "gateway.json",
        "state.db",
        "auth.json",
    ]
    .iter()
    .any(|file| home.join(file).is_file())
}

/// A one-line notice for stderr when this fork's own home does not exist yet
/// and upstream Hermes's `~/.hermes` does: it names the home in use and how to
/// point at the old one. `None` otherwise.
fn upstream_home_notice(own: &Path) -> Option<String> {
    let upstream = user_home_dir().join(UPSTREAM_HOME_DIR);
    (!own.exists() && upstream.is_dir()).then(|| {
        format!(
            "Using {} as this agent's home and leaving Hermes's {} untouched; set HERMES_HOME={} to use that one instead.",
            own.display(),
            upstream.display(),
            upstream.display()
        )
    })
}

/// This fork's default home before it was renamed, read only to keep an
/// existing install on its data.
const EARLIER_HOME_DIR: &str = ".hermes-agent-ultra";

/// What makes a home hold a user's data: configuration, credentials, the state
/// database or profiles. A folder that only a lock file or one launch created
/// holds none of these.
const HOME_DATA_MARKERS: [&str; 7] = [
    "config.yaml",
    "cli-config.yaml",
    "gateway.json",
    "state.db",
    "auth.json",
    ".env",
    "profiles",
];

fn holds_data(home: &Path) -> bool {
    HOME_DATA_MARKERS
        .iter()
        .any(|marker| home.join(marker).exists())
}

/// ` Your earlier home ...` when `~/.hermes-agent-ultra` exists, else empty.
fn earlier_home_hint() -> String {
    let earlier = user_home_dir().join(EARLIER_HOME_DIR);
    if earlier.is_dir() {
        format!(
            " Your earlier home {} is still there; set HERMES_HOME={} to keep using it.",
            earlier.display(),
            earlier.display()
        )
    } else {
        String::new()
    }
}

/// Selects this process's home. Every binary calls it once at start, before
/// anything reads or creates the default home (the CLI before `--profile`,
/// which names a folder under it; `--config-dir` skips it).
///
/// An explicit `HERMES_HOME`, `REFORMED_AGENT_HOME` or `HERMES_AGENT_ULTRA_HOME`
/// wins. Else `~/.reformed-agent` when it holds data; else the earlier
/// `~/.hermes-agent-ultra` when it exists (adopted); else `~/.reformed-agent`.
/// A home chosen any way but `HERMES_HOME` or `REFORMED_AGENT_HOME` is put in
/// `HERMES_HOME` for this process and its children, which read that variable.
/// Nothing is moved, copied or deleted.
///
/// Returns a one-line notice for stderr, or a refusal when the implicit home
/// resolves into upstream Hermes's `~/.hermes`: every default writer would then
/// write upstream's files.
///
/// shortcut: [`hermes_home`] has no error path and 211 call sites, so library
/// callers that bypass the binaries' entry points are not covered.
pub fn select_home_at_start() -> Result<Option<String>, String> {
    normalize_hermes_home_env();
    if let Some(home) = explicit_home() {
        if HOME_VARS[..2].iter().all(|var| env_var_path(var).is_none()) {
            std::env::set_var("HERMES_HOME", home);
        }
        return Ok(None);
    }
    let home_dir = user_home_dir();
    let own = home_dir.join(DEFAULT_HOME_DIR);
    let earlier = home_dir.join(EARLIER_HOME_DIR);
    if holds_data(&own) || !earlier.is_dir() {
        refuse_upstream_link(&own, &earlier_home_hint())?;
        return Ok(upstream_home_notice(&own));
    }
    refuse_upstream_link(&earlier, "")?;
    std::env::set_var("HERMES_HOME", &earlier);
    Ok(Some(format!(
        "Using your existing home {} because {} holds no profile. To move it, stop Reformed Agent and rename the folder to {} (see 'Upgrading an existing install' in the README first if your keys are in Keychain or Credential Manager), or set HERMES_HOME to keep this one.",
        earlier.display(),
        own.display(),
        own.display()
    )))
}

/// Refuses `home` when it resolves to, or inside, upstream Hermes's `~/.hermes`.
fn refuse_upstream_link(home: &Path, hint: &str) -> Result<(), String> {
    // The same resolution as `uninstall`'s refusals.
    let resolve = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let upstream = user_home_dir().join(UPSTREAM_HOME_DIR);
    if !resolve(home).starts_with(resolve(&upstream)) {
        return Ok(());
    }
    Err(format!(
        "Refusing to start: {} resolves into upstream Hermes's home {}, so this agent would \
         write upstream's files. Remove the link, or set HERMES_HOME={} to share that home on purpose.{hint}",
        home.display(),
        upstream.display(),
        upstream.display()
    ))
}

fn env_var_path(var: &str) -> Option<PathBuf> {
    std::env::var(var)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(|s| expand_home_spelling(&s))
        .filter(|path| !path.as_os_str().is_empty())
}

/// Expand `$VAR`, `${VAR}` and a leading `~` in a home path taken from the
/// environment.
///
/// fish does not expand `~` in `VAR=~/...`, and every shell passes a quoted
/// value through as written, so the literal spelling can reach the process and
/// would name a directory under the working directory. Unset variables and
/// `~user` are left as written.
fn expand_home_spelling(raw: &str) -> PathBuf {
    let expanded = expand_env_vars(raw);
    match expanded.strip_prefix('~') {
        Some("") => user_home_dir(),
        Some(rest) if rest.starts_with(std::path::is_separator) => {
            user_home_dir().join(rest.trim_start_matches(std::path::is_separator))
        }
        _ => PathBuf::from(expanded),
    }
}

fn expand_env_vars(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(dollar) = rest.find('$') {
        output.push_str(&rest[..dollar]);
        let after = &rest[dollar + 1..];
        // `reference` is the text after `$` that names the variable.
        let (name, reference) = match after.strip_prefix('{') {
            Some(braced) => match braced.find('}') {
                Some(end) => (&braced[..end], &after[..end + 2]),
                None => ("", ""),
            },
            None => {
                let end = after
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .unwrap_or(after.len());
                (&after[..end], &after[..end])
            }
        };
        match (!name.is_empty())
            .then(|| std::env::var(name).ok())
            .flatten()
        {
            Some(value) => output.push_str(&value),
            None => {
                output.push('$');
                output.push_str(reference);
            }
        }
        rest = &after[reference.len()..];
    }
    output.push_str(rest);
    output
}

/// Rewrite `HERMES_HOME`, `REFORMED_AGENT_HOME` and `HERMES_AGENT_ULTRA_HOME` with `~` and `$VAR`
/// expanded. Call once at process entry.
///
/// Many callers read these variables directly; without this each would resolve
/// a literal `~` against the working directory whilst [`hermes_home`] expands it.
pub fn normalize_hermes_home_env() {
    for var in HOME_VARS {
        let Ok(raw) = std::env::var(var) else {
            continue;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let expanded = expand_home_spelling(trimmed);
        if expanded.as_os_str() != raw.as_str() {
            std::env::set_var(var, expanded);
        }
    }
}

/// The user's home directory: `HOME`, else `USERPROFILE`, ignoring empty
/// values; `.` when neither is set.
pub fn user_home_dir() -> PathBuf {
    ["HOME", "USERPROFILE"]
        .into_iter()
        .filter_map(std::env::var_os)
        .find(|home| !home.is_empty())
        .map_or_else(|| PathBuf::from("."), PathBuf::from)
}

/// Hermes state root directory (same rule as CLI `--config-dir` / gateway data).
///
/// If `config_dir_override` is set, that path is used; otherwise [`hermes_home`].
/// Use this for `cron/`, `webhooks.json`, and other machine-local state so CLI
/// and gateway stay aligned.
pub fn state_dir(config_dir_override: Option<&Path>) -> PathBuf {
    config_dir_override
        .map(|p| p.to_path_buf())
        .unwrap_or_else(hermes_home)
}

// ---------------------------------------------------------------------------
// Derived paths
// ---------------------------------------------------------------------------

/// `$hermes_home/config.yaml`
pub fn config_path() -> PathBuf {
    hermes_home().join("config.yaml")
}

/// `$hermes_home/cli-config.yaml`
pub fn cli_config_path() -> PathBuf {
    hermes_home().join("cli-config.yaml")
}

/// `$hermes_home/gateway.json`
pub fn gateway_json_path() -> PathBuf {
    hermes_home().join("gateway.json")
}

/// PID file written by `hermes gateway start` (same directory as `config.yaml`).
pub fn gateway_pid_path() -> PathBuf {
    hermes_home().join("gateway.pid")
}

/// Gateway PID file under an explicit Hermes home directory (e.g. `HERMES_HOME` or `-C`).
pub fn gateway_pid_path_in(home: impl AsRef<std::path::Path>) -> PathBuf {
    home.as_ref().join("gateway.pid")
}

/// `$hermes_home/MEMORY.md`
pub fn memory_path() -> PathBuf {
    hermes_home().join("MEMORY.md")
}

/// `$hermes_home/USER.md`
pub fn user_path() -> PathBuf {
    hermes_home().join("USER.md")
}

/// `$hermes_home/skills/`
pub fn skills_dir() -> PathBuf {
    hermes_home().join("skills")
}

/// `$hermes_home/sessions/`
pub fn sessions_dir() -> PathBuf {
    hermes_home().join("sessions")
}

/// `$hermes_home/cron/`
pub fn cron_dir() -> PathBuf {
    hermes_home().join("cron")
}

/// `$hermes_home/.env`
pub fn env_path() -> PathBuf {
    hermes_home().join(".env")
}

/// `$hermes_home/auth.json` — credential store written by `hermes auth login`.
///
/// Mirrors Python's `tools.managed_tool_gateway.auth_json_path()`. Used by
/// the managed-tool-gateway resolver to read provider OAuth tokens.
pub fn auth_json_path() -> PathBuf {
    hermes_home().join("auth.json")
}

/// Override for the CLI's OAuth credential store, relative to the process
/// directory when the configured path is relative.
pub fn auth_json_override() -> Option<PathBuf> {
    let configured = std::env::var("HERMES_AUTH_FILE").ok()?;
    let path = configured.trim();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hermes_home_respects_env() {
        // Ensure helper always yields a concrete path.
        let home = hermes_home();
        assert!(!home.as_os_str().is_empty());
    }

    /// Combined test for all path helpers.
    ///
    /// Environment-variable mutations are not thread-safe, so we test
    /// both "derived paths" and "explicit home" in a single test to
    /// avoid races with parallel test threads.
    #[test]
    fn derived_paths_and_explicit_home() {
        let _guard = crate::managed_gateway::test_lock::lock();
        let original = std::env::var_os("HERMES_HOME");
        let original_ultra = std::env::var_os("REFORMED_AGENT_HOME");

        // -- Part 1: derived paths are consistent --
        std::env::set_var("HERMES_HOME", "/tmp/hermes-path-test");
        let home = hermes_home();
        assert_eq!(home, PathBuf::from("/tmp/hermes-path-test"));
        assert_eq!(state_dir(None), home);
        assert_eq!(config_path(), home.join("config.yaml"));
        assert_eq!(cli_config_path(), home.join("cli-config.yaml"));
        assert_eq!(gateway_json_path(), home.join("gateway.json"));
        assert_eq!(gateway_pid_path(), home.join("gateway.pid"));
        assert_eq!(memory_path(), home.join("MEMORY.md"));
        assert_eq!(user_path(), home.join("USER.md"));
        assert_eq!(skills_dir(), home.join("skills"));
        assert_eq!(sessions_dir(), home.join("sessions"));
        assert_eq!(cron_dir(), home.join("cron"));
        assert_eq!(env_path(), home.join(".env"));

        // -- Part 2: explicit home override --
        std::env::set_var("HERMES_HOME", "/tmp/test-hermes");
        assert_eq!(hermes_home(), PathBuf::from("/tmp/test-hermes"));
        assert_eq!(config_path(), PathBuf::from("/tmp/test-hermes/config.yaml"));

        // -- Part 3: ultra env alias works when HERMES_HOME is absent --
        std::env::remove_var("HERMES_HOME");
        std::env::set_var("REFORMED_AGENT_HOME", "/tmp/test-reformed-agent");
        assert_eq!(hermes_home(), PathBuf::from("/tmp/test-reformed-agent"));
        assert_eq!(
            config_path(),
            PathBuf::from("/tmp/test-reformed-agent/config.yaml")
        );
        std::env::remove_var("REFORMED_AGENT_HOME");

        restore_var("HERMES_HOME", original);
        restore_var("REFORMED_AGENT_HOME", original_ultra);
    }

    fn restore_var(key: &str, value: Option<std::ffi::OsString>) {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }

    /// Runs `body` with `HOME` set to a fresh folder and neither home variable set.
    fn with_clean_home(body: impl FnOnce(&Path)) {
        let _guard = crate::managed_gateway::test_lock::lock();
        let saved: Vec<(&str, Option<std::ffi::OsString>)> = [
            "HOME",
            "USERPROFILE",
            "HERMES_HOME",
            "REFORMED_AGENT_HOME",
            "HERMES_AGENT_ULTRA_HOME",
        ]
        .into_iter()
        .map(|key| (key, std::env::var_os(key)))
        .collect();
        let tmp = tempfile::tempdir().expect("tempdir");
        std::env::set_var("HOME", tmp.path());
        std::env::remove_var("HERMES_HOME");
        std::env::remove_var("REFORMED_AGENT_HOME");
        std::env::remove_var("HERMES_AGENT_ULTRA_HOME");
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(tmp.path())));
        for (key, value) in saved {
            restore_var(key, value);
        }
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
    }

    #[test]
    fn the_profile_uses_userprofile_when_home_is_absent() {
        with_clean_home(|user_home| {
            std::env::remove_var("HOME");
            std::env::set_var("USERPROFILE", user_home);
            assert_eq!(hermes_home(), user_home.join(".reformed-agent"));
        });
    }

    #[test]
    fn an_unconfigured_default_needs_a_choice_until_a_profile_is_selected() {
        with_clean_home(|user_home| {
            assert!(needs_profile_choice());
            let own = user_home.join(".reformed-agent");
            std::fs::create_dir(&own).unwrap();
            std::fs::write(own.join("SOUL.md"), "starter").unwrap();
            assert!(needs_profile_choice());
            std::fs::write(own.join("state.db"), []).unwrap();
            assert!(!needs_profile_choice());
            std::fs::remove_file(own.join("state.db")).unwrap();
            std::env::set_var("REFORMED_AGENT_HOME", user_home.join("selected"));
            assert!(!needs_profile_choice());
        });
    }

    /// Every path under `root`, without following links.
    fn tree(root: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_dir() {
                    pending.push(entry.path());
                }
                found.push(entry.path());
            }
        }
        found.sort();
        found
    }

    fn with_data(home: &Path) {
        std::fs::create_dir_all(home).unwrap();
        std::fs::write(home.join("config.yaml"), "kept").unwrap();
    }

    /// The home each starting state selects. Selecting never creates, moves or
    /// deletes anything, and an empty new home (as a lock file or one launch
    /// leaves) does not end the earlier home's adoption.
    #[test]
    fn the_home_is_selected_once_at_start_for_every_state() {
        type Row = (&'static str, fn(&Path), &'static str);
        let rows: [Row; 9] = [
            (
                "only the earlier home",
                |h| with_data(&h.join(EARLIER_HOME_DIR)),
                ".hermes-agent-ultra (HERMES_HOME set) with notice",
            ),
            (
                "earlier home and an empty new one",
                |h| {
                    with_data(&h.join(EARLIER_HOME_DIR));
                    std::fs::create_dir(h.join(DEFAULT_HOME_DIR)).unwrap();
                    std::fs::write(h.join(DEFAULT_HOME_DIR).join("desktop.lock"), "").unwrap();
                    std::fs::create_dir(h.join(DEFAULT_HOME_DIR).join("logs")).unwrap();
                },
                ".hermes-agent-ultra (HERMES_HOME set) with notice",
            ),
            (
                "earlier home and a new one with data",
                |h| {
                    with_data(&h.join(EARLIER_HOME_DIR));
                    with_data(&h.join(DEFAULT_HOME_DIR));
                },
                ".reformed-agent",
            ),
            (
                "earlier home and a new one with profiles only",
                |h| {
                    with_data(&h.join(EARLIER_HOME_DIR));
                    std::fs::create_dir_all(h.join(DEFAULT_HOME_DIR).join("profiles/work"))
                        .unwrap();
                },
                ".reformed-agent",
            ),
            (
                "only the new home",
                |h| with_data(&h.join(DEFAULT_HOME_DIR)),
                ".reformed-agent",
            ),
            ("neither", |_| {}, ".reformed-agent"),
            (
                "the earlier name as a file",
                |h| std::fs::write(h.join(EARLIER_HOME_DIR), "").unwrap(),
                ".reformed-agent",
            ),
            (
                "the earlier variable set",
                |h| {
                    with_data(&h.join(EARLIER_HOME_DIR));
                    std::env::set_var("HERMES_AGENT_ULTRA_HOME", h.join("chosen"));
                },
                "chosen (HERMES_HOME set)",
            ),
            (
                "the earlier variable under the new one",
                |h| {
                    std::env::set_var("REFORMED_AGENT_HOME", h.join("chosen"));
                    std::env::set_var("HERMES_AGENT_ULTRA_HOME", h.join("other"));
                },
                "chosen",
            ),
        ];
        #[cfg(unix)]
        let linked: [Row; 2] = [
            (
                "the earlier home linked into upstream's",
                |h| {
                    with_data(&h.join(".hermes"));
                    std::os::unix::fs::symlink(h.join(".hermes"), h.join(EARLIER_HOME_DIR))
                        .unwrap();
                },
                "refused naming the earlier home",
            ),
            (
                "the new home linked into upstream's beside the earlier one",
                |h| {
                    with_data(&h.join(".hermes"));
                    std::os::unix::fs::symlink(h.join(".hermes"), h.join(DEFAULT_HOME_DIR))
                        .unwrap();
                    with_data(&h.join(EARLIER_HOME_DIR));
                },
                "refused naming the earlier home",
            ),
        ];
        #[cfg(not(unix))]
        let linked: [Row; 0] = [];
        let mut wrong = Vec::new();
        for (state, setup, want) in rows.into_iter().chain(linked) {
            with_clean_home(|h| {
                setup(h);
                let before = tree(h);
                let earlier = h.join(EARLIER_HOME_DIR).display().to_string();
                let got = match select_home_at_start() {
                    Ok(notice) => format!(
                        "{}{}{}",
                        hermes_home().strip_prefix(h).unwrap().display(),
                        if std::env::var_os("HERMES_HOME").is_some() {
                            " (HERMES_HOME set)"
                        } else {
                            ""
                        },
                        if notice.is_some_and(|n| n.contains(&earlier) && !n.contains('\n')) {
                            " with notice"
                        } else {
                            ""
                        },
                    ),
                    Err(refusal) if refusal.contains(&earlier) => {
                        "refused naming the earlier home".into()
                    }
                    Err(refusal) => format!("refused: {refusal}"),
                };
                if got != want {
                    wrong.push(format!("{state}: got '{got}', want '{want}'"));
                }
                if tree(h) != before {
                    wrong.push(format!("{state}: the user's home changed"));
                }
            });
        }
        assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    }

    #[test]
    fn a_profile_choice_names_the_earlier_home_when_it_exists() {
        with_clean_home(|h| {
            assert!(!profile_choice_message().contains(EARLIER_HOME_DIR));
            // Keys but no configuration: the new home is in use and unconfigured.
            std::fs::create_dir(h.join(DEFAULT_HOME_DIR)).unwrap();
            std::fs::write(h.join(DEFAULT_HOME_DIR).join(".env"), "KEY=1").unwrap();
            with_data(&h.join(EARLIER_HOME_DIR));
            assert_eq!(select_home_at_start(), Ok(None));
            assert!(needs_profile_choice());
            let message = profile_choice_message();
            assert!(
                message.contains(&format!(
                    "HERMES_HOME={}",
                    h.join(EARLIER_HOME_DIR).display()
                )),
                "{message}"
            );
        });
    }

    #[test]
    fn an_adopted_earlier_home_is_named_with_how_to_move_it() {
        with_clean_home(|user_home| {
            let own = user_home.join(DEFAULT_HOME_DIR);
            let earlier = user_home.join(EARLIER_HOME_DIR);
            with_data(&earlier);
            let notice = select_home_at_start().unwrap().unwrap();
            assert!(notice.contains(&own.display().to_string()), "{notice}");
            assert_eq!(hermes_home(), earlier);
            assert!(!needs_profile_choice());
            assert_eq!(
                std::fs::read_to_string(earlier.join("config.yaml")).unwrap(),
                "kept"
            );
        });
    }

    #[test]
    fn hermes_home_never_adopts_upstream_hermes_home() {
        with_clean_home(|user_home| {
            std::fs::create_dir_all(user_home.join(".hermes")).unwrap();
            assert!(select_home_at_start().is_ok());
            assert_eq!(hermes_home(), user_home.join(".reformed-agent"));
        });
    }

    #[test]
    fn hermes_home_variable_still_wins_over_both_defaults() {
        with_clean_home(|user_home| {
            std::fs::create_dir_all(user_home.join(".hermes")).unwrap();
            std::fs::create_dir_all(user_home.join(".reformed-agent")).unwrap();
            let chosen = user_home.join("chosen");
            std::env::set_var("HERMES_HOME", &chosen);
            assert_eq!(hermes_home(), chosen);
            std::env::set_var("HERMES_HOME", user_home.join(".hermes"));
            assert_eq!(hermes_home(), user_home.join(".hermes"));
        });
    }

    #[cfg(unix)]
    #[test]
    fn an_own_home_linked_into_upstreams_is_refused() {
        with_clean_home(|user_home| {
            assert!(select_home_at_start().is_ok(), "no homes");
            let upstream = user_home.join(".hermes");
            std::fs::create_dir_all(upstream.join("profiles")).unwrap();
            assert!(select_home_at_start().is_ok(), "upstream only");
            let own = user_home.join(".reformed-agent");
            for target in [upstream.clone(), upstream.join("profiles")] {
                std::os::unix::fs::symlink(&target, &own).unwrap();
                let err = select_home_at_start().expect_err("linked into upstream");
                assert!(err.contains(&own.display().to_string()), "{err}");
                assert!(
                    err.contains(&format!("HERMES_HOME={}", upstream.display())),
                    "{err}"
                );
                std::fs::remove_file(&own).unwrap();
            }
            std::os::unix::fs::symlink(&upstream, &own).unwrap();
            std::env::set_var("HERMES_HOME", &upstream);
            assert_eq!(select_home_at_start(), Ok(None), "explicit HERMES_HOME");
            std::env::remove_var("HERMES_HOME");
        });
    }

    #[test]
    fn upstream_home_notice_only_before_the_own_home_exists() {
        with_clean_home(|user_home| {
            assert_eq!(select_home_at_start(), Ok(None), "no upstream home");

            std::fs::create_dir_all(user_home.join(".hermes")).unwrap();
            let notice = select_home_at_start().unwrap().expect("notice");
            assert!(!notice.contains('\n'));
            assert!(notice.contains(&user_home.join(".reformed-agent").display().to_string()));
            assert!(notice.contains(&format!(
                "HERMES_HOME={}",
                user_home.join(".hermes").display()
            )));

            std::env::set_var("HERMES_HOME", user_home.join("chosen"));
            assert_eq!(select_home_at_start(), Ok(None), "HERMES_HOME set");
            std::env::remove_var("HERMES_HOME");

            std::fs::create_dir_all(user_home.join(".reformed-agent")).unwrap();
            assert_eq!(select_home_at_start(), Ok(None), "own home exists");
        });
    }

    #[test]
    fn hermes_home_expands_tilde_and_variables() {
        const ROOT_VAR: &str = "HERMES_PATHS_TEST_ROOT";
        let _guard = crate::managed_gateway::test_lock::lock();
        let original = std::env::var_os("HERMES_HOME");
        let original_ultra = std::env::var_os("REFORMED_AGENT_HOME");
        std::env::set_var(ROOT_VAR, "/tmp/hermes-paths-root");
        std::env::remove_var("HERMES_PATHS_TEST_UNSET");
        let user_home = user_home_dir();
        let root = PathBuf::from("/tmp/hermes-paths-root");

        let cases = [
            ("~", user_home.clone()),
            ("~/profiles/work", user_home.join("profiles/work")),
            ("$HERMES_PATHS_TEST_ROOT/home", root.join("home")),
            ("${HERMES_PATHS_TEST_ROOT}/home", root.join("home")),
            (" $HERMES_PATHS_TEST_ROOT ", root.clone()),
            // Left as written: unset variables, `~user`, a bare `$` and plain paths.
            (
                "$HERMES_PATHS_TEST_UNSET/home",
                PathBuf::from("$HERMES_PATHS_TEST_UNSET/home"),
            ),
            (
                "${HERMES_PATHS_TEST_UNSET}/home",
                PathBuf::from("${HERMES_PATHS_TEST_UNSET}/home"),
            ),
            ("~other/home", PathBuf::from("~other/home")),
            ("/tmp/cost$/${open", PathBuf::from("/tmp/cost$/${open")),
            ("relative/home", PathBuf::from("relative/home")),
        ];
        for (raw, expected) in &cases {
            std::env::set_var("HERMES_HOME", raw);
            assert_eq!(&hermes_home(), expected, "HERMES_HOME={raw:?}");
        }

        // The entry-point rewrite gives direct readers of either variable the same path.
        std::env::set_var("HERMES_HOME", "~/profiles/work");
        std::env::set_var("REFORMED_AGENT_HOME", "~/profiles/ultra");
        normalize_hermes_home_env();
        assert_eq!(
            std::env::var_os("HERMES_HOME").map(PathBuf::from),
            Some(user_home.join("profiles/work"))
        );
        assert_eq!(
            std::env::var_os("REFORMED_AGENT_HOME").map(PathBuf::from),
            Some(user_home.join("profiles/ultra"))
        );
        std::env::set_var("HERMES_HOME", "relative/home");
        normalize_hermes_home_env();
        assert_eq!(std::env::var("HERMES_HOME").unwrap(), "relative/home");

        std::env::remove_var(ROOT_VAR);
        restore_var("HERMES_HOME", original);
        restore_var("REFORMED_AGENT_HOME", original_ultra);
    }
}
