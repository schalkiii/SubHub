use crate::test_state;
use crate::LockExt;
use base64::Engine;
use subhub_core::{Proxy, ProxyType};

#[test]
fn expand_input_entry_handles_urls_and_base64() {
    // 普通 URL 原样返回
    assert_eq!(
        super::expand_input_entry("https://a.com/sub"),
        vec!["https://a.com/sub".to_string()]
    );
    assert_eq!(
        super::expand_input_entry("  http://b.com/x  "),
        vec!["http://b.com/x".to_string()]
    );
    // base64 解码后是多行 URL 列表
    let list = "https://c.com/1\nhttps://c.com/2\n";
    let encoded = base64::engine::general_purpose::STANDARD.encode(list.as_bytes());
    assert_eq!(
        super::expand_input_entry(&encoded),
        vec!["https://c.com/1".to_string(), "https://c.com/2".to_string()]
    );
    // 非 URL、非 base64 → 空
    assert!(super::expand_input_entry("just some random text").is_empty());
    // 空输入
    assert!(super::expand_input_entry("").is_empty());
}

#[test]
fn is_loopback_server_detects_local_addresses() {
    assert!(super::is_loopback_server("127.0.0.53"));
    assert!(super::is_loopback_server("127.0.0.1"));
    assert!(super::is_loopback_server("::1"));
    assert!(super::is_loopback_server("[::1]"));
    assert!(super::is_loopback_server("0.0.0.0"));
    assert!(super::is_loopback_server("localhost"));
    // 真实公网/域名不应被判为回环
    assert!(!super::is_loopback_server("1.2.3.4"));
    assert!(!super::is_loopback_server("example.com"));
}

#[tokio::test]
async fn remote_admin_requires_token_but_public_routes_stay_open() {
    use axum::{body::Body, routing::get, Router};
    use std::net::SocketAddr;
    use tower::util::ServiceExt;
    let app = Router::new()
        .route("/api/private", get(|| async { "ok" }))
        .route("/api/health", get(|| async { "ok" }))
        .route("/sub", get(|| async { "ok" }))
        .layer(axum::middleware::from_fn_with_state(
            Some("secret".to_string()),
            super::admin_auth,
        ));
    let remote = axum::extract::ConnectInfo(SocketAddr::from(([192, 0, 2, 1], 4000)));
    let request = |path: &str, token: Option<&str>| {
        let mut builder = axum::http::Request::builder()
            .uri(path)
            .extension(remote)
            .header(axum::http::header::HOST, "127.0.0.1:3005")
            .header("x-subhub-request", "1");
        if let Some(token) = token {
            builder = builder.header(axum::http::header::AUTHORIZATION, format!("Bearer {token}"));
        }
        builder.body(Body::empty()).unwrap()
    };
    let denied = app
        .clone()
        .oneshot(request("/api/private", None))
        .await
        .unwrap();
    assert_eq!(denied.status(), axum::http::StatusCode::UNAUTHORIZED);
    let wrong = app
        .clone()
        .oneshot(request("/api/private", Some("wrong")))
        .await
        .unwrap();
    assert_eq!(wrong.status(), axum::http::StatusCode::UNAUTHORIZED);
    let allowed = app
        .clone()
        .oneshot(request("/api/private", Some("secret")))
        .await
        .unwrap();
    assert_eq!(allowed.status(), axum::http::StatusCode::OK);
    let rebound = axum::http::Request::builder()
        .uri("/api/private")
        .extension(remote)
        .header(axum::http::header::HOST, "attacker.example")
        .header("x-subhub-request", "1")
        .header(axum::http::header::AUTHORIZATION, "Bearer secret")
        .body(Body::empty())
        .unwrap();
    let rebound = app.clone().oneshot(rebound).await.unwrap();
    assert_eq!(rebound.status(), axum::http::StatusCode::FORBIDDEN);
    let cross_site = axum::http::Request::builder()
        .uri("/api/private")
        .extension(remote)
        .header(axum::http::header::HOST, "127.0.0.1:3005")
        .header("x-subhub-request", "1")
        .header(axum::http::header::ORIGIN, "http://attacker.example")
        .body(Body::empty())
        .unwrap();
    let cross_site = app.clone().oneshot(cross_site).await.unwrap();
    assert_eq!(cross_site.status(), axum::http::StatusCode::FORBIDDEN);
    let no_header = axum::http::Request::builder()
        .uri("/api/private")
        .extension(remote)
        .header(axum::http::header::HOST, "127.0.0.1:3005")
        .body(Body::empty())
        .unwrap();
    let no_header = app.clone().oneshot(no_header).await.unwrap();
    assert_eq!(no_header.status(), axum::http::StatusCode::FORBIDDEN);
    for path in ["/api/health", "/sub"] {
        let public = app.clone().oneshot(request(path, None)).await.unwrap();
        assert_eq!(public.status(), axum::http::StatusCode::OK);
    }
    let local = axum::extract::ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 4000)));
    let local_request = axum::http::Request::builder()
        .uri("/api/private")
        .extension(local)
        .header(axum::http::header::HOST, "127.0.0.1:3005")
        .header("x-subhub-request", "1")
        .body(Body::empty())
        .unwrap();
    let local = app.clone().oneshot(local_request).await.unwrap();
    assert_eq!(local.status(), axum::http::StatusCode::OK);

    let origin_request = |origin: &str| {
        axum::http::Request::builder()
            .uri("/api/private")
            .extension(remote)
            .header(axum::http::header::HOST, "127.0.0.1:3005")
            .header("x-subhub-request", "1")
            .header(axum::http::header::AUTHORIZATION, "Bearer secret")
            .header(axum::http::header::ORIGIN, origin)
            .body(Body::empty())
            .unwrap()
    };
    let wrong_port = app
        .clone()
        .oneshot(origin_request("http://127.0.0.1:9999"))
        .await
        .unwrap();
    assert_eq!(
        wrong_port.status(),
        axum::http::StatusCode::FORBIDDEN,
        "同主机不同端口不是同源"
    );
    let same_port = app
        .clone()
        .oneshot(origin_request("http://127.0.0.1:3005"))
        .await
        .unwrap();
    assert_eq!(same_port.status(), axum::http::StatusCode::OK);

    let disabled = Router::new()
        .route("/api/private", get(|| async { "ok" }))
        .layer(axum::middleware::from_fn_with_state(
            None::<String>,
            super::admin_auth,
        ));
    let disabled = disabled
        .oneshot(request("/api/private", None))
        .await
        .unwrap();
    assert_eq!(
        disabled.status(),
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    );
}

