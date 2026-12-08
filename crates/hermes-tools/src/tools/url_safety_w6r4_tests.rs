use super::*;

#[test]
fn qq_multimedia_exception_reads_benchmark_ipv4_inside_mapped_ipv6() {
    let allowed = |ip: &str| {
        let ip: IpAddr = ip.parse().unwrap();
        qq_multimedia_benchmark_exception(QQ_MULTIMEDIA_HOST, "https", &ip)
    };
    assert!(allowed("::ffff:198.18.0.23"));
    assert!(allowed("::ffff:198.19.255.1"));
    assert!(!allowed("::ffff:10.0.0.1"));
    assert!(!allowed("fd00::c612:17"));
}
