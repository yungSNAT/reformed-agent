// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;

#[tokio::test]
async fn pinned_addrs_route_request_unless_custom_dns_override_is_set() {
    let (url, srv) =
        spawn_raw_http_once(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}".to_vec()).await;
    let addr: std::net::SocketAddr = url.strip_prefix("http://").unwrap().parse().unwrap();
    let policy = default_test_policy();
    let deadline = compute_deadline(policy.total_timeout).unwrap();
    let raw = format!("http://pinned.invalid:{}/v1", addr.port());
    let ep_pinned = validate_local_override_url(&raw)
        .unwrap()
        .with_pinned_addrs(vec![addr]);
    let ep_unpinned = validate_local_override_url(&raw).unwrap();

    assert_eq!(
        send_bounded_bytes(&ep_pinned, &policy, deadline, |c, u| c.get(u)).await,
        Ok(b"{}".to_vec())
    );
    srv.await.unwrap();
    assert!(
        send_bounded_bytes(&ep_unpinned, &policy, deadline, |c, u| c.get(u))
            .await
            .is_err()
    );

    let calls = Arc::new(AtomicUsize::new(0));
    let mut dns_policy = default_test_policy();
    dns_policy.connect_timeout = Duration::from_millis(80);
    dns_policy.test_hooks.dns_resolver = Some(Arc::new(StalledResolver {
        calls: Arc::clone(&calls),
    }));
    let d_dns = compute_deadline(Duration::from_secs(4)).unwrap();
    assert_eq!(
        send_bounded_bytes(&ep_pinned, &dns_policy, d_dns, |c, u| c.get(u)).await,
        Err(AuthHttpError::TimedOut)
    );
    assert!(calls.load(Ordering::SeqCst) >= 1);
}