#[test]
fn same_origin_authority_requires_host_and_port() {
    assert!(super::same_origin_authority(
        "http://127.0.0.1:3005",
        "127.0.0.1:3005"
    ));
    assert!(super::same_origin_authority(
        "https://LOCALHOST:3005",
        "localhost:3005"
    ));
    assert!(super::same_origin_authority(
        "http://[::1]:3005",
        "[::1]:3005"
    ));
    assert!(!super::same_origin_authority(
        "http://127.0.0.1:9999",
        "127.0.0.1:3005"
    ));
    assert!(!super::same_origin_authority(
        "http://localhost:3005",
        "127.0.0.1:3005"
    ));
    assert!(!super::same_origin_authority(
        "http://127.0.0.1:3005/x",
        "127.0.0.1:3005"
    ));
    assert!(!super::same_origin_authority("null", "127.0.0.1:3005"));
}

#[test]
fn admin_token_comparison_rejects_wrong_values() {
    assert!(super::admin_token_matches("secret", "secret"));
    assert!(!super::admin_token_matches("secreu", "secret"));
    assert!(!super::admin_token_matches("", "secret"));
    assert!(!super::admin_token_matches("secret-long", "secret"));
}

#[test]
fn score_untested_node_not_zeroed() {
    // P4: an untested node (available == None) must NOT score 0, otherwise
    // a Top-N export run before any speed test silently drops every node
    // to the bottom of the ranking.
    let p = Proxy::new("n".into(), ProxyType::Ss, "1.2.3.4".into(), 8388);
    let s = super::score_proxy(&p);
    assert!(s > 0.0, "untested node must get a neutral score, got {s}");
    assert!(s.is_finite(), "score must be finite");
}

#[test]
fn score_failed_node_is_zero() {
    // Explicitly failed nodes still score 0.
    let mut p = Proxy::new("n".into(), ProxyType::Ss, "1.2.3.4".into(), 8388);
    p.available = Some(false);
    assert_eq!(super::score_proxy(&p), 0.0);
}

#[test]
fn score_ignores_nan_bandwidth() {
    // P7: a NaN engine bandwidth must not poison the score (must stay finite).
    let mut p = Proxy::new("n".into(), ProxyType::Ss, "1.2.3.4".into(), 8388);
    p.available = Some(true);
    p.latency_ms = Some(100);
    p.bandwidth_measured = true;
    p.download_speed_bps = Some(f64::NAN);
    let s = super::score_proxy(&p);
    assert!(
        s.is_finite(),
        "score must stay finite with NaN bandwidth, got {s}"
    );
}

#[test]
fn apply_mode_untested_catches_data_less_nodes() {
    // 回归：节点被测速流程跑过（last_tested_at 有值）却因 TCP 超时 /
    // 未跑引擎而 tcp/http 均为空（UI 显示 "— —"）时，「仅未测过」必须将其
    // 纳入，不能因 last_tested_at 有值就误判为已测过而跳过。
    let mut no_data = Proxy::new("a".into(), ProxyType::Ss, "1.1.1.1".into(), 8388);
    no_data.last_tested_at = Some(123); // 跑过流程但无任何延迟数据
    assert!(no_data.tcp_latency_ms.is_none() && no_data.http_latency_ms.is_none());

    let mut has_data = Proxy::new("b".into(), ProxyType::Ss, "2.2.2.2".into(), 8389);
    has_data.tcp_latency_ms = Some(50);
    has_data.http_latency_ms = Some(80);

    let filtered = super::apply_mode(vec![no_data, has_data], "untested");
    assert_eq!(filtered.len(), 1, "仅未测过应只保留无延迟数据的节点");
    assert_eq!(filtered[0].server, "1.1.1.1");
}

#[test]
fn redact_url_short_host_does_not_panic() {
    // Q/B1 regression: the old implementation indexed `rest` with an
    // offset computed on the whole string — "https://a@b" panicked
    // (rest="a@b", at=9 → rest[10..]), poisoning the store mutex and
    // killing the server. Any userinfo/host length combination must be
    // safe and the userinfo must be stripped.
    assert_eq!(super::redact_url("https://a@b"), "https://b");
    assert_eq!(
        super::redact_url("https://user:pass@example.com/path?token=secret"),
        "https://example.com/path"
    );
    assert_eq!(
        super::redact_url("https://example.com/x?k=v"),
        "https://example.com/x"
    );
    assert_eq!(super::redact_url("not a url"), "not a url");
    // '@' but no scheme separator: fall through untouched (minus query)
    assert_eq!(super::redact_url("user@host"), "user@host");
}

