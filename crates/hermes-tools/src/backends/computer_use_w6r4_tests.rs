use super::*;

#[tokio::test]
async fn silent_driver_times_out_and_is_stopped() {
    let mut backend = CuaDriverBackend::new("sleep", vec!["30".to_string()]);
    backend.timeout = Duration::from_secs(1);

    let error = tokio::time::timeout(
        Duration::from_secs(20),
        backend.call_tool("screenshot", json!({})),
    )
    .await
    .expect("the backend should give up before the outer guard")
    .unwrap_err();

    assert!(matches!(
        error,
        ToolError::Timeout(message)
            if message == "cua-driver MCP call 'screenshot' timed out after 1s"
    ));
}
