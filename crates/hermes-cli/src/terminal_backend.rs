// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::sync::Arc;

use hermes_config::GatewayConfig;
use hermes_core::TerminalBackend;
use hermes_environments::BackendManager;

/// Build the runtime terminal backend from gateway config.
pub fn build_terminal_backend(config: &GatewayConfig) -> Arc<dyn TerminalBackend> {
    let manager = BackendManager::new(config.terminal.clone());
    manager.terminal_backend()
}

#[cfg(test)]
mod tests {
    use super::*;

    use hermes_config::TerminalBackendType;
    use serde_json::json;
    use tokio::sync::Mutex;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    static ENV_LOCK: Mutex<()> = Mutex::const_new(());

    struct EnvGuard(Vec<(&'static str, Option<String>)>);

    impl EnvGuard {
        fn set(vars: &[(&'static str, Option<&str>)]) -> Self {
            let mut saved = Vec::with_capacity(vars.len());
            for &(key, val) in vars {
                saved.push((key, std::env::var(key).ok()));
                match val {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
            Self(saved)
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, prev) in self.0.drain(..).rev() {
                match prev {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    #[tokio::test]
    async fn backend_from_default_config_executes_local_command() {
        let cfg = GatewayConfig::default();
        let backend = build_terminal_backend(&cfg);
        let out = backend
            .execute_command("echo backend-ok", Some(20), None, false, false)
            .await
            .expect("backend command should run");
        assert_eq!(out.exit_code, 0);
        assert!(out.stdout.contains("backend-ok"));
    }

    async fn mount_daytona_mocks(server: &MockServer) {
        Mock::given(method("POST"))
            .and(path("/sbx-cli/process/execute"))
            .and(header("authorization", "Bearer fixture-daytona-key"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"exitCode": 0, "result": "daytona-cli-ok\n"})),
            )
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/sbx-cli/files/download"))
            .and(query_param("path", "/workspace/a.txt"))
            .respond_with(ResponseTemplate::new(200).set_body_string("hello-daytona"))
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path("/sbx-cli/files/upload-v2"))
            .and(query_param("path", "/workspace/b.txt"))
            .respond_with(ResponseTemplate::new(200))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/sbx-cli/files/info"))
            .and(query_param("path", "/workspace/b.txt"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"name": "b.txt"})))
            .mount(server)
            .await;
    }

    async fn mount_modal_mocks(server: &MockServer) {
        Mock::given(method("POST"))
            .and(path("/v1/execute"))
            .and(header("authorization", "Bearer fixture-modal-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "exit_code": 0,
                "stdout": "modal-cli-ok\n",
                "stderr": ""
            })))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/file"))
            .and(query_param("app_name", "hermes-cli-fixture"))
            .and(query_param("path", "/app/in.txt"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"content": "hello-modal"})),
            )
            .mount(server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/v1/file"))
            .and(query_param("app_name", "hermes-cli-fixture"))
            .and(query_param("path", "/app/out.txt"))
            .respond_with(ResponseTemplate::new(200))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/file/exists"))
            .and(query_param("app_name", "hermes-cli-fixture"))
            .and(query_param("path", "/app/out.txt"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"exists": true})))
            .mount(server)
            .await;
    }

    /// Recorded-fixture CLI dispatch test for Daytona (not live-tested against Daytona Cloud).
    #[tokio::test]
    async fn recorded_fixture_cli_dispatches_daytona_backend() {
        let _lock = ENV_LOCK.lock().await;
        let server = MockServer::start().await;
        mount_daytona_mocks(&server).await;

        let uri = server.uri();
        let _env = EnvGuard::set(&[
            ("DAYTONA_TOOLBOX_URL", Some(&uri)),
            ("DAYTONA_API_KEY", Some("fixture-daytona-key")),
            ("DAYTONA_SANDBOX_ID", Some("sbx-cli")),
            ("DAYTONA_API_URL", None),
        ]);
        let mut cfg = GatewayConfig::default();
        cfg.terminal.backend = TerminalBackendType::Daytona;
        let backend = build_terminal_backend(&cfg);
        let out = backend
            .execute_command("echo hi", Some(15), Some("/workspace"), false, false)
            .await
            .expect("daytona execute");
        assert_eq!((out.exit_code, out.stdout.trim()), (0, "daytona-cli-ok"));
        assert_eq!(
            backend
                .read_file("/workspace/a.txt", None, None)
                .await
                .expect("read"),
            "hello-daytona"
        );
        backend
            .write_file("/workspace/b.txt", "body")
            .await
            .expect("write");
        assert!(backend
            .file_exists("/workspace/b.txt")
            .await
            .expect("exists"));
    }

    /// Recorded-fixture CLI dispatch test for Modal (not live-tested against Modal Cloud).
    #[tokio::test]
    async fn recorded_fixture_cli_dispatches_modal_backend() {
        let _lock = ENV_LOCK.lock().await;
        let server = MockServer::start().await;
        mount_modal_mocks(&server).await;

        let uri = server.uri();
        let _env = EnvGuard::set(&[
            ("MODAL_API_URL", Some(&uri)),
            ("MODAL_API_TOKEN", Some("fixture-modal-token")),
            ("MODAL_APP_NAME", Some("hermes-cli-fixture")),
        ]);
        let mut cfg = GatewayConfig::default();
        cfg.terminal.backend = TerminalBackendType::Modal;
        let backend = build_terminal_backend(&cfg);
        let out = backend
            .execute_command("echo hi", Some(15), Some("/app"), false, false)
            .await
            .expect("modal execute");
        assert_eq!((out.exit_code, out.stdout.trim()), (0, "modal-cli-ok"));
        assert_eq!(
            backend
                .read_file("/app/in.txt", None, None)
                .await
                .expect("read"),
            "hello-modal"
        );
        backend
            .write_file("/app/out.txt", "body")
            .await
            .expect("write");
        assert!(backend.file_exists("/app/out.txt").await.expect("exists"));
    }

    /// Recorded-fixture fail-closed checks when Modal/Daytona credentials or URLs are unsafe.
    #[tokio::test]
    async fn recorded_fixture_cli_modal_and_daytona_fail_closed_without_host_fallback() {
        let _lock = ENV_LOCK.lock().await;
        let _env = EnvGuard::set(&[
            ("DAYTONA_TOOLBOX_URL", Some("http://127.0.0.1:9")),
            ("DAYTONA_SANDBOX_ID", Some("sbx-cli")),
            ("DAYTONA_API_KEY", None),
            ("MODAL_API_URL", Some("http://untrusted.example.invalid")),
            ("MODAL_API_TOKEN", Some("fixture-modal-token")),
        ]);
        drop(EnvGuard::set(&[("MODAL_API_TOKEN", Some("override"))]));
        assert_eq!(
            std::env::var("MODAL_API_TOKEN").as_deref(),
            Ok("fixture-modal-token")
        );

        let mut daytona_cfg = GatewayConfig::default();
        daytona_cfg.terminal.backend = TerminalBackendType::Daytona;
        let daytona_err = build_terminal_backend(&daytona_cfg)
            .execute_command("echo should-not-run", Some(5), None, false, false)
            .await
            .expect_err("missing Daytona key must fail closed");
        assert!(daytona_err.to_string().contains("DAYTONA_API_KEY"));

        let mut modal_cfg = GatewayConfig::default();
        modal_cfg.terminal.backend = TerminalBackendType::Modal;
        let modal_err = build_terminal_backend(&modal_cfg)
            .execute_command("echo should-not-run", Some(5), None, false, false)
            .await
            .expect_err("non-loopback HTTP Modal URL must fail closed");
        assert!(modal_err.to_string().contains("HTTPS or loopback HTTP"));
    }
}