#[tokio::test]
async fn write_handler_reports_persistence_failure() {
    let path = std::env::temp_dir().join(format!(
        "subhub_persist_failure_{}_{}.db",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let db = super::db::Db::open(Some(path.clone())).unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute(
            "CREATE TRIGGER fail_sub BEFORE INSERT ON subscriptions \
                 BEGIN SELECT RAISE(ABORT, 'forced'); END",
            [],
        )
        .unwrap();
    let mut state = test_state();
    state.db = Some(db);
    let mut proxy = Proxy::new("dead".into(), ProxyType::Ss, "1.1.1.1".into(), 8388);
    proxy.available = Some(false);
    state.store.lock_ok()[0].proxies.push(proxy);
    let result = super::handlers::maintenance::cleanup_bad(axum::extract::State(state)).await;
    assert_eq!(
        result.unwrap_err().0,
        axum::http::StatusCode::INTERNAL_SERVER_ERROR
    );
    let _ = std::fs::remove_file(path);
}

#[test]
fn auto_remove_after_consecutive_failures() {
    // The "remove after N consecutive failures" rule: a node is dropped only
    // once it has been found unavailable `threshold` times in a row, and a
    // single successful test resets the counter.
    use subhub_core::speedtest::SpeedTestResult;

    let state = test_state();
    *state.remove_after_fails.lock_ok() = 3;

    let mut p = Proxy::new("n".to_string(), ProxyType::Ss, "1.2.3.4".to_string(), 8388);
    p.password = Some("pw".to_string());
    p.method = Some("aes-256-gcm".to_string());
    state.store.lock_ok()[0].proxies.push(p.clone());
    {
        let mut guard = state.store.lock_ok();
        let proxies = guard[0].proxies.clone();
        guard[0].health.recompute(&proxies);
    }
    assert_eq!(state.store.lock_ok()[0].health.node_count, 1);

    let down = |p: &Proxy| SpeedTestResult {
        fingerprint: p.fingerprint(),
        name: p.name.clone(),
        tcp_latency_ms: None,
        http_latency_ms: None,
        available: false,
        download_speed_bps: None,
        error: Some("x".to_string()),
    };

    // Below threshold: never removed.
    assert_eq!(
        super::persist_results(&state, &[p.clone()], &[down(&p)], &[None], &[None]),
        0
    );
    assert_eq!(
        super::persist_results(&state, &[p.clone()], &[down(&p)], &[None], &[None]),
        0
    );
    assert_eq!(
        state.store.lock_ok()[0].proxies.len(),
        1,
        "survives before threshold"
    );

    // At threshold: removed this run.
    assert_eq!(
        super::persist_results(&state, &[p.clone()], &[down(&p)], &[None], &[None]),
        1
    );
    assert_eq!(
        state.store.lock_ok()[0].proxies.len(),
        0,
        "removed at threshold"
    );
    assert_eq!(
        state.store.lock_ok()[0].health.node_count,
        0,
        "removed nodes must be reflected in derived health"
    );

    // A success resets the counter (a flaky node is not removed after one blip).
    let mut p2 = Proxy::new("m".to_string(), ProxyType::Ss, "9.9.9.9".to_string(), 8388);
    p2.password = Some("pw".to_string());
    p2.method = Some("aes-256-gcm".to_string());
    state.store.lock_ok()[0].proxies.push(p2.clone());
    super::persist_results(&state, &[p2.clone()], &[down(&p2)], &[None], &[None]);
    super::persist_results(&state, &[p2.clone()], &[down(&p2)], &[None], &[None]);
    assert_eq!(
        state.store.lock_ok()[0].proxies.len(),
        1,
        "still alive at 2 fails"
    );
    let up = SpeedTestResult {
        fingerprint: p2.fingerprint(),
        name: p2.name.clone(),
        tcp_latency_ms: Some(50),
        http_latency_ms: None,
        available: true,
        download_speed_bps: None,
        error: None,
    };
    super::persist_results(&state, &[p2.clone()], &[up], &[None], &[None]);
    let after = &state.store.lock_ok()[0].proxies[0];
    assert_eq!(after.consecutive_failures, 0, "success resets counter");
}

#[tokio::test]
async fn speedtest_runs_are_serialized() {
    let state = test_state();
    let first = super::speedtest_lock().clone().lock_owned().await;
    let second = tokio::spawn(async move {
        let _guard = super::speedtest_lock().clone().lock_owned().await;
        super::run_and_persist_speedtest_locked(&state, &[], 1000, 1, None).await
    });
    assert!(!second.is_finished(), "second run must wait for the first");
    drop(first);
    assert_eq!(second.await.unwrap(), 0);
}

#[test]
fn engine_latency_becomes_primary_latency() {
    use subhub_core::speedtest::SpeedTestResult;

    let state = test_state();
    *state.engine_bin.lock_ok() = Some("fixture-engine".into());
    let mut proxy = Proxy::new("n".into(), ProxyType::Ss, "1.2.3.4".into(), 8388);
    proxy.password = Some("pw".into());
    proxy.method = Some("aes-256-gcm".into());
    state.store.lock_ok()[0].proxies.push(proxy.clone());

    let tcp = SpeedTestResult {
        fingerprint: proxy.fingerprint(),
        name: proxy.name.clone(),
        tcp_latency_ms: Some(100),
        http_latency_ms: None,
        available: true,
        download_speed_bps: None,
        error: None,
    };
    super::persist_results(
        &state,
        std::slice::from_ref(&proxy),
        std::slice::from_ref(&tcp),
        &[Some(Some(500))],
        &[None],
    );
    let stored = &state.store.lock_ok()[0].proxies[0];
    assert_eq!(stored.available, Some(true));
    assert_eq!(stored.tcp_latency_ms, Some(100));
    assert_eq!(stored.http_latency_ms, Some(500));
    assert_eq!(stored.latency_ms, Some(500));
}

#[test]
fn health_recomputes_when_auto_remove_disabled() {
    use subhub_core::speedtest::SpeedTestResult;

    let state = test_state();
    let mut proxy = Proxy::new("n".into(), ProxyType::Ss, "1.2.3.4".into(), 8388);
    proxy.password = Some("pw".into());
    proxy.method = Some("aes-256-gcm".into());
    proxy.available = Some(true);
    state.store.lock_ok()[0].proxies.push(proxy.clone());
    {
        let mut guard = state.store.lock_ok();
        let proxies = guard[0].proxies.clone();
        guard[0].health.recompute(&proxies);
    }
    assert_eq!(state.store.lock_ok()[0].health.healthy_node_count, 1);

    let down = SpeedTestResult {
        fingerprint: proxy.fingerprint(),
        name: proxy.name.clone(),
        tcp_latency_ms: None,
        http_latency_ms: None,
        available: false,
        download_speed_bps: None,
        error: Some("down".into()),
    };
    super::persist_results(
        &state,
        std::slice::from_ref(&proxy),
        std::slice::from_ref(&down),
        &[None],
        &[None],
    );
    let guard = state.store.lock_ok();
    assert_eq!(guard[0].proxies.len(), 1);
    assert_eq!(guard[0].health.node_count, 1);
    assert_eq!(guard[0].health.healthy_node_count, 0);
}

#[test]
fn full_speedtest_engine_failure_clears_stale_green() {
    use subhub_core::speedtest::SpeedTestResult;

    let state = test_state();
    *state.engine_bin.lock_ok() = Some("fixture-engine".into());
    let mut proxy = Proxy::new("n".into(), ProxyType::Ss, "1.2.3.4".into(), 8388);
    proxy.password = Some("pw".into());
    proxy.method = Some("aes-256-gcm".into());
    proxy.available = Some(true);
    proxy.http_latency_ms = Some(90);
    proxy.latency_ms = Some(90);
    proxy.bandwidth_measured = true;
    state.store.lock_ok()[0].proxies.push(proxy.clone());

    let tcp = SpeedTestResult {
        fingerprint: proxy.fingerprint(),
        name: proxy.name.clone(),
        tcp_latency_ms: Some(20),
        http_latency_ms: None,
        available: true,
        download_speed_bps: None,
        error: None,
    };
    super::persist_results(
        &state,
        std::slice::from_ref(&proxy),
        std::slice::from_ref(&tcp),
        &[None],
        &[None],
    );
    let stored = &state.store.lock_ok()[0].proxies[0];
    assert_eq!(stored.available, None);
    assert_eq!(stored.http_latency_ms, None);
    assert_eq!(stored.latency_ms, None);
    assert!(!stored.bandwidth_measured);
}

#[test]
fn engine_setting_snapshot_controls_full_result() {
    use subhub_core::speedtest::SpeedTestResult;

    let state = test_state();
    *state.engine_bin.lock_ok() = Some("fixture-engine".into());
    let mut proxy = Proxy::new("n".into(), ProxyType::Ss, "1.2.3.4".into(), 8388);
    proxy.password = Some("pw".into());
    proxy.method = Some("aes-256-gcm".into());
    state.store.lock_ok()[0].proxies.push(proxy.clone());

    let tcp = SpeedTestResult {
        fingerprint: proxy.fingerprint(),
        name: proxy.name.clone(),
        tcp_latency_ms: Some(20),
        http_latency_ms: None,
        available: true,
        download_speed_bps: None,
        error: None,
    };
    // 模拟测速期间用户停用引擎：本轮开始时已配置引擎，仍必须按 HTTP 失败判红。
    *state.engine_bin.lock_ok() = None;
    super::persist_results_with_mode(
        &state,
        std::slice::from_ref(&proxy),
        std::slice::from_ref(&tcp),
        &[Some(None)],
        &[None],
        super::PersistOptions {
            mode: super::PersistMode::Full,
            engine_configured: true,
            scope: None,
        },
    );
    assert_eq!(state.store.lock_ok()[0].proxies[0].available, Some(false));
}

#[test]
fn tcp_only_health_check_preserves_engine_verdict() {
    // 已配置引擎时，定时健康检查只跑 TCP：
    // - TCP 成功不得把未测节点（None）改成可用（Some(true)），也不得累加失败计数；
    // - 只有 TCP 失败才降级为不可用（Some(false)）并累加一次失败。
    use subhub_core::speedtest::SpeedTestResult;

    let state = test_state();
    *state.engine_bin.lock_ok() = Some("dummy-engine".to_string());

    let mut p = Proxy::new("n".to_string(), ProxyType::Ss, "1.2.3.4".to_string(), 8388);
    p.password = Some("pw".to_string());
    p.method = Some("aes-256-gcm".to_string());
    p.http_latency_ms = Some(90);
    p.available = None;
    state.store.lock_ok()[0].proxies.push(p.clone());

    let tcp_ok = SpeedTestResult {
        fingerprint: p.fingerprint(),
        name: p.name.clone(),
        tcp_latency_ms: Some(20),
        http_latency_ms: None,
        available: true,
        download_speed_bps: None,
        error: None,
    };
    super::persist_results_with_mode(
        &state,
        &[p.clone()],
        std::slice::from_ref(&tcp_ok),
        &[None],
        &[None],
        super::PersistOptions {
            mode: super::PersistMode::TcpOnly,
            engine_configured: true,
            scope: None,
        },
    );
    {
        let guard = state.store.lock_ok();
        let after = &guard[0].proxies[0];
        assert_eq!(after.available, None, "未测节点不能因 TCP 通被判死");
        assert_eq!(after.consecutive_failures, 0, "不应累加失败计数");
        assert_eq!(after.tcp_latency_ms, Some(20));
        assert_eq!(after.http_latency_ms, Some(90), "不得抹掉上次 HTTP 实测");
    }

    // 上一轮引擎判可用 → TCP 通时保持可用。
    state.store.lock_ok()[0].proxies[0].available = Some(true);
    super::persist_results_with_mode(
        &state,
        &[p.clone()],
        &[tcp_ok],
        &[None],
        &[None],
        super::PersistOptions {
            mode: super::PersistMode::TcpOnly,
            engine_configured: true,
            scope: None,
        },
    );
    assert_eq!(state.store.lock_ok()[0].proxies[0].available, Some(true));

    // TCP 都不通 → 安全降级为不可用，并累加一次失败。
    let tcp_fail = SpeedTestResult {
        fingerprint: p.fingerprint(),
        name: p.name.clone(),
        tcp_latency_ms: None,
        http_latency_ms: None,
        available: false,
        download_speed_bps: None,
        error: Some("conn refused".to_string()),
    };
    super::persist_results_with_mode(
        &state,
        &[p],
        &[tcp_fail],
        &[None],
        &[None],
        super::PersistOptions {
            mode: super::PersistMode::TcpOnly,
            engine_configured: true,
            scope: None,
        },
    );
    let guard = state.store.lock_ok();
    let after = &guard[0].proxies[0];
    assert_eq!(after.available, Some(false));
    assert_eq!(after.consecutive_failures, 1);
    assert_eq!(
        after.http_latency_ms, None,
        "TCP 已失败时旧 HTTP 延迟必须清掉，避免不可用却仍显示 HTTP 数据"
    );
}

#[test]
fn tcp_only_persist_does_not_downgrade_udp_only_nodes() {
    use subhub_core::speedtest::SpeedTestResult;

    let state = test_state();
    *state.engine_bin.lock_ok() = Some("dummy-engine".to_string());
    let mut hy2 = Proxy::new(
        "hy2".to_string(),
        ProxyType::Hysteria2,
        "1.1.1.1".to_string(),
        443,
    );
    hy2.password = Some("pw".to_string());
    hy2.available = Some(true);
    hy2.http_latency_ms = Some(80);
    state.store.lock_ok()[0].proxies.push(hy2.clone());

    let tcp_fail = SpeedTestResult {
        fingerprint: hy2.fingerprint(),
        name: hy2.name.clone(),
        tcp_latency_ms: None,
        http_latency_ms: None,
        available: false,
        download_speed_bps: None,
        error: Some("tcp refused".to_string()),
    };
    super::persist_results_with_mode(
        &state,
        std::slice::from_ref(&hy2),
        std::slice::from_ref(&tcp_fail),
        &[None],
        &[None],
        super::PersistOptions {
            mode: super::PersistMode::TcpOnly,
            engine_configured: true,
            scope: None,
        },
    );
    let guard = state.store.lock_ok();
    let after = &guard[0].proxies[0];
    assert_eq!(
        after.available,
        Some(true),
        "UDP-only 节点不能被 TCP 失败降级"
    );
    assert_eq!(after.http_latency_ms, Some(80));
    assert_eq!(after.consecutive_failures, 0);
}

#[test]
fn tcp_probe_targets_skip_udp_only_proxies() {
    let mut hy2 = Proxy::new(
        "hy2".to_string(),
        ProxyType::Hysteria2,
        "1.1.1.1".to_string(),
        443,
    );
    hy2.password = Some("pw".to_string());
    let mut tuic = Proxy::new(
        "tuic".to_string(),
        ProxyType::Tuic,
        "2.2.2.2".to_string(),
        443,
    );
    tuic.uuid = Some("u".to_string());
    tuic.password = Some("pw".to_string());

    let ss = Proxy::new("ss".to_string(), ProxyType::Ss, "3.3.3.3".to_string(), 8388);
    let vless = Proxy::new(
        "vless".to_string(),
        ProxyType::Vless,
        "4.4.4.4".to_string(),
        443,
    );
    let targets = super::tcp_probe_targets(&[hy2, tuic, ss, vless]);
    assert_eq!(targets.len(), 2, "TCP-only 只能测 TCP 协议");
    assert!(targets.iter().all(|p| !p.type_.is_udp_only()));
}

#[test]
fn scoped_persist_only_touches_named_subscription() {
    // 单订阅测速 / 定时健康检查只拿到一部分节点快照；同指纹节点若同时
    // 存在于另一条订阅，按全库 fingerprint 回写会污染那条订阅。scope
    // 必须把写入限制在本轮实际测过的订阅上。
    use subhub_core::speedtest::SpeedTestResult;

    let state = test_state();
    let mut p = Proxy::new("n".to_string(), ProxyType::Ss, "1.2.3.4".to_string(), 8388);
    p.password = Some("pw".to_string());
    p.method = Some("aes-256-gcm".to_string());

    let first_id = {
        let mut guard = state.store.lock_ok();
        guard[0].proxies.push(p.clone());
        guard[0].id.clone()
    };
    let mut other =
        subhub_core::Subscription::new("other".to_string(), "pasted".to_string(), vec![p.clone()]);
    other.id = "sub_other".to_string();
    state.store.lock_ok().push(other);

    let tcp = SpeedTestResult {
        fingerprint: p.fingerprint(),
        name: p.name.clone(),
        tcp_latency_ms: None,
        http_latency_ms: None,
        available: false,
        download_speed_bps: None,
        error: Some("down".to_string()),
    };
    let scope = std::collections::HashSet::from([first_id]);
    super::persist_results_with_mode(
        &state,
        std::slice::from_ref(&p),
        std::slice::from_ref(&tcp),
        &[None],
        &[None],
        super::PersistOptions {
            mode: super::PersistMode::Full,
            engine_configured: false,
            scope: Some(&scope),
        },
    );

    let guard = state.store.lock_ok();
    assert_eq!(guard[0].proxies[0].available, Some(false));
    assert_eq!(
        guard[1].proxies[0].available, None,
        "未选中的订阅不得被改写"
    );
    assert_eq!(guard[1].proxies[0].last_tested_at, None);
}

#[test]
fn parse_desc_accepts_documented_and_webui_forms() {
    assert!(super::parse_desc(&Some("1".into())));
    assert!(super::parse_desc(&Some("true".into())));
    assert!(super::parse_desc(&Some("TRUE".into())));
    assert!(!super::parse_desc(&Some("0".into())));
    assert!(!super::parse_desc(&Some("false".into())));
    assert!(!super::parse_desc(&None));
}

#[test]
fn resolve_bind_addr_handles_ipv4_ipv6_and_rejects_bad_input() {
    let v4 = super::resolve_bind_addr("127.0.0.1", 3005).unwrap();
    assert_eq!(v4.to_string(), "127.0.0.1:3005");
    let v6 = super::resolve_bind_addr(" ::1 ", 3005).unwrap();
    assert_eq!(v6.to_string(), "[::1]:3005");
    assert!(super::resolve_bind_addr("localhost", 3005).is_err());
    assert!(super::resolve_bind_addr("127.0.0.1:3005", 3005).is_err());
    assert!(super::resolve_bind_addr("0.0.0.0", 3005).is_ok());
}

#[test]
fn sub_name_from_url_ignores_userinfo_and_ipv6_brackets() {
    assert_eq!(
        super::sub_name_from_url("https://user:pass@example.com/sub?token=x"),
        "example.com"
    );
    assert_eq!(super::sub_name_from_url("http://[::1]:3005/sub"), "[::1]");
    assert_eq!(
        super::sub_name_from_url("https://sub.example.com:8443/api"),
        "sub.example.com"
    );
    assert_eq!(super::sub_name_from_url("not a url"), "not a url");
    assert_eq!(super::sub_name_from_url("   "), "订阅");
}

#[test]
fn resolve_top_n_distinguishes_zero_override_from_absent() {
    // 参数缺省 → 用全局；显式 0 → 全部（覆盖全局）；显式 N → N。
    assert_eq!(super::resolve_top_n(None, 50), Some(50));
    assert_eq!(super::resolve_top_n(None, 0), None);
    assert_eq!(super::resolve_top_n(Some(0), 50), None);
    assert_eq!(super::resolve_top_n(Some(0), 0), None);
    assert_eq!(super::resolve_top_n(Some(10), 50), Some(10));
    assert_eq!(super::resolve_top_n(Some(10), 0), Some(10));
}

#[test]
fn clamp_schedule_keeps_zero_and_enforces_minimum() {
    assert_eq!(super::clamp_schedule(0), 0, "0 仍表示关闭");
    assert_eq!(super::clamp_schedule(1), super::MIN_SCHEDULER_SEC);
    assert_eq!(super::clamp_schedule(59), super::MIN_SCHEDULER_SEC);
    assert_eq!(super::clamp_schedule(60), 60);
    assert_eq!(super::clamp_schedule(3600), 3600);
}

#[tokio::test]
async fn dashboard_cache_invalidates_after_writes() {
    use axum::http::Method;
    use tower::util::ServiceExt;

    let state = super::test_state();
    let app = super::build_router(state.clone(), None);

    let first = app
        .clone()
        .oneshot(local_request(Method::GET, "/api/dashboard"))
        .await
        .unwrap();
    let body = axum::body::to_bytes(first.into_body(), usize::MAX)
        .await
        .unwrap();
    let first: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(first["total"], 0);

    let mut node = subhub_core::Proxy::new(
        "dash-cache".into(),
        subhub_core::ProxyType::Ss,
        "1.2.3.4".into(),
        8388,
    );
    node.password = Some("pw".into());
    node.method = Some("aes-256-gcm".into());
    node.available = Some(true);
    state.store.lock_ok()[0].proxies.push(node);
    super::persist_all(&state).unwrap();

    let second = app
        .oneshot(local_request(Method::GET, "/api/dashboard"))
        .await
        .unwrap();
    let body = axum::body::to_bytes(second.into_body(), usize::MAX)
        .await
        .unwrap();
    let second: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(second["total"], 1, "写操作后仪表盘缓存必须失效");
}

#[tokio::test]
async fn list_cache_invalidates_after_writes() {
    use axum::http::Method;
    use tower::util::ServiceExt;

    let state = super::test_state();
    let app = super::build_router(state.clone(), None);
    let url = "/api/proxies?page=1&page_size=50";

    let first = app
        .clone()
        .oneshot(local_request(Method::GET, url))
        .await
        .unwrap();
    let body = axum::body::to_bytes(first.into_body(), usize::MAX)
        .await
        .unwrap();
    let first: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(first["total"], 0);

    let mut node = subhub_core::Proxy::new(
        "list-cache".into(),
        subhub_core::ProxyType::Ss,
        "1.2.3.4".into(),
        8388,
    );
    node.password = Some("pw".into());
    node.method = Some("aes-256-gcm".into());
    state.store.lock_ok()[0].proxies.push(node);
    super::persist_all(&state).unwrap();

    let second = app.oneshot(local_request(Method::GET, url)).await.unwrap();
    let body = axum::body::to_bytes(second.into_body(), usize::MAX)
        .await
        .unwrap();
    let second: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(second["total"], 1, "写操作后节点列表缓存必须失效");
}

#[test]
fn export_dedup_drops_unusable_and_duplicate_nodes() {
    use subhub_core::{Proxy, ProxyType, Subscription};

    let node = |name: &str, available: Option<bool>| {
        let mut p = Proxy::new(name.into(), ProxyType::Ss, "1.2.3.4".into(), 8388);
        p.password = Some("pw".into());
        p.method = Some("aes-256-gcm".into());
        p.available = available;
        p
    };

    let alive = node("alive", Some(true));
    let dead = node("dead", Some(false));
    let sub = Subscription::new(
        "sub".into(),
        "pasted".into(),
        vec![alive.clone(), dead, alive],
    );

    let out = super::flatten_dedup_export(&[sub], None);
    assert_eq!(out.len(), 1, "同指纹只留一个，死节点必须被过滤");
    assert_eq!(out[0].name, "alive");
    assert!(out[0].is_usable());
}

#[test]
fn export_dedup_respects_sub_id_filter() {
    use subhub_core::{Proxy, ProxyType, Subscription};

    let node = |name: &str| {
        let mut p = Proxy::new(name.into(), ProxyType::Ss, "1.2.3.4".into(), 8388);
        p.password = Some("pw".into());
        p.method = Some("aes-256-gcm".into());
        p
    };
    let mut a = Subscription::new("A".into(), "pasted".into(), vec![node("A")]);
    a.id = "sub_a".into();
    let mut b = Subscription::new("B".into(), "pasted".into(), vec![node("B")]);
    b.id = "sub_b".into();

    let out = super::flatten_dedup_export(&[a, b], Some(&["sub_b".to_string()]));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].name, "B");
}

