// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[cfg(feature = "gateway-telegram")]
#[tokio::test]
async fn telegram_registration_keeps_the_stopped_polling_sidecar_alive_until_cancelled() {
    if !crate::isolated_test_profile::enter(
        "tests::telegram_registration_keeps_the_stopped_polling_sidecar_alive_until_cancelled",
    ) {
        return;
    }
    let mut platform = make_platform(true, Some("telegram-registration-fixture"));
    platform
        .extra
        .insert("polling".into(), serde_json::json!(false));
    platform.extra.insert(
        "webhook_secret".into(),
        serde_json::json!("fixture-webhook-value"),
    );
    let config = hermes_config::GatewayConfig {
        platforms: [("telegram".into(), platform)].into_iter().collect(),
        ..Default::default()
    };
    let gateway = make_gateway();
    let mut sidecars = Vec::new();
    register_gateway_adapters(&config, gateway.clone(), &mut sidecars)
        .await
        .expect("register Telegram");
    assert_eq!(sidecars.len(), 1);
    let mut poller = sidecars.pop().expect("Telegram polling sidecar");
    let adapter = gateway.get_adapter("telegram").await.expect("adapter");
    assert!(!adapter.is_running());
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(25), &mut poller)
            .await
            .is_err(),
        "the sidecar must wait for the adapter to start"
    );
    assert!(!adapter.is_running());
    poller.abort();
    assert!(poller.await.expect_err("cancelled sidecar").is_cancelled());
}

