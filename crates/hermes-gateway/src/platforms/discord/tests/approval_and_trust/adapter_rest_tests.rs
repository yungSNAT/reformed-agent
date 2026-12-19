use super::*;

#[tokio::test]
async fn split_rest_methods_report_transport_failures_cleanly() {
    let mut cfg = test_config();
    cfg.api_base_url = Some("invalid-base-url".into());
    let adapter = DiscordAdapter::new(cfg).expect("adapter");

    let dir = tempfile::tempdir().expect("tempdir");
    let sample = dir.path().join("sample.txt");
    tokio::fs::write(&sample, "payload")
        .await
        .expect("write sample");

    assert!(adapter
        .send_forum_post("forum", "post body", None)
        .await
        .is_err());
    assert!(adapter.edit_text("ch-1", "m-1", "updated").await.is_err());
    assert!(adapter.send_embed("ch-1", Some("body"), &[]).await.is_err());
    assert!(adapter
        .upload_file("ch-1", sample.to_str().expect("utf8 path"), Some("cap"))
        .await
        .is_err());
    assert!(adapter.add_reaction("ch-1", "m-1", "check").await.is_err());
}