#[test]
fn sub_content_cache_invalidates_after_writes() {
    use subhub_core::{Proxy, ProxyType};

    let state = super::test_state();
    let mut node = Proxy::new("cache-a".into(), ProxyType::Ss, "1.2.3.4".into(), 8388);
    node.password = Some("pw".into());
    node.method = Some("aes-256-gcm".into());
    node.available = Some(true);
    state.store.lock_ok()[0].proxies.push(node);

    let q: super::SubQuery = serde_json::from_value(serde_json::json!({})).unwrap();
    let (first, _) = super::build_sub_content(&state, &q).unwrap();
    assert!(String::from_utf8_lossy(&first).contains("cache-a"));

    // 命中缓存时不应该看到新节点，直到数据版本被写操作推进。
    let (cached, _) = super::build_sub_content(&state, &q).unwrap();
    assert_eq!(first, cached);

    let mut node = Proxy::new("cache-b".into(), ProxyType::Ss, "5.6.7.8".into(), 8388);
    node.password = Some("pw".into());
    node.method = Some("aes-256-gcm".into());
    node.available = Some(true);
    state.store.lock_ok()[0].proxies.push(node);
    super::persist_all(&state).unwrap();

    let (after, _) = super::build_sub_content(&state, &q).unwrap();
    let after = String::from_utf8_lossy(&after);
    assert!(after.contains("cache-a"));
    assert!(after.contains("cache-b"), "写操作后必须重新构建订阅内容");
}

