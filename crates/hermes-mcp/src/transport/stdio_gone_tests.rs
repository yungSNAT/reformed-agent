use super::*;

/// `sort` runs until its input ends, then prints what it read.
async fn started_sort() -> StdioTransport {
    let mut transport =
        StdioTransport::new("sort", &[], &HashMap::new(), false).with_standard_framing();
    transport.start().await.expect("start sort");
    transport
}

fn child(transport: &mut StdioTransport) -> &mut Child {
    transport.child.as_mut().expect("a started child")
}

#[tokio::test]
async fn a_stdio_server_is_gone_once_its_process_exits() {
    let mut transport = started_sort().await;
    assert!(!transport.server_gone());

    drop(child(&mut transport).stdin.take());
    tokio::time::timeout(Duration::from_secs(20), async {
        while !transport.server_gone() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the exit goes unnoticed");
    assert!(!transport.pipe_failed);
    transport.close().await.unwrap();
}

/// A launcher such as `npx` can outlive the server whose pipes it passed on.
#[tokio::test]
async fn a_stdio_server_is_gone_once_a_pipe_fails_even_if_its_process_runs() {
    let mut unreadable = started_sort().await;
    let mut ended = started_sort().await;
    let mut input = child(&mut ended).stdin.take().unwrap();
    input.write_all(b"not json\n").await.unwrap();
    input.flush().await.unwrap();
    drop(input);
    unreadable.stdout = ended.stdout.take();
    // A bad message leaves the pipe open; its end does not.
    assert!(matches!(
        unreadable.receive().await,
        Err(McpError::Protocol { .. })
    ));
    assert!(!unreadable.server_gone());
    assert!(matches!(
        unreadable.receive().await,
        Err(McpError::ConnectionClosed)
    ));

    let mut unwritable = started_sort().await;
    let mut killed = started_sort().await;
    let input = child(&mut killed).stdin.take();
    child(&mut killed).kill().await.unwrap();
    // Kept open, as `unwritable` would end with its input.
    let _input = std::mem::replace(&mut child(&mut unwritable).stdin, input);
    // A message refused for its size never reaches the pipe.
    let oversized = serde_json::json!({ "pad": "x".repeat(max_message_bytes_from_env()) });
    assert!(matches!(
        unwritable.send(oversized).await,
        Err(McpError::Protocol { .. })
    ));
    assert!(!unwritable.server_gone());
    assert!(matches!(
        unwritable.send(serde_json::json!({})).await,
        Err(McpError::ConnectionError(_))
    ));

    for transport in [&mut unreadable, &mut unwritable] {
        assert!(transport.server_gone());
        assert!(matches!(child(transport).try_wait(), Ok(None)));
        transport.close().await.unwrap();
    }
    ended.close().await.unwrap();
    killed.close().await.unwrap();
}

#[tokio::test]
async fn a_stdio_receive_connection_error_marks_the_server_gone() {
    let mut transport = started_sort().await;
    transport.standard_framing = false;
    #[cfg(windows)]
    let mut emitter = {
        let mut cmd = tokio::process::Command::new("cmd");
        cmd.args(["/C", "(echo Content-Length: 50)& echo."]);
        cmd.stdout(std::process::Stdio::piped()).spawn().unwrap()
    };
    #[cfg(not(windows))]
    let mut emitter = {
        let mut cmd = tokio::process::Command::new("sh");
        cmd.args(["-c", "printf 'Content-Length: 50\\r\\n\\r\\n'"]);
        cmd.stdout(std::process::Stdio::piped()).spawn().unwrap()
    };
    transport.stdout = Some(BufReader::new(emitter.stdout.take().unwrap()));

    assert!(matches!(
        transport.receive().await,
        Err(McpError::ConnectionError(_))
    ));
    assert!(transport.server_gone());
    assert!(matches!(child(&mut transport).try_wait(), Ok(None)));
    let _ = emitter.wait().await;
    transport.close().await.unwrap();
}
