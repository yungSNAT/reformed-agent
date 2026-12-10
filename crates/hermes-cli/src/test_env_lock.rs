use tokio::sync::{Mutex, MutexGuard};

// A Tokio mutex so async tests can hold the guard across `.await`.
static LOCK: Mutex<()> = Mutex::const_new(());

/// For plain `#[test]` functions. Panics if called inside a Tokio runtime.
pub(crate) fn lock() -> MutexGuard<'static, ()> {
    LOCK.blocking_lock()
}

/// For async tests.
pub(crate) async fn lock_async() -> MutexGuard<'static, ()> {
    LOCK.lock().await
}

/// Restore an environment variable to its captured value, or remove it if unset.
pub(crate) fn restore_var(key: &str, prev: Option<std::ffi::OsString>) {
    match prev {
        Some(val) => std::env::set_var(key, val),
        None => std::env::remove_var(key),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_var_handles_some_and_none() {
        let _guard = lock();
        const KEY: &str = "HERMES_TEST_RESTORE_VAR_HELPER";
        restore_var(KEY, Some("restored".into()));
        assert_eq!(std::env::var(KEY).ok().as_deref(), Some("restored"));
        restore_var(KEY, None);
        assert!(std::env::var_os(KEY).is_none());
    }
}