#[test]
fn sse_progress_total_matches_active_stages() {
    assert_eq!(super::sse_unit_total(0, false), 0);
    assert_eq!(super::sse_unit_total(3, false), 3, "无引擎只有 TCP 阶段");
    assert_eq!(super::sse_unit_total(3, true), 6, "有引擎：TCP + HTTP 两段");
}

#[test]
fn sub_export_item_round_trips_health_metadata() {
    // 旧备份（仅节点）缺健康字段时：enabled 默认 true，其余为 None。
    let old = r#"{"id":"sub_1","name":"A","source":"pasted","source_type":"local","proxies":[]}"#;
    let item: super::SubExportItem = serde_json::from_str(old).unwrap();
    assert!(item.health_enabled, "旧备份缺省应视为启用");
    assert!(item.last_checked_at.is_none());
    assert!(item.upload.is_none());
    assert!(item.uid.is_empty(), "旧备份没有 uid");

    // 新备份必须原样保留 uid 与健康/用量字段。
    let json = r#"{
            "id":"sub_2","uid":"u_abc","name":"B","source":"https://b.example/sub",
            "source_type":"remote","health_enabled":true,"proxies":[],
            "last_checked_at":111,"last_updated_at":222,"last_healthy_at":333,
            "last_error":"boom","upload":1,"download":2,"total":3,"expire":4
        }"#;
    let item: super::SubExportItem = serde_json::from_str(json).unwrap();
    assert_eq!(item.uid, "u_abc");
    assert_eq!(item.last_checked_at, Some(111));
    assert_eq!(item.last_healthy_at, Some(333));
    assert_eq!(item.last_error.as_deref(), Some("boom"));
    assert_eq!(item.upload, Some(1));
    assert_eq!(item.expire, Some(4));
    let back = serde_json::to_value(&item).unwrap();
    assert_eq!(back["download"], 2);
}

