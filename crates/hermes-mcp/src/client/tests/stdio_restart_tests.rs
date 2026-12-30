//! A stdio server that exits is started again for the next request.

use super::*;
use std::time::Duration;

/// A legacy server for `sh` that logs `start`, then `call` for each
/// `tools/call`. `mid-call` ends the first process on a call, before its
/// reply, and `after-reply` ends it just after one. While `<log>.down` exists
/// it exits instead of answering.
#[cfg(unix)]
const SERVER: &str = r#"
echo start >> "$1"
while IFS= read -r line; do
    [ -e "$1.down" ] && exit 0
    id=${line#*\"id\":}
    id=${id%%,*}
    call=
    case "$line" in
        *'"initialize"'*) result='{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"fixture"}}' ;;
        *'"tools/list"'*) result='{"tools":[{"name":"echo","inputSchema":{"type":"object"}}]}' ;;
        *'"tools/call"'*)
            echo call >> "$1"
            [ "$(grep -c start "$1")" = 1 ] && call=$2
            [ "$call" = mid-call ] && exit 0
            result='{"content":[{"type":"text","text":"done"}]}'
            ;;
        *) continue ;;
    esac
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
    [ "$call" = after-reply ] && exit 0
done
"#;

/// The same server for `cmd.exe`, avoiding PowerShell startup on Windows.
#[cfg(windows)]
const SERVER: &str = r#"@echo off
setlocal EnableExtensions EnableDelayedExpansion
set "log=%~1"
set "exit_mode=%~2"
>>"%log%" echo start
:loop
set "line="
set /p "line=" || exit /b 0
if exist "%log%.down" exit /b 0
set "clean=!line:"=!"
if "!clean:id:=!"=="!clean!" goto loop
set "after=!clean:*id:=!"
for /f "delims=,}" %%I in ("!after!") do set "id=%%I"
if not "!clean:method:initialize=!"=="!clean!" goto reply_init
if not "!clean:method:tools/list=!"=="!clean!" goto reply_list
if not "!clean:method:tools/call=!"=="!clean!" goto reply_call
goto loop
:reply_init
echo {"jsonrpc":"2.0","id":!id!,"result":{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"fixture"}}}
goto loop
:reply_list
echo {"jsonrpc":"2.0","id":!id!,"result":{"tools":[{"name":"echo","inputSchema":{"type":"object"}}]}}
goto loop
:reply_call
>>"%log%" echo call
set /a starts=0
for /f "usebackq delims=" %%L in ("%log%") do if "%%L"=="start" set /a starts+=1
set "call_mode="
if !starts! equ 1 set "call_mode=!exit_mode!"
if "!call_mode!"=="mid-call" exit /b 0
echo {"jsonrpc":"2.0","id":!id!,"result":{"content":[{"type":"text","text":"done"}]}}
if "!call_mode!"=="after-reply" exit /b 0
goto loop
"#;

struct Fixture {
    dir: TempDir,
    config: McpServerConfig,
}

impl Fixture {
    fn new(exit: &str) -> Self {
        let dir = TempDir::new().unwrap();
        let log = dir.path().join("log").display().to_string();
        #[cfg(unix)]
        let (command, mut args) = (
            "env".to_string(),
            ["sh", "-c", SERVER, "fixture"].map(String::from).to_vec(),
        );
        #[cfg(windows)]
        let (command, mut args) = {
            let launcher = dir.path().join("server.cmd");
            std::fs::write(
                &launcher,
                SERVER.replace("\r\n", "\n").replace('\n', "\r\n"),
            )
            .unwrap();
            (launcher.display().to_string(), Vec::new())
        };
        args.extend([log, exit.to_string()]);
        Self {
            dir,
            config: McpServerConfig::stdio(command, args),
        }
    }

    fn log(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.path().join("log"))
            .unwrap()
            .lines()
            .map(String::from)
            .collect()
    }

    fn set_down(&self, down: bool) {
        let flag = self.dir.path().join("log.down");
        if down {
            std::fs::write(flag, "").unwrap();
        } else {
            std::fs::remove_file(flag).unwrap();
        }
    }
}

/// Runs the registered tool as the model does.
async fn call(registry: &hermes_tools::ToolRegistry) -> String {
    registry.dispatch_async("mcp_fixture_echo", json!({})).await
}

#[tokio::test]
async fn a_call_lost_to_an_exit_is_not_resent_and_the_next_call_restarts_the_server() {
    let fixture = Fixture::new("mid-call");
    let registry = Arc::new(hermes_tools::ToolRegistry::new());
    let mut manager = McpManager::new(Arc::clone(&registry));
    manager
        .connect("fixture", fixture.config.clone())
        .await
        .unwrap();

    let lost = call(&registry).await;
    assert!(lost.contains("Connection closed"), "{lost}");
    assert_eq!(fixture.log(), ["start", "call"]);

    // The new process stays up, so later calls share it.
    for _ in 0..2 {
        let reply = call(&registry).await;
        assert!(reply.contains("done"), "{reply}");
    }
    assert_eq!(fixture.log(), ["start", "call", "start", "call", "call"]);
    assert!(manager.is_connected("fixture"));
    manager.disconnect_all().await.unwrap();
}

#[tokio::test]
async fn a_server_that_exited_while_idle_is_restarted_before_the_call_is_sent() {
    let fixture = Fixture::new("after-reply");
    let mut client = McpClient::new(fixture.config.clone());
    client.connect().await.unwrap();
    assert_eq!(client.call_tool("echo", json!({})).await.unwrap(), "done");

    tokio::time::timeout(Duration::from_secs(20), async {
        while !client.transport.as_mut().unwrap().server_gone() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the server exits after its reply");

    assert_eq!(client.call_tool("echo", json!({})).await.unwrap(), "done");
    assert_eq!(fixture.log(), ["start", "call", "start", "call"]);
    client.disconnect().await.unwrap();
}

#[tokio::test]
async fn a_failed_restart_is_tried_again_until_the_client_disconnects() {
    let fixture = Fixture::new("never");
    let mut client = McpClient::new(fixture.config.clone());
    client.connect().await.unwrap();

    fixture.set_down(true);
    for starts in 1..=3 {
        client.call_tool("echo", json!({})).await.unwrap_err();
        assert_eq!(fixture.log(), vec!["start"; starts]);
    }
    assert!(!client.is_connected());

    fixture.set_down(false);
    assert_eq!(client.call_tool("echo", json!({})).await.unwrap(), "done");
    assert_eq!(fixture.log(), ["start", "start", "start", "start", "call"]);

    fixture.set_down(true);
    for _ in 0..2 {
        client.call_tool("echo", json!({})).await.unwrap_err();
    }
    client.disconnect().await.unwrap();
    fixture.set_down(false);
    let before = fixture.log();
    let err = client.call_tool("echo", json!({})).await.unwrap_err();
    assert!(err.to_string().contains("Not connected"), "{err}");
    assert_eq!(fixture.log(), before);
}