#[cfg(unix)]
#[tokio::test]
async fn gateway_registration_skips_incomplete_configs_and_keeps_configured_adapters() {
    if !crate::isolated_test_profile::enter(
        "tests::gateway_registration_skips_incomplete_configs_and_keeps_configured_adapters",
    ) {
        return;
    }
    let gateway = make_gateway();
    let mut sidecars = Vec::new();
    let mut config = hermes_config::GatewayConfig {
        platforms: [
            "telegram",
            "weixin",
            "discord",
            "slack",
            "matrix",
            "irc",
            "mattermost",
            "signal",
            "whatsapp",
            "whatsapp_cloud",
            "dingtalk",
            "feishu",
            "wecom",
            "wecom_callback",
            "qq",
            "bluebubbles",
            "email",
            "sms",
            "homeassistant",
            "line",
            "ntfy",
            "google_chat",
            "webhook",
        ]
        .into_iter()
        .map(|name| (name.into(), make_platform(true, None)))
        .collect(),
        ..Default::default()
    };
    register_gateway_adapters(&config, gateway.clone(), &mut sidecars)
        .await
        .expect("skip incomplete adapters");
    assert!(gateway.adapter_names().await.is_empty());
    assert!(sidecars.is_empty());
    register_gateway_adapters(
        &hermes_config::GatewayConfig::default(),
        gateway.clone(),
        &mut sidecars,
    )
    .await
    .expect("skip empty config");
    assert!(gateway.adapter_names().await.is_empty());

    let value = "plain-local-fixture";
    let loopback = "http://127.0.0.1:1";
    let configured = [
        (
            "telegram",
            "telegram",
            cfg!(feature = "gateway-telegram"),
            serde_json::json!({
                "token": value,
                "extra": {
                    "polling": false,
                    "webhook_secret": "fixture-webhook-value",
                    "command_menu": {"enabled": false},
                },
            }),
        ),
        (
            "weixin",
            "weixin",
            cfg!(feature = "gateway-weixin"),
            serde_json::json!({
                "token": value,
                "extra": {"account_id": "fixture-account", "base_url": loopback},
            }),
        ),
        (
            "discord",
            "discord",
            cfg!(feature = "gateway-discord"),
            serde_json::json!({
                "token": value,
                "extra": {
                    "api_base_url": loopback,
                },
            }),
        ),
        (
            "slack",
            "slack",
            cfg!(feature = "gateway-slack"),
            serde_json::json!({
                "token": value,
            }),
        ),
        (
            "matrix",
            "matrix",
            cfg!(feature = "gateway-matrix"),
            serde_json::json!({
                "token": value,
                "extra": {
                    "homeserver_url": loopback,
                    "user_id": "@fixture:localhost",
                },
            }),
        ),
        (
            "irc",
            "irc",
            cfg!(feature = "gateway-irc"),
            serde_json::json!({
                "extra": {
                    "server": "127.0.0.1",
                    "port": 6667,
                    "nickname": "hermes-fixture",
                    "channel": "#fixture",
                    "use_tls": false,
                },
            }),
        ),
        (
            "mattermost",
            "mattermost",
            cfg!(feature = "gateway-mattermost"),
            serde_json::json!({
                "token": value,
                "extra": {
                    "server_url": loopback,
                },
            }),
        ),
        (
            "signal",
            "signal",
            cfg!(feature = "gateway-signal"),
            serde_json::json!({
                "extra": {
                    "phone_number": "+15550100100",
                    "api_url": loopback,
                },
            }),
        ),
        (
            "whatsapp",
            "whatsapp",
            cfg!(feature = "gateway-whatsapp"),
            serde_json::json!({
                "token": value,
                "extra": {
                    "phone_number_id": "12345",
                    "api_base_url": loopback,
                },
            }),
        ),
        (
            "whatsapp_cloud",
            "whatsapp_cloud",
            cfg!(feature = "gateway-whatsapp-cloud"),
            serde_json::json!({
                "token": value,
                "extra": {
                    "phone_number_id": "12345",
                    "api_base_url": loopback,
                },
            }),
        ),
        (
            "dingtalk",
            "dingtalk",
            cfg!(feature = "gateway-dingtalk"),
            serde_json::json!({
                "extra": {
                    "client_id": "fixture-app",
                    "client_secret": value,
                    "openapi_endpoint": loopback,
                },
            }),
        ),
        (
            "sms",
            "sms",
            cfg!(feature = "gateway-sms"),
            serde_json::json!({
                "extra": {
                    "account_sid": "fixture-account",
                    "auth_token": value,
                    "from_number": "+15550100100",
                },
            }),
        ),
        (
            "homeassistant",
            "homeassistant",
            cfg!(feature = "gateway-homeassistant"),
            serde_json::json!({
                "token": value,
                "extra": {"base_url": loopback},
            }),
        ),
        (
            "line",
            "line",
            cfg!(feature = "gateway-line"),
            serde_json::json!({
                "token": value,
                "extra": {
                    "channel_secret": "fixture-line-secret",
                    "api_base_url": loopback,
                },
            }),
        ),
        (
            "ntfy",
            "ntfy",
            cfg!(feature = "gateway-ntfy"),
            serde_json::json!({
                "token": value,
                "extra": {"server": loopback, "topic": "fixture-topic"},
            }),
        ),
        (
            "google_chat",
            "google_chat",
            cfg!(feature = "gateway-google-chat"),
            serde_json::json!({
                "token": value,
                "extra": {"api_base_url": loopback},
            }),
        ),
        (
            "email",
            "email",
            cfg!(feature = "gateway-email"),
            serde_json::json!({
                "allowed_users": ["sender@example.invalid"],
                "extra": {
                    "imap_host": "localhost",
                    "smtp_host": "localhost",
                    "username": "fixture@example.invalid",
                    "password": value,
                },
            }),
        ),
        (
            "qq",
            "qqbot",
            cfg!(feature = "gateway-qqbot"),
            serde_json::json!({
                "extra": {
                    "app_id": "fixture-app",
                    "client_secret": value,
                },
            }),
        ),
        (
            "feishu",
            "feishu",
            cfg!(feature = "gateway-feishu"),
            serde_json::json!({
                "extra": {
                    "app_id": "fixture-app",
                    "app_secret": value,
                },
            }),
        ),
        (
            "wecom",
            "wecom",
            cfg!(feature = "gateway-wecom"),
            serde_json::json!({
                "extra": {
                    "corp_id": "fixture-company",
                    "agent_id": "1",
                    "secret": value,
                },
            }),
        ),
        (
            "wecom_callback",
            "wecom_callback",
            cfg!(feature = "gateway-wecom-callback"),
            serde_json::json!({
                "token": value,
                "extra": {
                    "corp_id": "fixture-company",
                    "corp_secret": value,
                    "agent_id": "1",
                    "encoding_aes_key": "a".repeat(43),
                    "host": "127.0.0.1",
                    "port": 0,
                },
            }),
        ),
        (
            "bluebubbles",
            "bluebubbles",
            cfg!(feature = "gateway-bluebubbles"),
            serde_json::json!({
                "extra": {"server_url": loopback, "password": value},
            }),
        ),
        (
            "webhook",
            "webhook",
            cfg!(feature = "gateway-webhook"),
            serde_json::json!({
                "token": value,
                "extra": {
                    "host": "127.0.0.1",
                    "port": 0,
                    "path": "/fixture",
                },
            }),
        ),
        (
            "api-server",
            "api_server",
            cfg!(feature = "gateway-api-server"),
            serde_json::json!({
                "extra": {
                    "host": "127.0.0.1",
                    "port": 0,
                },
            }),
        ),
    ];
    let mut expected = Vec::new();
    for (key, registered_name, compiled, extra) in configured {
        let row = config
            .platforms
            .entry(key.into())
            .or_insert_with(|| make_platform(true, None));
        row.merge_with_json(&extra);
        if compiled {
            expected.push(registered_name.to_string());
        }
    }
    let mut disabled = config.clone();
    for platform in disabled.platforms.values_mut() {
        platform.enabled = false;
    }
    register_gateway_adapters(&disabled, gateway.clone(), &mut sidecars)
        .await
        .expect("skip explicitly disabled adapters");
    assert!(
        gateway.adapter_names().await.is_empty(),
        "registered a disabled adapter"
    );
    assert!(
        sidecars.is_empty(),
        "spawned a sidecar for a disabled adapter"
    );

    // Registration must leave every adapter unstarted.
    register_gateway_adapters(&config, gateway.clone(), &mut sidecars)
        .await
        .expect("register fixture adapters");
    let mut registered = gateway.adapter_names().await;
    registered.sort();
    expected.sort();
    assert_eq!(registered, expected);

    for name in &registered {
        let adapter = gateway.get_adapter(name).await.expect("registered adapter");
        assert!(!adapter.is_running(), "{name} started during registration");
    }
    assert_eq!(
        sidecars.len(),
        usize::from(cfg!(feature = "gateway-webhook"))
            + usize::from(cfg!(feature = "gateway-api-server"))
            + usize::from(cfg!(feature = "gateway-dingtalk"))
            + usize::from(cfg!(feature = "gateway-homeassistant"))
            + usize::from(cfg!(feature = "gateway-irc"))
            + usize::from(cfg!(feature = "gateway-ntfy"))
            + usize::from(cfg!(feature = "gateway-telegram"))
            + usize::from(cfg!(feature = "gateway-weixin"))
            + usize::from(cfg!(feature = "gateway-wecom-callback"))
    );
    // Only a receiving adapter has an inbound task, so the send-only list must
    // name every other one.
    let receiving = registered
        .iter()
        .filter(|name| !hermes_gateway::platforms::is_send_only(name))
        .count();
    assert_eq!(receiving, sidecars.len());
    for sidecar in sidecars {
        sidecar.abort();
        assert!(sidecar.await.unwrap_err().is_cancelled());
    }
}
