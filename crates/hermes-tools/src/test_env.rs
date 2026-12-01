//! Environment helper shared by this crate's tests.

/// Runs `check` with `vars` set (None removes one), under the shared
/// environment lock, then restores them. Terminal selection also needs the
/// terminal test lock, taken after the shared lock as in the browser fixtures.
pub(crate) fn with_env<T>(
    vars: &[(&str, Option<&std::path::Path>)],
    check: impl FnOnce() -> T,
) -> T {
    let _lock = hermes_config::managed_gateway::test_lock::lock();
    let _terminal = vars
        .iter()
        .any(|(key, _)| matches!(*key, "TERMINAL_ENV" | "TERMINAL_BACKEND"))
        .then(|| {
            crate::approval::TEST_ENV_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        });
    let saved: Vec<_> = vars
        .iter()
        .map(|(key, _)| (*key, std::env::var_os(key)))
        .collect();
    for (key, value) in vars {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(check));
    for (key, value) in saved {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }
    result.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}
