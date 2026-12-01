//! Shared speed-test pipeline: TCP latency plus optional engine HTTP probe.
//!
//! Pure move from `lib.rs` (R4-14 step 2). Result persistence and the
//! process-wide speed-test lock intentionally stay in `lib.rs`.

use std::sync::Arc;

use subhub_core::speedtest::SpeedTestResult;
use subhub_core::Proxy;

use crate::engine;

/// 共享测速入口：始终测 TCP 延迟；配置引擎时追加真实 HTTP 往返实测。
/// 返回 `(tcp_results, engine_http, engine_bw)`；除 `tcp_results` 按完成顺序
/// 返回外，其余与输入 `proxies` 同序。TCP 结果通过 fingerprint 回写。
/// Note: speed tests never go through any upstream proxy (`fetch_proxy` /
/// `use_proxy`).  TCP ping connects directly to each node's server:port;
/// engine-based tests use their own external binary config. This is
/// intentional —a proxy toggle should only affect *fetching* subscriptions,
/// not measuring raw node quality.
pub(crate) async fn run_speedtest_core(
    proxies: &[Proxy],

    timeout_ms: u64,

    concurrency: usize,

    engine_bin: Option<String>,
) -> (
    Vec<SpeedTestResult>,
    Vec<Option<Option<u64>>>,
    Vec<Option<Option<f64>>>,
) {
    let proxies_tcp = proxies.to_vec();

    // TCP 阶段的两处针对性调优。实测 250 节点全量测速：TCP 阶段独占 ~190s，
    // 而 engine HTTP 探测整批只要 ~76s —— TCP 才是全量测速的时间大头。
    //
    // 1) TCP 握手不需要引擎级长超时，但仍保留 5s 上限，避免高延迟节点被 3s
    //    硬截断成假阴性。
    let tcp_timeout = timeout_ms.min(5_000);
    // 2) 更高的并发：`concurrency` 是给**引擎探测**用的（每个节点要经代理
    //    发真实 HTTP 请求，压力重），但 TCP ping 只是一次裸握手，轻得多。
    //    沿用引擎的并发会让 250 节点排 31 波（实测 UI 传 8），光排队就吃掉
    //    绝大部分时间。抬高到至少 32 让 TCP 阶段快约 4 倍。
    let tcp_concurrency = concurrency.max(32);

    let t_tcp = std::time::Instant::now();
    let tcp_results = tokio::task::spawn_blocking(move || {
        subhub_core::tcp_ping_all(&proxies_tcp, tcp_timeout, tcp_concurrency, None)
    })
    .await
    .unwrap_or_default();
    eprintln!(
        "[speedtest][perf] TCP 阶段: {:.1}s ({} 节点, timeout={}ms, conc={})",
        t_tcp.elapsed().as_secs_f64(),
        proxies.len(),
        tcp_timeout,
        tcp_concurrency
    );

    let t_engine = std::time::Instant::now();
    let (engine_http, engine_bw) = run_engine_passes(
        engine_bin,
        proxies,
        timeout_ms,
        concurrency,
        None,
        None,
        None,
    )
    .await;
    eprintln!(
        "[speedtest][perf] engine 阶段: {:.1}s",
        t_engine.elapsed().as_secs_f64()
    );

    (tcp_results, engine_http, engine_bw)
}

/// 执行一轮 HTTP 实测；带宽下载当前关闭。返回值与 `proxies` 同序，
/// 未配置引擎时外层 Option 全部为 None。
pub(crate) async fn run_engine_passes(
    engine_bin: Option<String>,

    proxies: &[Proxy],

    timeout_ms: u64,

    concurrency: usize,

    on_http: Option<Arc<dyn Fn(engine::EngineProgress) + Send + Sync>>,

    on_bw: Option<Arc<dyn Fn(String) + Send + Sync>>,

    cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
) -> (Vec<Option<Option<u64>>>, Vec<Option<Option<f64>>>) {
    // 每个节点只拉起**一个** engine 进程，在同一进程内先做存活延迟、再实测带宽。
    // 重构前两个 pass 各自为每个节点拉一个进程（共 2N 个），且并行执行会让同时
    // 存活的引擎进程翻倍（可达 8，与 MAX_ENGINE_PROCESSES=4 的硬上限声明不符）。
    // 复用进程后：进程数减半、冷启动（单次最长 15s）减半、并发上限真正生效。
    // on_http / on_bw 仍分别在**对应探测项完成**时回调，SSE 分阶段进度语义不变。
    if let Some(bin) = engine_bin {
        // 带宽下载用独立的大超时：默认 speedtest `timeout_ms`(4s) 是给 gstatic
        // 204 这种小存活探测用的，远不够拉完一个测速分片（原 100MB 在 4s 内几乎
        // 必超时）。这里至少给 30s，让 25MB/10MB/4MB 分片在受限节点上也能下完，
        // 产出现实带宽而非静默 `None`。
        let bw_timeout = timeout_ms.max(30_000);

        let probes = engine::probe_all(engine::ProbeTask {
            proxies,
            bin: &bin,
            timeout_ms,
            bandwidth_timeout_ms: bw_timeout,
            concurrency,
            plan: engine::ProbePlan {
                http_latency: true,
                // 带宽下载探测已关闭：用户只需「Google 204 真实连通」即可判定实测，
                // 下载测速分片既慢（30s 超时）又常因节点出口受限而失败。保留 http_latency
                // 即完成「实测」信号采集，测速速度大幅提升。
                bandwidth: false,
                ..Default::default()
            },
            on_http,
            on_bw,
            cancel,
        })
        .await;

        let mut h = Vec::with_capacity(probes.len());
        let mut b = Vec::with_capacity(probes.len());
        for p in probes {
            h.push(p.http_latency);
            b.push(p.bandwidth);
        }

        (h, b)
    } else {
        (vec![None; proxies.len()], vec![None; proxies.len()])
    }
}

/// 判断节点 server 是否为回环/本地/未指定地址字面量。
///
/// 命中（如 127.0.0.53 这类 DNS stub、127.0.0.1、::1、0.0.0.0、localhost、
/// `[::1]`）的节点绕过了真实网络，测速会得到虚假带宽/延迟，写入结果时应跳过。
/// 仅对可静态解析的 IP/主机字面量生效；域名（如 example.com）无法判断则返回 false。
pub(crate) fn is_loopback_server(server: &str) -> bool {
    let s = server.trim().trim_matches(|c| c == '[' || c == ']');
    if s.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match s.parse::<std::net::IpAddr>() {
        Ok(ip) => ip.is_loopback() || ip.is_unspecified(),
        Err(_) => false,
    }
}
