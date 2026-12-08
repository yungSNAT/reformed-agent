use super::test_lock::{lock, EnvGuard};

#[test]
fn env_guard_clears_a_set_variable_and_restores_it_on_drop() {
    const KEY: &str = "HERMES_W6R4_ENV_GUARD_PROBE";
    {
        let _lock = lock();
        std::env::set_var(KEY, "before");
    }
    {
        let _guard = EnvGuard::new(&[KEY]);
        assert_eq!(std::env::var_os(KEY), None);
        std::env::set_var(KEY, "during");
    }
    let _lock = lock();
    assert_eq!(std::env::var(KEY).as_deref(), Ok("before"));
    std::env::remove_var(KEY);
}