fn test_app() -> axum::Router {
    super::build_router(super::test_state(), None)
}

fn local_request(method: axum::http::Method, path: &str) -> axum::http::Request<axum::body::Body> {
    use axum::extract::ConnectInfo;
    use axum::http::{header, Request};
    use std::net::SocketAddr;

    Request::builder()
        .method(method)
        .uri(path)
        .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 4000))))
        .header(header::HOST, "127.0.0.1:3005")
        .header("x-subhub-request", "1")
        .body(axum::body::Body::empty())
        .unwrap()
}

#[tokio::test]
async fn read_only_api_routes_are_wired_and_return_ok() {
    use axum::http::{Method, StatusCode};
    use tower::util::ServiceExt;

    let paths = [
        "/api/health",
        "/api/subscriptions",
        "/api/proxies",
        "/api/dashboard",
        "/api/trends",
        "/api/settings",
        "/api/settings/export",
        "/api/subscriptions/export",
        "/api/nodes/top",
        "/api/proxy-yaml?fp=none",
        "/sub",
    ];

    for path in paths {
        let response = test_app()
            .oneshot(local_request(Method::GET, path))
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "GET {path} 应返回 200，实际 {}",
            response.status()
        );
        if matches!(path, "/api/health" | "/api/settings" | "/api/proxies") {
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
            match path {
                "/api/health" => assert_eq!(json["status"], "ok", "健康检查必须报 ok"),
                "/api/settings" => {
                    assert_eq!(json["bind_addr"], "127.0.0.1", "默认监听地址");
                }
                "/api/proxies" => {
                    assert_eq!(json["total"], 0, "空库没有节点");
                    assert_eq!(json["items"].as_array().map(Vec::len), Some(0));
                }
                _ => {}
            }
        }
    }
}

