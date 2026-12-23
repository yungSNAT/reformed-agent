/// Saves `state` for `provider` unless its entry has changed since `expected` was read. Returns
/// whether it saved.
pub fn replace_provider_auth_state(
    provider: &str,
    expected: &Value,
    state: Value,
) -> Result<bool, AgentError> {
    update_auth_store(&auth_json_path(), |store| {
        // With no entry here, `expected` came from another store that reads fall back to.
        if store
            .providers
            .get(provider)
            .is_some_and(|entry| entry != expected)
        {
            return false;
        }
        store.providers.insert(provider.to_string(), state);
        store.active_provider = Some(provider.to_string());
        true
    })
}