async fn response_json(response: axum::response::Response) -> serde_json::Value {
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&body).unwrap()
}

#[tokio::test]
async fn paste_import_rename_and_delete_round_trip() {
    use axum::http::{Method, StatusCode};
    use tower::util::ServiceExt;

    let app = test_app();

    let empty = app
        .clone()
        .oneshot(local_json_request(
            Method::POST,
            "/api/import",
            serde_json::json!({ "content": "" }),
        ))
        .await
        .unwrap();
    assert_eq!(empty.status(), StatusCode::BAD_REQUEST);

    // 回环地址的节点会被测速流程直接跳过，不会访问外网。
    let content = "ss://aes-256-gcm:pass@127.0.0.1:8388#本地节点";
    let imported = app
        .clone()
        .oneshot(local_json_request(
            Method::POST,
            "/api/import",
            serde_json::json!({ "content": content, "name": "粘贴测试" }),
        ))
        .await
        .unwrap();
    assert_eq!(imported.status(), StatusCode::OK);
    let imported = response_json(imported).await;
    assert_eq!(imported["added"], 1);
    assert_eq!(imported["total"], 1);
    assert_eq!(imported["subscriptions"], 2);

    let list = app
        .clone()
        .oneshot(local_request(Method::GET, "/api/subscriptions"))
        .await
        .unwrap();
    assert_eq!(list.status(), StatusCode::OK);
    let list = response_json(list).await;
    let items = list.as_array().expect("订阅列表必须是数组");
    let item = items
        .iter()
        .find(|item| item["name"] == "粘贴测试")
        .expect("刚导入的订阅必须在列表里");
    let id = item["id"].as_str().unwrap().to_string();
    assert_eq!(item["source"], "pasted");

    let renamed = app
        .clone()
        .oneshot(local_json_request(
            Method::PATCH,
            &format!("/api/subscriptions/{id}"),
            serde_json::json!({ "name": "重命名后的订阅" }),
        ))
        .await
        .unwrap();
    assert_eq!(renamed.status(), StatusCode::OK);
    let renamed = response_json(renamed).await;
    assert_eq!(renamed["status"], "ok");
    assert_eq!(renamed["name"], "重命名后的订阅");

    let missing = app
        .clone()
        .oneshot(local_json_request(
            Method::PATCH,
            "/api/subscriptions/sub_missing",
            serde_json::json!({ "name": "不存在" }),
        ))
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    let deleted = app
        .clone()
        .oneshot(local_request(
            Method::DELETE,
            &format!("/api/subscriptions/{id}"),
        ))
        .await
        .unwrap();
    assert_eq!(deleted.status(), StatusCode::OK);
    let deleted = response_json(deleted).await;
    assert_eq!(deleted["subscriptions"], 1);

    let deleted_again = app
        .oneshot(local_request(
            Method::DELETE,
            &format!("/api/subscriptions/{id}"),
        ))
        .await
        .unwrap();
    assert_eq!(deleted_again.status(), StatusCode::NOT_FOUND);
}

fn local_json_request(
    method: axum::http::Method,
    path: &str,
    body: serde_json::Value,
) -> axum::http::Request<axum::body::Body> {
    use axum::extract::ConnectInfo;
    use axum::http::{header, Request};
    use std::net::SocketAddr;

    Request::builder()
        .method(method)
        .uri(path)
        .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 4000))))
        .header(header::HOST, "127.0.0.1:3005")
        .header("x-subhub-request", "1")
        .header(header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap()
}

#[tokio::test]
async fn settings_post_updates_fields_and_rejects_bad_bind_addr() {
    use axum::http::{Method, StatusCode};
    use tower::util::ServiceExt;

    let state = super::test_state();
    let app = super::build_router(state.clone(), None);

    let ok = app
        .clone()
        .oneshot(local_json_request(
            Method::POST,
            "/api/settings",
            serde_json::json!({ "top_n": 3, "auto_refresh_sec": 0 }),
        ))
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(*state.top_n.lock_ok(), 3);

    // 非 IP 字面量的监听地址必须拒绝，不能悄悄放大监听范围。
    let bad = app
        .oneshot(local_json_request(
            Method::POST,
            "/api/settings",
            serde_json::json!({ "bind_addr": "localhost" }),
        ))
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    assert_eq!(*state.bind_addr.lock_ok(), "127.0.0.1");
}

#[tokio::test]
async fn mutation_endpoints_reject_unknown_or_invalid_input() {
    use axum::http::{Method, StatusCode};
    use tower::util::ServiceExt;

    let cases = [
        (
            Method::DELETE,
            "/api/subscriptions/nope",
            serde_json::json!({}),
            StatusCode::NOT_FOUND,
        ),
        (
            Method::PATCH,
            "/api/subscriptions/nope",
            serde_json::json!({ "name": "x" }),
            StatusCode::NOT_FOUND,
        ),
        (
            Method::PATCH,
            "/api/subscriptions/nope",
            serde_json::json!({ "name": "   " }),
            StatusCode::BAD_REQUEST,
        ),
        (
            Method::POST,
            "/api/proxies/delete",
            serde_json::json!({ "sub_id": "s", "fingerprint": "missing" }),
            StatusCode::NOT_FOUND,
        ),
        (
            Method::POST,
            "/api/import",
            serde_json::json!({ "content": "" }),
            StatusCode::BAD_REQUEST,
        ),
    ];

    for (method, path, body, expected) in cases {
        let response = test_app()
            .oneshot(local_json_request(method.clone(), path, body))
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            expected,
            "{method} {path} 应返回 {expected}，实际 {}",
            response.status()
        );
    }
}

#[tokio::test]
async fn empty_batch_import_and_prune_are_noops() {
    use axum::http::{Method, StatusCode};
    use tower::util::ServiceExt;

    for (path, body) in [
        ("/api/subscriptions", serde_json::json!({ "urls": [] })),
        (
            "/api/subscriptions/import",
            serde_json::json!({ "subscriptions": [] }),
        ),
    ] {
        let response = test_app()
            .oneshot(local_json_request(Method::POST, path, body))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "POST {path}");
    }

    let pruned = test_app()
        .oneshot(local_json_request(
            Method::POST,
            "/api/subscriptions/prune",
            serde_json::json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(pruned.status(), StatusCode::OK);
}
