use axum::{
    extract::{ConnectInfo, DefaultBodyLimit, OriginalUri, Request, State},
    http::{header, HeaderValue, StatusCode},
    middleware,
    response::{sse::Sse, IntoResponse, Response},
    routing::{delete, get, patch, post},
    Router,
};

use serde::{Deserialize, Serialize};

use futures::stream;
use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;

use std::net::{IpAddr, SocketAddr};

use std::fs::{File, OpenOptions};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use subhub_core::{ops::*, speedtest::SpeedTestResult, Proxy, Subscription, Transform};

mod api;

mod db;

mod engine;

mod fetch;

mod handlers;

mod speedtest_core;

pub(crate) use api::*;
pub(crate) use fetch::*;
use handlers::detect::*;
use handlers::maintenance::*;
use handlers::nodes::*;
use handlers::settings::*;
use handlers::speedtest::*;
use handlers::subscription::*;
pub(crate) use speedtest_core::*;

/// Poison-tolerant mutex locking.
///
/// `Mutex::lock().unwrap()` turns a single panic while holding the lock into a
/// *permanent* denial of service: every later request that touches the same
/// mutex panics on the `PoisonError`, so one bug (e.g. the old `redact_url`
/// out-of-bounds) kills the whole server until restart. Our guarded state is
/// plain data (Vec/OTP scalars) that stays structurally valid even if a panic
/// interrupted an update, so recovering the inner value is always safe here.
/// Use `lock_ok()` instead of `lock().unwrap()` everywhere in this crate.
trait LockExt<T> {
    fn lock_ok(&self) -> std::sync::MutexGuard<'_, T>;
}

impl<T> LockExt<T> for Mutex<T> {
    fn lock_ok(&self) -> std::sync::MutexGuard<'_, T> {
        self.lock().unwrap_or_else(|poisoned| {
            eprintln!("[subhub] warning: recovered a poisoned mutex (a previous request panicked)");
            poisoned.into_inner()
        })
    }
}

static INSTANCE_LOCK: OnceLock<File> = OnceLock::new();

fn acquire_instance_lock() -> bool {
    let path = std::env::temp_dir().join("subhub-instance.lock");
    let file = match OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
    {
        Ok(file) => file,
        Err(error) => {
            eprintln!("[subhub] 无法创建单实例锁: {error}");
            return false;
        }
    };
    if file.try_lock().is_err() {
        eprintln!("[subhub] 已有 SubHub 实例正在运行");
        return false;
    }
    INSTANCE_LOCK.set(file).is_ok()
}

fn admin_token_matches(provided: &str, expected: &str) -> bool {
    let provided = provided.as_bytes();
    let expected = expected.as_bytes();
    if provided.len() != expected.len() {
        return false;
    }
    provided
        .iter()
        .zip(expected)
        .fold(0u8, |difference, (left, right)| difference | (left ^ right))
        == 0
}

fn authority_host(value: &str) -> Option<String> {
    let value = value.trim();
    if let Some(rest) = value.strip_prefix('[') {
        return rest.split_once(']').map(|(host, _)| host.to_string());
    }
    if value.parse::<IpAddr>().is_ok() {
        return Some(value.to_string());
    }
    let (host, port) = value.rsplit_once(':')?;
    if port.parse::<u16>().is_ok() && !host.is_empty() {
        Some(host.to_string())
    } else {
        None
    }
}

fn safe_api_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host.parse::<IpAddr>().is_ok()
}

/// Compare the `Origin` authority with the request `Host` authority.
///
/// Same-origin means scheme + host + port. We cannot verify the scheme here
/// (the server may sit behind a reverse proxy), but the authority must match
/// byte-for-byte after case folding: comparing only the hostname would accept
/// `Origin: http://127.0.0.1:9999` for a request on port 3005.
fn same_origin_authority(origin: &str, host_header: &str) -> bool {
    let Some(authority) = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
    else {
        return false;
    };
    if authority.is_empty() || authority.contains(&['/', '?', '#', '@'][..]) {
        return false;
    }
    authority.eq_ignore_ascii_case(host_header.trim())
}

async fn admin_auth(
    State(token): State<Option<String>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
    next: middleware::Next,
) -> Response {
    let path = request.uri().path();
    if path == "/api/health" || !path.starts_with("/api/") {
        return next.run(request).await;
    }
    let host_header = request
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    let Some(host_header) = host_header else {
        return (StatusCode::FORBIDDEN, "拒绝缺少 Host 的管理请求").into_response();
    };
    if !authority_host(host_header).is_some_and(|host| safe_api_host(&host)) {
        return (StatusCode::FORBIDDEN, "拒绝非本机 Host 的管理请求").into_response();
    }
    if request
        .headers()
        .get("x-subhub-request")
        .and_then(|value| value.to_str().ok())
        != Some("1")
    {
        return (StatusCode::FORBIDDEN, "管理请求缺少 X-SubHub-Request: 1").into_response();
    }
    if request
        .headers()
        .get("sec-fetch-site")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("cross-site"))
        || request
            .headers()
            .get(header::ORIGIN)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|origin| !same_origin_authority(origin, host_header))
    {
        return (StatusCode::FORBIDDEN, "拒绝跨站管理请求").into_response();
    }
    if peer.ip().is_loopback() {
        return next.run(request).await;
    }
    let Some(expected) = token.filter(|token| !token.trim().is_empty()) else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "远程管理未启用：请在本机设置 SUBHUB_ADMIN_TOKEN",
        )
            .into_response();
    };
    let authorized = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .is_some_and(|provided| admin_token_matches(provided, &expected));
    if !authorized {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"))],
            "远程管理需要有效令牌",
        )
            .into_response();
    }
    next.run(request).await
}

pub type Store = Arc<Mutex<Vec<Subscription>>>;

/// Blocking entry point for embedding the server (e.g. inside the Tauri app).
/// Spins up a tokio runtime and serves until the process exits.
pub fn run_blocking() -> bool {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(run_server())
}

/// `/sub` 缓存条目：只缓存最近一个成功请求，键覆盖所有会影响输出的参数。
pub struct SubCacheEntry {
    pub(crate) version: u64,
    pub(crate) query: SubQuery,
    pub(crate) top_n: Option<u64>,
    /// `Bytes` 让缓存命中的 clone 只增加引用计数；旧的 `String` 每次命中
    /// 都要把整份订阅文本（本地数据约 200KB）复制一遍。
    pub(crate) content: axum::body::Bytes,
    pub(crate) content_type: &'static str,
}

/// 节点列表缓存条目：WebUI 会反复拉同一页，命中时省掉整库扫描、排序
/// 以及 JSON 序列化；`body` 就是最终响应的字节。
pub struct ListCacheEntry {
    pub(crate) version: u64,
    pub(crate) query: ListQuery,
    /// 最终响应字节；`Bytes` 让命中缓存时的 clone 只增加引用计数，不再
    /// 复制整页 JSON（本地数据约 64KB）。
    pub(crate) body: axum::body::Bytes,
}

/// 每个节点在筛选/搜索时反复用到的派生字段。地区识别要对每个节点扫一遍
/// 名称和服务器；关键词搜索还要对两者做小写化。按数据版本缓存一份，
/// 同一批数据上的多次搜索/地区筛选就不必重复计算和分配。
pub(crate) struct NodeMeta {
    pub(crate) region: String,
    pub(crate) region_lower: String,
    pub(crate) name_lower: String,
    pub(crate) server_lower: String,
}

pub(crate) struct NodeIndex {
    pub(crate) version: u64,
    /// 与 store 的订阅/节点顺序一一对应。
    pub(crate) nodes: Vec<Vec<NodeMeta>>,
}

/// 每个进程生成一次 ETag 盐；时间 + 进程号足够避免重启后旧标签命中。
fn new_etag_epoch() -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    (nanos as u64) ^ ((nanos >> 64) as u64).rotate_left(17) ^ u64::from(std::process::id())
}

#[derive(Clone)]

pub struct AppState {
    pub store: Store,

    /// 内存数据的单调版本号：任何写库动作都会 +1。只读接口的缓存用它判断
    /// 是否可以复用上一次结果；没有版本号时只能靠 TTL，改了数据还会返回旧值。
    pub data_version: Arc<AtomicU64>,

    /// 进程级 ETag 盐：重启后必须换标签，否则版本号从 0 重新开始，旧进程
    /// 发出的 ETag 可能和新进程的第一个响应撞上，客户端会收到没有正文的 304。
    pub etag_epoch: u64,

    /// `/sub` 最近一次成功构建的结果。订阅客户端通常反复拉同一个 URL，
    /// 命中时直接返回文本，省掉整库去重、地区修正和 YAML 序列化。
    pub sub_cache: Arc<Mutex<Option<SubCacheEntry>>>,

    /// `/api/dashboard` 最近一次汇总结果，同样按 `data_version` 失效。
    pub dashboard_cache: Arc<Mutex<Option<(u64, DashboardResp)>>>,

    /// `/api/proxies` 最近一次分页结果，按 `data_version` + 查询参数失效。
    pub list_cache: Arc<Mutex<Option<ListCacheEntry>>>,

    /// 节点派生字段（地区、小写名称/服务器）按 `data_version` 缓存。
    pub(crate) node_index: Arc<Mutex<Option<Arc<NodeIndex>>>>,

    /// rolling history of dashboard snapshots (trend charts)
    pub history: Arc<Mutex<VecDeque<TrendPoint>>>,

    /// optional durable store (SQLite); `None` = in-memory only (no persistence)
    pub db: Option<db::Db>,

    /// master switch: when false, no upstream proxy is used for fetching or
    /// refreshing subscriptions, even if a subscription stores a `fetch_proxy`.
    pub use_proxy: Arc<Mutex<bool>>,

    /// auto-refresh interval (seconds) for remote subscriptions. 0 = disabled.
    /// Runtime-configurable via /api/settings and persisted to the meta table,
    /// so it can change without restarting the server.
    pub auto_refresh_sec: Arc<Mutex<u64>>,

    /// independent node-health re-test interval (seconds). 0 = disabled. Unlike
    /// `auto_refresh_sec` (which re-fetches subscription *content* and only tests
    /// brand-new nodes), this scheduler periodically re-probes the connectivity /
    /// latency of EVERY node so previously-tested nodes get their availability
    /// refreshed on a timer. Runtime-configurable + persisted like the above.
    pub node_health_check_sec: Arc<Mutex<u64>>,

    /// default upstream proxy used to prefill the "pull proxy" box and as a
    /// fallback when adding a subscription without an explicit proxy. Persisted
    /// to the `meta` table so it survives restarts (single source of truth,
    /// replacing the old browser-local "remember" checkbox).
    pub default_fetch_proxy: Arc<Mutex<Option<String>>>,

    /// when exporting a "top-N" subscription, only the N highest-scoring nodes
    /// are kept (0 = all nodes). Runtime-configurable via /api/settings and
    /// persisted to the meta table.
    pub top_n: Arc<Mutex<u64>>,

    /// external speed-test engine (mihomo / sing-box compatible) for real proxy
    /// latency + bandwidth. Configured via the UI (/api/settings) and persisted
    /// to the meta table, falling back to the SUBHUB_ENGINE_BIN env var.
    pub engine_bin: Arc<Mutex<Option<String>>>,

    /// Auto-remove a node once it has been found unavailable for this many
    /// consecutive speed tests (0 = disabled, keep everything). Persisted to
    /// the `meta` table so it survives restarts and applies to every test path
    /// (manual speedtest, post-add test, refresh, scheduler).
    pub remove_after_fails: Arc<Mutex<u64>>,

    /// 连续多少天「没有任何可用节点」则自动删除该订阅（0 = 禁用）。
    /// 通过 /api/settings 配置并持久化到 meta 表；手动 `POST /api/subscriptions/prune`
    /// 与定时调度器均会据此阈值清理长期不可用的订阅。
    pub remove_sub_after_days: Arc<Mutex<u64>>,

    /// 服务器监听地址（默认 0.0.0.0，允许局域网 / 公网其他设备访问 /sub 订阅）。
    /// 可用环境变量 `SUBHUB_BIND` 覆盖（如设为 127.0.0.1 仅本机）。
    pub bind_addr: Arc<Mutex<String>>,

    /// 生成订阅网址时使用的「外部可达主机」（如 192.168.10.111）。为空时 WebUI
    /// 回退到本机探测到的局域网 IP 或 localhost。让其他设备能用局域网 / 公网地址拉取。
    pub external_host: Arc<Mutex<Option<String>>>,

    /// GitHub 用户名（用于上传 Gist 远程订阅，持久化；token 不通过 get_settings 明文返回）。
    pub github_user: Arc<Mutex<Option<String>>>,

    /// GitHub personal access token（持久化；get_settings 只回传「是否已配置」）。
    pub github_token: Arc<Mutex<Option<String>>>,

    /// 已上传 Gist 的 id（持久化）。再次上传时更新同一 Gist（类似 sub-store 行为），
    /// 远程设备拿到的是稳定不变的拉取地址。
    pub gist_id: Arc<Mutex<Option<String>>>,

    /// 串行化 Gist 上传，避免并发上传创建出多个孤儿 Gist / 让稳定地址漂移。
    /// 用 tokio Mutex 是因为 gist_upload 在持有该锁期间会 await 网络请求
    /// （std MutexGuard 非 Send，跨 await 会导致 axum Handler 不满足）。
    pub gist_lock: Arc<tokio::sync::Mutex<()>>,

    /// 启动时探测到的本机局域网 IP（只读，供 WebUI 预填外部访问地址）。
    pub lan_ip: Option<String>,

    /// 串行化“取内存快照 + 写入 SQLite”整个动作，避免旧快照最后覆盖新快照。
    /// 锁顺序固定为 persist_lock → store，禁止反向持有。
    pub persist_lock: Arc<Mutex<()>>,
}

/// Resolve the external-engine binary path. `None` disables the engine (basic
/// TCP latency + throughput estimate only). The UI-persisted setting wins; the
/// env var `SUBHUB_ENGINE_BIN` is seeded at startup as a fallback.
fn engine_bin_of(state: &AppState) -> Option<String> {
    state
        .engine_bin
        .lock_ok()
        .clone()
        .filter(|v| !v.trim().is_empty())
}

/// 探测本机用于访问公网 / 局域网的出口 IP（供 WebUI 预填「外部访问地址」）。
/// 通过 UDP 连接一个公网地址并读取本地侧地址——UDP connect 不会真正发包，
/// 仅由系统选择默认出口网卡，因此瞬时且无网络开销。多网卡环境返回默认路由网卡 IP。
fn detect_lan_ip() -> Option<String> {
    use std::net::UdpSocket;
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    let addr = sock.local_addr().ok()?;
    let ip = addr.ip().to_string();
    // 排除回环与未分配地址
    if ip == "0.0.0.0" || ip.starts_with("127.") {
        None
    } else {
        Some(ip)
    }
}

/// 自动刷新 / 健康检查的最小非零间隔（秒）。API 或环境变量误设 1 秒会让
/// 后台循环持续打满网络与 CPU；0 仍表示关闭。
pub(crate) const MIN_SCHEDULER_SEC: u64 = 60;

pub(crate) fn clamp_schedule(sec: u64) -> u64 {
    if sec == 0 {
        0
    } else {
        sec.max(MIN_SCHEDULER_SEC)
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Build an HTTP client, optionally routed through an upstream proxy used to
fn speedtest_lock() -> &'static Arc<tokio::sync::Mutex<()>> {
    static LOCK: std::sync::OnceLock<Arc<tokio::sync::Mutex<()>>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| Arc::new(tokio::sync::Mutex::new(())))
}

async fn run_and_persist_speedtest_locked(
    state: &AppState,
    proxies: &[Proxy],
    timeout_ms: u64,
    concurrency: usize,
    scope: Option<&std::collections::HashSet<String>>,
) -> usize {
    let engine_bin = engine_bin_of(state);
    let engine_configured = engine_bin.is_some();
    let (tcp, http, bandwidth) =
        run_speedtest_core(proxies, timeout_ms, concurrency, engine_bin).await;
    persist_results_with_mode(
        state,
        proxies,
        &tcp,
        &http,
        &bandwidth,
        PersistOptions {
            mode: PersistMode::Full,
            engine_configured,
            scope,
        },
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PersistMode {
    Full,
    TcpOnly,
}

/// 测速回写选项。把 `mode` / `engine_configured` / `scope` 收成一个结构，
/// 避免回写函数参数过多，也防止调用方把 scope 与 mode 传错位置。
#[derive(Clone, Copy)]
struct PersistOptions<'a> {
    mode: PersistMode,
    engine_configured: bool,
    scope: Option<&'a std::collections::HashSet<String>>,
}

/// 按 fingerprint 回写测速结果并更新 `last_tested_at`，供测试与默认完整测速使用。
#[cfg(test)]
fn persist_results(
    state: &AppState,

    proxies: &[Proxy],

    tcp: &[SpeedTestResult],

    http: &[Option<Option<u64>>],

    bw: &[Option<Option<f64>>],
) -> usize {
    let engine_configured = engine_bin_of(state).is_some();
    persist_results_with_mode(
        state,
        proxies,
        tcp,
        http,
        bw,
        PersistOptions {
            mode: PersistMode::Full,
            engine_configured,
            scope: None,
        },
    )
}

fn persist_results_with_mode(
    state: &AppState,

    proxies: &[Proxy],

    tcp: &[SpeedTestResult],

    http: &[Option<Option<u64>>],

    bw: &[Option<Option<f64>>],

    options: PersistOptions<'_>,
) -> usize {
    let PersistOptions {
        mode,
        engine_configured,
        scope,
    } = options;
    let now = now_ms();

    let fp_to_idx: std::collections::HashMap<String, usize> = proxies
        .iter()
        .enumerate()
        .map(|(i, p)| (p.fingerprint(), i))
        .collect();

    // 可用性判定（对齐 clash-verge）：逐节点以引擎结果 h.is_some() 为权威——
    // 只要该节点本轮确实跑了引擎探测（HTTP 或带宽任一有结果），TCP 能连端口
    // 但代理隧道不通的节点会被正确判红（如 35.187.156.27:443 这类 Google 443
    // 端口）。仅当该节点本轮完全没跑引擎（全局未配置引擎，或自身不可导出被
    // 引擎跳过）时，才回退裸 TCP，避免「引擎未配置」场景下把节点全判红。

    // (latency_ms, tcp_available, engine_http_ms, download_speed_bps, bandwidth_measured, ran_engine)
    // ran_engine = 本轮引擎是否确实尝试过该节点（http/bw 外层为 Some）。仅当尝试过才以
    // 引擎结论为准；尝试过但探测失败（内层 None）即判不可用，避免回退不稳的裸 TCP 翻转。
    type PersistRow = (
        Option<u64>,
        bool,
        Option<u64>,
        Option<f64>,
        bool,
        bool,
        Option<u64>,
    );

    let mut by_fp: std::collections::HashMap<String, PersistRow> = std::collections::HashMap::new();

    for r in tcp {
        let idx = fp_to_idx.get(&r.fingerprint).copied();

        // http/bw 现在是 `Option<Option<_>>`（来自 run_engine_passes）：
        //   Some(Some(v)) = 引擎跑了且探测成功（v 为值）
        //   Some(None)    = 引擎跑了但探测失败（节点死 / 目标不可达）
        //   None          = 引擎未运行（无引擎二进制 / 节点不可导出被跳过）
        // 外层 Some 即「本轮引擎确实尝试过该节点」信号——旧代码 flatten 会丢弃它，
        // 导致引擎失败节点回退不稳的裸 TCP、可用/不可用反复翻转。此处保留。
        let h_attempted = idx
            .and_then(|i| http.get(i))
            .map(|x| x.is_some())
            .unwrap_or(false);
        let bw_attempted = idx
            .and_then(|i| bw.get(i))
            .map(|x| x.is_some())
            .unwrap_or(false);
        let ran_engine = h_attempted || bw_attempted;
        let h = idx.and_then(|i| http.get(i)).and_then(|x| *x).flatten();
        let lat = h.or(r.tcp_latency_ms);

        // 「实测」信号由「真实代理连通」决定：引擎确认存活——HTTP 访问 Google 204 通过
        // （h.is_some()），或真实带宽下载成功（bw.flatten().is_some()）。不再仅靠带宽下载，
        // 避免节点出口到测速分片目标受限时全部回退成 TCP 假估算（0.0MB/s / 未实测）。
        // 真实带宽只在引擎确实下到分片时存在；带宽探测关闭（仅做 204 连通校验）时为 None，
        // UI 据此显示「实测连通」而非编造的带宽值。
        let http_ok = h.is_some();
        let measured = http_ok
            || idx
                .and_then(|i| bw.get(i))
                .and_then(|x| *x)
                .flatten()
                .is_some();
        let dl = idx.and_then(|i| bw.get(i)).and_then(|x| *x).flatten();

        // Store raw TCP availability + engine HTTP result + 是否跑过引擎，供下方
        // 逐节点判定；最终 `available` 在第二个循环里决定（需要 ran_engine）。
        by_fp.insert(
            r.fingerprint.clone(),
            (
                lat,
                r.available,
                h,
                dl,
                measured,
                ran_engine,
                r.tcp_latency_ms,
            ),
        );
    }

    let threshold = *state.remove_after_fails.lock_ok();

    let mut removed: usize = 0;

    let mut guard = state.store.lock_ok();

    for sub in guard.iter_mut() {
        // 只写回本轮真正测过的订阅。单订阅测速 / 定时健康检查只拿一份子集
        // 快照，若仍按 fingerprint 全库匹配，会把同指纹节点在未选中的订阅
        // （包括用户已停用的订阅）里一并改写，甚至触发 remove_after_fails
        // 误删。`None` 表示全库测速，保持原有全局回写语义。
        if scope.is_some_and(|ids| !ids.contains(&sub.id)) {
            continue;
        }
        for p in sub.proxies.iter_mut() {
            if let Some((lat, tcp_avail, h, dl, measured, ran_engine, tcp_ms)) =
                by_fp.get(&p.fingerprint())
            {
                // 回环/本地节点（如 127.0.0.53）走本地回环会得到虚假带宽/延迟，
                // 直接跳过所有测速结果，标记为「未测」以免污染健康度与速度列。
                if is_loopback_server(&p.server) {
                    p.available = None;
                    p.latency_ms = None;
                    p.tcp_latency_ms = None;
                    p.http_latency_ms = None;
                    p.download_speed_bps = None;
                    p.bandwidth_measured = false;
                    continue;
                }

                // 逐节点可用性：以「真实代理连通」为唯一标准 —— 引擎确认能访问 Google 204。
                // 配置了引擎时必须 HTTP 实测通过（ran_engine && h.is_some()）才算可用，TCP 不再兜底：
                // TCP 能连上端口但 204 不通，说明代理隧道并没打通，这类节点在 clash 里同样连不上，
                // 若仍用 TCP 兜底标成「可用」，就会出现误导性的「可用·未实测」（曾经的
                // 🇺🇸美国-电信|5倍 即属此例）。引擎未覆盖的节点（不可导出被跳过）同样算不可用 ——
                // 无法验证代理连通，就不该标可用。
                // 未配置引擎时 TCP 是唯一能拿到的信号，退化为 TCP 可达即可用。
                // 关键：`ran_engine == false` 表示本轮**没有跑引擎**——即来自
                // `run_health_check_core` 的 TCP-only 定时健康检查（它只做裸
                // TCP ping，engine HTTP 结果整组传 None）。此时绝不能沿用
                // 「以引擎结论为准」的判定：h 恒为 None，会把**每一个**节点
                // 都判成不可用，一轮后台健康检查就清空整个面板的可用节点，
                // 同时把已测得的 http_latency_ms 抹成 None。
                // 用户实测可复现：手动测速后 41 个节点可用，健康检查跑完后
                // 全库 HTTP 延迟归零、所有订阅显示「无可用节点」。
                // TCP-only 模式（已配置引擎，但本轮只跑了裸 TCP —— 典型来源是
                // `run_health_check_core` 的定时健康检查）：本轮没有引擎结论，
                // 只允许「降级」，不允许把未测节点（None）改成其它状态，也不
                // 累加连续失败计数。否则一轮后台健康检查就会把刚导入、尚未
                // 实测的节点统统一成不可用，并最终触发自动移除。
                if engine_configured && !*ran_engine {
                    // TCP-only pass must not judge QUIC/UDP-only protocols.
                    // Normally run_health_check_core filters them out; keep
                    // this guard for any future TCP-only caller.
                    if p.type_.is_udp_only() {
                        continue;
                    }
                    p.last_tested_at = Some(now);
                    p.tcp_latency_ms = *tcp_ms;
                    match mode {
                        PersistMode::Full => {
                            // 完整测速没跑成引擎：旧绿结论已失效，清为未知。
                            p.available = None;
                            p.latency_ms = None;
                            p.http_latency_ms = None;
                            p.download_speed_bps = None;
                            p.bandwidth_measured = false;
                        }
                        PersistMode::TcpOnly => {
                            if !*tcp_avail {
                                p.available = Some(false);
                                p.latency_ms = None;
                                // 上一轮 HTTP 成功不代表现在还能用；TCP 已
                                // 失败时必须清掉旧 HTTP 延迟，否则界面会出现
                                // 「不可用但仍有 HTTP 延迟」的自相矛盾状态。
                                p.http_latency_ms = None;
                                p.download_speed_bps = None;
                                p.bandwidth_measured = false;
                                p.consecutive_failures = p.consecutive_failures.saturating_add(1);
                            }
                        }
                    }
                    continue;
                }

                // 完整测速：配置引擎时以引擎实测为准（TCP 不兜底），
                // 未配置引擎时 TCP 是唯一信号。
                let avail = if engine_configured {
                    h.is_some()
                } else {
                    *tcp_avail
                };
                p.available = Some(avail);
                p.last_tested_at = Some(now);

                // 判定不可用时清除上一轮残留的延迟/带宽，避免「旧绿数据」
                // 继续误导。TCP / HTTP 延迟是客观测量值，仍如实记录：
                // 用户靠它们区分「完全不可达」与「TCP 通但隧道不通」。
                p.tcp_latency_ms = *tcp_ms;

                // 只有本轮真正跑过引擎才更新 HTTP 延迟，避免无引擎覆盖实测值。
                if *ran_engine {
                    p.http_latency_ms = *h;
                }

                if avail {
                    p.latency_ms = *lat;
                    // 同理：只有跑过引擎才有带宽结论可依据。
                    if *ran_engine {
                        if let Some(b) = dl {
                            p.download_speed_bps = Some(*b);
                        } else {
                            p.download_speed_bps = None;
                        }
                        p.bandwidth_measured = *measured;
                    }
                    // Consecutive-failure tracking for auto-remove: any
                    // success resets the run.
                    p.consecutive_failures = 0;
                } else {
                    p.latency_ms = None;
                    p.download_speed_bps = None;
                    p.bandwidth_measured = false;
                    p.consecutive_failures = p.consecutive_failures.saturating_add(1);
                }
            }
        }

        // Auto-remove nodes that have now failed `threshold` times in a row.
        // Disabled when threshold == 0. We keep nodes that are untested
        // (`available != Some(false)`) so a node simply never tested is safe.
        if threshold > 0 {
            let before = sub.proxies.len();
            sub.proxies.retain(|p| {
                !(p.available == Some(false) && u64::from(p.consecutive_failures) >= threshold)
            });
            removed += before - sub.proxies.len();
        }
        sub.health.recompute(&sub.proxies);

        // 维护「最后有可用节点」时间戳：只要有任一节点当前可用，即刷新该时间。
        // 供「连续 N 天无可用节点则删除订阅」判断订阅已持续不可用多久。保留旧值
        // 直到重新测出可用节点，避免未测速 / 刷新拉到一群未测节点就被误判为「现在无可用」。
        if sub.proxies.iter().any(|p| p.available == Some(true)) {
            sub.health.last_healthy_at = Some(now);
        }
    }

    removed
}

/// Snapshot the whole in-memory store into the durable DB (if configured).
/// No-op when persistence is disabled. Safe to call after any mutation so the
/// user never loses subscriptions / speed-test results on restart.
fn persist_all(state: &AppState) -> Result<(), String> {
    // 即使没有配置 DB，任何写操作也都应让只读缓存失效。
    state.data_version.fetch_add(1, Ordering::Release);
    let Some(db) = &state.db else {
        return Ok(());
    };
    // 必须先拿持久化锁再取快照：否则旧快照可能在新快照写入后才落盘，
    // 重启后恢复出已删除或已过期的数据。
    let _persist_guard = state.persist_lock.lock_ok();
    let rows: Vec<(String, String)> = {
        let subs = state.store.lock_ok();

        subs.iter()
            .map(|sub| {
                serde_json::to_string(sub)
                    .map(|data| (sub.id.clone(), data))
                    .map_err(|error| format!("序列化订阅 {} 失败: {error}", sub.id))
            })
            .collect::<Result<_, _>>()?
    };

    db.save_rows(&rows)
}

fn persist_background(state: &AppState) {
    if let Err(error) = persist_all(state) {
        eprintln!("[db] 后台保存失败: {error}");
    }
}

fn persist_or_500(state: &AppState) -> Result<(), (StatusCode, String)> {
    persist_all(state).map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("保存数据失败，请勿关闭程序并重试: {error}"),
        )
    })
}

/// Periodic node-health re-test (the "节点健康定时重测" scheduler). Unlike a
/// full speedtest it runs the engine-free TCP ping only (latency +
/// reachability), which is the core health signal and stays bounded by
/// `tcp_ping_all`'s internal worker queue — a large node set is tested as a
/// controlled stream rather than all sockets at once. The external engine
/// (real HTTP latency / bandwidth) is intentionally skipped here so the
/// background loop stays light instead of spawning one engine process per node.
/// The `remove_after_fails` threshold still applies, so nodes that fail N
/// consecutive checks get pruned by this path too.
/// Filter the nodes a TCP-only health check is allowed to judge.
/// QUIC/UDP-only proxies are excluded; their verdict must come from a real
/// engine pass, otherwise every healthy Hysteria2/TUIC node flips to down.
fn tcp_probe_targets(proxies: &[Proxy]) -> Vec<Proxy> {
    proxies
        .iter()
        .filter(|p| !p.type_.is_udp_only())
        .cloned()
        .collect()
}

async fn run_health_check_core(
    state: &AppState,
    proxies: Arc<Vec<Proxy>>,
    timeout_ms: u64,
    concurrency: usize,
    scope: &std::collections::HashSet<String>,
) -> usize {
    if proxies.is_empty() {
        return 0;
    }
    let engine_configured = engine_bin_of(state).is_some();
    // Hysteria2 / TUIC / WireGuard carry the proxy over QUIC/UDP. A TCP
    // connect to the server port says nothing about them; probing them here
    // would mark every healthy UDP-only node unavailable. Leave their last
    // engine verdict untouched; the full speedtest is the only valid judge.
    let tcp_proxies = tcp_probe_targets(&proxies);
    let skipped_udp = proxies.len().saturating_sub(tcp_proxies.len());
    if skipped_udp > 0 {
        eprintln!("[health] skip {skipped_udp} UDP-only node(s): TCP probe cannot judge them");
    }
    // 调用方交来的是已经克隆好的一份快照，这里只克隆 `Arc`；旧写法在
    // `proxies.to_vec()` 上又深拷贝了一遍全部节点（几千个 Proxy、每个约
    // 15 个可选字符串），而这份拷贝除了送进 `spawn_blocking` 没有别的用途。
    let tcp_results = tokio::task::spawn_blocking(move || {
        subhub_core::tcp_ping_all(&tcp_proxies, timeout_ms, concurrency, None)
    })
    .await
    .unwrap_or_default();
    // TCP-only: no engine HTTP latency / bandwidth to fold in.
    let none_u64: Vec<Option<Option<u64>>> = vec![None; proxies.len()];
    let none_f64: Vec<Option<Option<f64>>> = vec![None; proxies.len()];
    persist_results_with_mode(
        state,
        &proxies,
        &tcp_results,
        &none_u64,
        &none_f64,
        PersistOptions {
            mode: PersistMode::TcpOnly,
            engine_configured,
            scope: Some(scope),
        },
    )
}

/// Build a subscription summary (recomputing derived health from proxies).
fn sub_to_summary(s: &Subscription) -> SubSummary {
    let mut h = s.health.clone();

    h.recompute(&s.proxies);

    // safe division (also guards against `healthy * 100` overflow on huge

    // node counts by promoting to u64 before the multiply).

    let health_pct = (h.healthy_node_count as u64)
        .checked_mul(100)
        .and_then(|n| n.checked_div(h.node_count as u64))
        .map(|v| v as u8);

    SubSummary {
        id: s.id.clone(),

        name: s.name.clone(),

        source: s.source.clone(),

        source_type: h.source_type.clone(),

        enabled: h.enabled,

        count: h.node_count,

        healthy: h.healthy_node_count,

        unknown: h.unknown_node_count,

        health_pct,

        avg_latency_ms: h.avg_latency_ms,

        best_latency_ms: h.best_latency_ms,

        status: h.status().to_string(),

        last_checked_at: h.last_checked_at,

        last_updated_at: h.last_updated_at,

        last_error: h.last_error.clone(),

        upload: h.upload,

        download: h.download,

        total: h.total,

        expire: h.expire,
    }
}

#[derive(Serialize, Clone)]

pub struct DashboardResp {
    pub total: usize,

    pub by_type: HashMap<String, usize>,

    pub by_region: HashMap<String, usize>,

    pub subscriptions: usize,

    pub available: usize,

    pub unavailable: usize,

    pub untested: usize,

    pub avg_latency_ms: Option<u64>,

    pub best_latency_ms: Option<u64>,

    /// 平均带宽（bps）；仅统计已测速且有带宽数据的节点。未配置测速引擎时
    /// 该值为 TCP 吞吐估算，并非真实代理带宽。
    pub avg_bandwidth_bps: Option<f64>,

    /// 最佳（最大）带宽（bps），取所有已测速节点中的最大值。
    pub best_bandwidth_bps: Option<f64>,

    /// 平均 HTTP 延迟（ms）：仅统计经代理实测到 Google 204 的节点
    /// （`http_latency_ms` 有值），未实测节点不计入。
    pub avg_http_latency_ms: Option<u64>,

    /// 最佳（最小）HTTP 延迟（ms），取实测连通节点中的最小值。
    pub best_http_latency_ms: Option<u64>,

    pub per_sub: Vec<SubSummary>,
}

// ----------------------- helpers -----------------------

fn flatten_dedup(subs: &[Subscription], only: Option<&[String]>) -> Vec<Proxy> {
    flatten_dedup_refs(subs, only)
        .into_iter()
        .cloned()
        .collect()
}

/// 导出专用：先按指纹去重，再只克隆真正能导出的节点（`is_usable`）。
///
/// `flatten_dedup` 会把整库几千个节点全部深拷贝，而 `export_str` 随后又会
/// 用 `export_filter` 丢掉缺字段 / 已判死的节点。实测库里 6513 个原始节点只有
/// 约 200 个能导出，先克隆再过滤等于白拷贝 6000 多个 `Proxy`（每个十几个
/// 可选字符串）。导出语义不变，因为最终产物本来就只包含 `is_usable` 的节点。
pub(crate) fn flatten_dedup_export(subs: &[Subscription], only: Option<&[String]>) -> Vec<Proxy> {
    flatten_dedup_refs(subs, only)
        .into_iter()
        .filter(|p| p.is_usable())
        .cloned()
        .collect()
}

/// [`flatten_dedup`] 的借用版：只读遍历（仪表盘汇总、地区分布）不必为每个节点
/// 做一次深拷贝——一次轮询就是几千个 `Proxy`、每个约 15 个可选字符串。
fn flatten_dedup_refs<'a>(subs: &'a [Subscription], only: Option<&[String]>) -> Vec<&'a Proxy> {
    let mut collected: Vec<&Proxy> = Vec::new();

    for s in subs {
        if let Some(ids) = only {
            if !ids.contains(&s.id) {
                continue;
            }
        }

        collected.extend(s.proxies.iter());
    }

    subhub_core::merge_refs(&collected)
}

/// Apply the `mode` test-scope filter from the WebUI's "仅测未测 / 仅失败"
/// selector. `all` / `""` / unknown values return the list unchanged.
fn apply_mode(proxies: Vec<Proxy>, mode: &str) -> Vec<Proxy> {
    let mut out = proxies;
    match mode {
        // 以「确实没有延迟数据」判定未测过，而非「没打过时间戳」：
        // 节点可能已被测速流程跑过（last_tested_at 有值）却因 TCP 超时 /
        // 未跑引擎而 tcp/http 全是空（UI 上即 "— —"）。这类节点对用户而言
        // 仍是未测，必须被「仅未测过」纳入，否则会出现「看着没数据却测不到」的困惑。
        "untested" => out.retain(|p| p.tcp_latency_ms.is_none() && p.http_latency_ms.is_none()),
        "failed" => out.retain(|p| p.available == Some(false)),
        _ => {}
    }
    out
}

/// Parse the `desc` query parameter. The HTTP API documents `desc=1`; the
/// WebUI sends `desc=true`. Both mean descending.
pub(crate) fn parse_desc(v: &Option<String>) -> bool {
    v.as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .is_some_and(|s| s == "1" || s == "true" || s == "yes")
}

/// Resolve the effective Top-N from an explicit request parameter and the
/// global setting.
///
/// A present parameter always wins, including `0` (= no limit, "all nodes");
/// only an absent parameter falls back to the global setting. Callers that
/// documented `top_n=0` as an override depend on this distinction.
pub(crate) fn resolve_top_n(param: Option<u64>, global: u64) -> Option<u64> {
    match param {
        Some(0) => None,
        Some(n) => Some(n),
        None => (global > 0).then_some(global),
    }
}

/// Resolve the persisted bind address into a `SocketAddr`.
///
/// The setting stores an IP literal without a port (validated on save); the
/// port always comes from `SUBHUB_PORT`. Splitting it this way also fixes IPv6:
/// the old `format!("{bind}:{port}")` approach produced `::1:3005`, which is not
/// a valid `SocketAddr` (and silently degraded to 0.0.0.0).
pub(crate) fn resolve_bind_addr(bind: &str, port: u16) -> Result<SocketAddr, String> {
    let value = bind.trim();
    let ip: IpAddr = value.parse().map_err(|_| {
        format!("bind_addr 不是合法的 IP 字面量（不能带端口或协议前缀）：{value:?}")
    })?;
    Ok(SocketAddr::new(ip, port))
}

fn sub_name_from_url(url: &str) -> String {
    let u = url.trim();
    // 优先走 URL 解析：手工按 `//`、`/`、`:` 切分会被 userinfo（user:pass@host）
    // 和 IPv6 字面量（[::1]:3005）带偏，得到 "user" / "[" 这类无意义默认名。
    if let Ok(parsed) = reqwest::Url::parse(u) {
        if let Some(host) = parsed.host_str().filter(|host| !host.is_empty()) {
            return host.to_string();
        }
    }
    // 解析失败时保留旧的宽松回退（例如没有 scheme 的裸主机）。
    let host = u
        .split("//")
        .nth(1)
        .and_then(|s| s.split('/').next())
        .unwrap_or(u);

    let host = host.split(':').next().unwrap_or(host);

    if host.is_empty() {
        "订阅".to_string()
    } else {
        host.to_string()
    }
}

/// Build a `Transform` from the direct-pull URL query params. Supports the most
/// common operators so a shareable subscription link can encode its own
/// pipeline: name/region/type include-filters, sort, and regex rename.
fn transform_from_sub_query(q: &SubQuery) -> Option<Transform> {
    let mut filters: Vec<FilterRule> = Vec::new();

    if let Some(v) = &q.q {
        if !v.trim().is_empty() {
            filters.push(FilterRule {
                field: "name".into(),

                mode: "include".into(),

                match_: "contains".into(),

                value: v.clone(),
            });
        }
    }

    if let Some(v) = &q.region {
        if !v.trim().is_empty() {
            filters.push(FilterRule {
                field: "region".into(),

                mode: "include".into(),

                match_: "contains".into(),

                value: v.clone(),
            });
        }
    }

    if let Some(v) = &q.r#type {
        if !v.trim().is_empty() {
            filters.push(FilterRule {
                field: "type".into(),

                mode: "include".into(),

                match_: "exact".into(),

                value: v.clone(),
            });
        }
    }

    let sort = q.sort.as_ref().filter(|s| !s.is_empty()).map(|k| SortBy {
        key: k.clone(),

        desc: matches!(q.desc.as_deref(), Some("1") | Some("true")),
    });

    let rename = match (&q.rename_pat, &q.rename_rep) {
        (Some(p), Some(r)) if !p.is_empty() => Some(RenameRule {
            pattern: p.clone(),

            replacement: r.clone(),
        }),

        _ => None,
    };

    // 数值质量阈值：min_bw（带宽下限，bps）/ max_lat（延迟上限，ms）。解析失败的
    // 值视为「未设置」，不影响其余筛选。
    let min_bandwidth_bps = q.min_bw.as_ref().and_then(|s| s.parse::<u64>().ok());
    let max_latency_ms = q.max_lat.as_ref().and_then(|s| s.parse::<u64>().ok());

    if filters.is_empty()
        && sort.is_none()
        && rename.is_none()
        && min_bandwidth_bps.is_none()
        && max_latency_ms.is_none()
    {
        None
    } else {
        Some(Transform {
            filters,

            sort,

            rename,

            min_bandwidth_bps,

            max_latency_ms,
        })
    }
}

// ----------------------- handlers -----------------------

/// Request for the single-node raw YAML endpoint: resolve one node by its
/// stable `fingerprint` and return the exact clash-meta YAML SubHub feeds to the
/// speed-test engine (and therefore exports). Lets the user copy the precise
/// config into another client (e.g. clash-verge-rev) to 1:1 verify whether a
/// "SubHub can use it but client X cannot" divergence is a config/version
/// difference on the client side.
#[derive(Deserialize)]
struct SingleFp {
    fp: String,
}

/// Request to delete a single node from a subscription. `fingerprint` is the
/// stable per-node identity produced by `Proxy::fingerprint` (surfaced by
/// `GET /api/proxies` as the `fingerprint` field), so renaming a node never
/// breaks the match.
#[derive(Deserialize)]
struct DeleteProxyReq {
    sub_id: String,
    fingerprint: String,
}

#[derive(Deserialize)]
pub struct TopNQuery {
    /// optional override of the configured top-N export size (0 = all nodes)
    pub n: Option<u64>,
}

/// 上传 / 更新订阅到 GitHub Gist，供远程设备拉取（类似 sub-store 的 Gist 同步）。
/// 首次创建 Gist，之后复用 `state.gist_id` 更新同一 Gist，远程拉取地址保持稳定。
#[derive(Deserialize)]
struct GistUploadReq {
    // 与 SubQuery 同款的订阅生成参数
    format: Option<String>,
    sub: Option<String>,
    sort: Option<String>,
    desc: Option<String>,
    rename_pat: Option<String>,
    rename_rep: Option<String>,
    q: Option<String>,
    region: Option<String>,
    r#type: Option<String>,
    top_n: Option<String>,
    min_bw: Option<String>,
    max_lat: Option<String>,
    // 可选凭据覆盖（缺省时回退到「设置」页持久化的值）
    github_user: Option<String>,
    github_token: Option<String>,
}

#[derive(Serialize)]
struct GistUploadResp {
    ok: bool,
    /// 远程设备直接拉取的原始地址（始终取最新版本）
    url: String,
    gist_id: String,
    html_url: String,
}

// ----------------------- static WebUI hosting -----------------------

/// WebUI 磁盘副本位置。优先级：`SUBHUB_WEBUI_DIR` → 源码目录 → exe 同级
/// `webui/`（含 Tauri 资源目录布局）。开发时命中源码目录，改前端重启即生效；
/// 发行版脱离源码时返回 `None`，由内嵌副本兜底。
fn webui_dir() -> Option<&'static PathBuf> {
    static DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        if let Ok(p) = std::env::var("SUBHUB_WEBUI_DIR") {
            let p = PathBuf::from(p);
            if p.is_dir() {
                return Some(p);
            }
        }
        let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../webui");
        if source.is_dir() {
            return Some(source);
        }
        if let Ok(exe) = std::env::current_exe() {
            let dir = exe.parent().unwrap_or_else(|| std::path::Path::new("."));
            for cand in [
                dir.join("webui"),
                dir.join("../webui"),
                dir.join("resources/webui"),
                dir.join("_up_/webui"),
            ] {
                if cand.is_dir() {
                    return Some(cand);
                }
            }
        }
        None
    })
    .as_ref()
}

// 内嵌副本保证 exe 分发到没有源码 / 资源目录的机器上时 WebUI 仍可用。
const EMBEDDED_INDEX_HTML: &[u8] = include_bytes!("../../webui/index.html");
const EMBEDDED_APP_JS: &[u8] = include_bytes!("../../webui/app.js");
const EMBEDDED_STYLE_CSS: &[u8] = include_bytes!("../../webui/style.css");

fn asset_content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        _ => "application/octet-stream",
    }
}

fn static_response(path: &str, bytes: Vec<u8>) -> Response {
    let mut resp = bytes.into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(asset_content_type(path)),
    );
    // WebUI 改动后重启即应生效，禁止 webview 缓存旧 app.js/style.css。
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    resp
}

/// 静态资源入口：磁盘优先（开发热更新）→ 内嵌兜底（发行版自包含）。
async fn static_handler(OriginalUri(uri): OriginalUri) -> Response {
    let rel = uri.path().trim_start_matches('/');
    let rel = if rel.is_empty() { "index.html" } else { rel };
    let safe = !rel.contains('\\')
        && !rel.contains(':')
        && !rel
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..");
    if safe {
        if let Some(dir) = webui_dir() {
            if let Ok(bytes) = std::fs::read(dir.join(rel)) {
                return static_response(rel, bytes);
            }
        }
        let embedded: Option<&'static [u8]> = match rel {
            "index.html" => Some(EMBEDDED_INDEX_HTML),
            "app.js" => Some(EMBEDDED_APP_JS),
            "style.css" => Some(EMBEDDED_STYLE_CSS),
            _ => None,
        };
        if let Some(bytes) = embedded {
            return static_response(rel, bytes.to_vec());
        }
    }
    (StatusCode::NOT_FOUND, "not found").into_response()
}

/// Standalone entry: serves the API + static WebUI on http://127.0.0.1:3005.
/// The Tauri app calls this from a background thread so the same UI is
/// available both inside the native window and from any browser.
pub async fn run_server() -> bool {
    if !acquire_instance_lock() {
        return false;
    }
    // Reap orphaned engines only after this process owns the instance lock;
    // a second instance must never kill the first instance's active probes.
    // Run it off the startup path: the sweep shells out to PowerShell twice
    // (CIM process query + temp-dir removal), which can take tens of seconds
    // on a cold machine. Listening must not wait for it, and the instance
    // lock is already held, so no other instance can race the sweep.
    std::thread::Builder::new()
        .name("engine-cleanup".to_string())
        .spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(2));
            crate::engine::cleanup_stale_engine_processes();
        })
        .ok();
    let admin_token = std::env::var("SUBHUB_ADMIN_TOKEN")
        .ok()
        .map(|token| token.trim().to_string())
        .filter(|token| !token.is_empty());

    // Durable store: open SQLite (default data/subhub.db, override with

    // SUBHUB_DB). When it can't be opened we transparently fall back to an

    // in-memory store so the app still runs.

    let mut db = db::Db::open(std::env::var("SUBHUB_DB").ok().map(PathBuf::from));

    let mut initial = match db.as_ref().map(|db| db.try_load_all()).transpose() {
        Ok(Some(subscriptions)) => subscriptions,
        Ok(None) => Vec::new(),
        Err(error) => {
            eprintln!("[db] 启动读取失败，禁用持久化以保护原数据库: {error}");
            db = None;
            Vec::new()
        }
    };

    // Backfill the backup identity for entries persisted before `uid` existed.
    let mut uid_backfilled = false;
    for sub in &mut initial {
        if sub.uid.trim().is_empty() {
            sub.ensure_uid();
            uid_backfilled = true;
        }
    }
    if uid_backfilled {
        if let Some(d) = &db {
            d.save_all(&initial);
        }
    }

    // Rebase the subscription id counter so new ids never collide with

    // entries restored from SQLite.  Extract the numeric suffix from each

    // `sub_NN` id and set the counter to max+1.

    if !initial.is_empty() {
        let max_n = initial
            .iter()
            .filter_map(|s| {
                s.id.strip_prefix("sub_")
                    .and_then(|n| n.parse::<u64>().ok())
            })
            .max()
            .unwrap_or(0);

        subhub_core::rebase_sub_counter(max_n);
    }

    eprintln!(
        "persistence: {}",
        if db.is_some() {
            "SQLite enabled"
        } else {
            "in-memory only"
        }
    );

    // Master proxy switch: default on (preserve prior behaviour). Override with

    // SUBHUB_USE_PROXY=0/false, otherwise fall back to the persisted `meta`

    // value, then to the default (true).

    let use_proxy_default = std::env::var("SUBHUB_USE_PROXY")
        .map(|v| {
            !matches!(
                v.trim().to_lowercase().as_str(),
                "0" | "false" | "off" | "no"
            )
        })
        .unwrap_or(true);

    let use_proxy = db
        .as_ref()
        .and_then(|d| d.meta_get("use_proxy"))
        .map(|v| v == "1" || v == "true")
        .unwrap_or(use_proxy_default);

    // Auto-refresh interval: env `SUBHUB_AUTO_REFRESH_SEC` sets the default;

    // a value persisted in the meta table (set from the UI) overrides it. 0 = disabled.

    let auto_refresh_default = std::env::var("SUBHUB_AUTO_REFRESH_SEC")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .map(clamp_schedule)
        .unwrap_or(0);

    let auto_refresh_sec = db
        .as_ref()
        .and_then(|d| d.meta_get("auto_refresh_sec"))
        .and_then(|v| v.parse::<u64>().ok())
        .map(clamp_schedule)
        .unwrap_or(auto_refresh_default);

    // Node-health re-test interval: env `SUBHUB_HEALTH_CHECK_SEC` sets the
    // default; a value persisted in meta (set from the UI) overrides it.
    // 0 = disabled. Independent of the subscription-content auto-refresh above.
    let node_health_check_default = std::env::var("SUBHUB_HEALTH_CHECK_SEC")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .map(clamp_schedule)
        .unwrap_or(0);

    let node_health_check_sec = db
        .as_ref()
        .and_then(|d| d.meta_get("node_health_check_sec"))
        .and_then(|v| v.parse::<u64>().ok())
        .map(clamp_schedule)
        .unwrap_or(node_health_check_default);

    // Default pull-proxy: server-side source of truth (replaces the old
    // browser-local "remember" checkbox). Env `SUBHUB_DEFAULT_PROXY` seeds it;
    // otherwise the value persisted in the meta table (set from the UI).
    let default_fetch_proxy = db
        .as_ref()
        .and_then(|d| d.meta_get("default_fetch_proxy"))
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            std::env::var("SUBHUB_DEFAULT_PROXY")
                .ok()
                .filter(|v| !v.trim().is_empty())
        });

    // Top-N export size: persisted in meta (set from the UI). Default 50.
    let top_n_default: u64 = 50;
    let top_n = db
        .as_ref()
        .and_then(|d| d.meta_get("top_n"))
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(top_n_default);

    // External engine binary (mihomo / sing-box compatible): the UI setting
    // persisted in meta takes precedence; SUBHUB_ENGINE_BIN env seeds it when
    // no value has been saved through the UI yet.
    let engine_bin_default = db
        .as_ref()
        .and_then(|d| d.meta_get("engine_bin"))
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            std::env::var("SUBHUB_ENGINE_BIN")
                .ok()
                .filter(|v| !v.trim().is_empty())
        });

    // Auto-remove threshold: persisted in meta (set from the UI). 0 = disabled.
    let remove_after_fails_default: u64 = 0;
    let remove_after_fails = db
        .as_ref()
        .and_then(|d| d.meta_get("remove_after_fails"))
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(remove_after_fails_default);

    // 连续 N 天无可用节点则删除订阅：持久化在 meta（来自 UI）。0 = 禁用。
    let remove_sub_after_days_default: u64 = 0;
    let remove_sub_after_days = db
        .as_ref()
        .and_then(|d| d.meta_get("remove_sub_after_days"))
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(remove_sub_after_days_default);

    // 绑定地址：env `SUBHUB_BIND` 设默认值（默认 0.0.0.0 = 允许局域网 / 公网访问）；
    // 持久化在 meta 的值（来自 UI）优先于默认值。
    let bind_addr_default = std::env::var("SUBHUB_BIND")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "0.0.0.0".to_string());
    let bind_addr = db
        .as_ref()
        .and_then(|d| d.meta_get("bind_addr"))
        .filter(|v| !v.trim().is_empty())
        .unwrap_or(bind_addr_default);

    // 外部访问主机（生成订阅网址用）：持久化在 meta，无则空（回退本机 IP）。
    let external_host = db
        .as_ref()
        .and_then(|d| d.meta_get("external_host"))
        .filter(|v| !v.trim().is_empty());

    let github_user = db
        .as_ref()
        .and_then(|d| d.meta_get("github_user"))
        .filter(|v| !v.trim().is_empty());

    let github_token = db
        .as_ref()
        .and_then(|d| d.meta_get("github_token"))
        .filter(|v| !v.trim().is_empty());

    let gist_id = db
        .as_ref()
        .and_then(|d| d.meta_get("gist_id"))
        .filter(|v| !v.trim().is_empty());

    // 探测本机局域网出口 IP（只读，供 WebUI 预填外部访问地址）。
    let lan_ip = detect_lan_ip();

    let state = AppState {
        store: Arc::new(Mutex::new(initial)),

        history: Arc::new(Mutex::new(VecDeque::new())),

        data_version: Arc::new(AtomicU64::new(0)),
        etag_epoch: new_etag_epoch(),
        sub_cache: Arc::new(Mutex::new(None)),
        dashboard_cache: Arc::new(Mutex::new(None)),
        list_cache: Arc::new(Mutex::new(None)),
        node_index: Arc::new(Mutex::new(None)),

        db,

        use_proxy: Arc::new(Mutex::new(use_proxy)),

        auto_refresh_sec: Arc::new(Mutex::new(auto_refresh_sec)),

        node_health_check_sec: Arc::new(Mutex::new(node_health_check_sec)),

        default_fetch_proxy: Arc::new(Mutex::new(default_fetch_proxy)),

        top_n: Arc::new(Mutex::new(top_n)),

        engine_bin: Arc::new(Mutex::new(engine_bin_default)),
        remove_after_fails: Arc::new(Mutex::new(remove_after_fails)),
        remove_sub_after_days: Arc::new(Mutex::new(remove_sub_after_days)),
        bind_addr: Arc::new(Mutex::new(bind_addr)),
        external_host: Arc::new(Mutex::new(external_host)),
        github_user: Arc::new(Mutex::new(github_user)),
        github_token: Arc::new(Mutex::new(github_token)),
        gist_id: Arc::new(Mutex::new(gist_id)),
        gist_lock: Arc::new(tokio::sync::Mutex::new(())),
        lan_ip,
        persist_lock: Arc::new(Mutex::new(())),
    };

    // Auto refresh: periodically re-fetch remote subscriptions and incrementally

    // update them (BestSub-style). The interval is runtime-configurable via

    // /api/settings and persisted to the meta table —no restart needed. When

    // `auto_refresh_sec` is 0 the scheduler idles (re-checked every 30s).

    {
        let st = state.clone();

        tokio::spawn(async move {
            loop {
                let sec = *st.auto_refresh_sec.lock_ok();

                if sec == 0 {
                    tokio::time::sleep(std::time::Duration::from_secs(30)).await;

                    continue;
                }

                tokio::time::sleep(std::time::Duration::from_secs(sec)).await;

                // re-check in case it was disabled (or changed) while we slept

                if *st.auto_refresh_sec.lock_ok() == 0 {
                    continue;
                }

                let ids: Vec<String> = {
                    let g = st.store.lock_ok();

                    g.iter()
                        // 停用的订阅不参与自动刷新（与定时健康检查同一口径）。
                        .filter(|s| s.health.enabled && s.health.source_type == "remote")
                        .map(|s| s.id.clone())
                        .collect()
                };

                for id in ids {
                    // stop early if the user disabled auto-refresh mid-cycle

                    if *st.auto_refresh_sec.lock_ok() == 0 {
                        break;
                    }

                    if do_refresh_one(&st, &id).await.is_some() {
                        persist_background(&st);
                    }
                }

                // 一轮刷新结束后，清理「连续 N 天无可用节点」的订阅（阈值 > 0 时生效）。
                if let Err(error) = prune_dead_subscriptions(&st, now_ms()) {
                    eprintln!("[db] 后台清理后保存失败: {error}");
                }
            }
        });
    }

    // Node-health periodic re-test scheduler: independently of the
    // subscription-content auto-refresh above, this re-probes every node's
    // connectivity/latency on its own interval (`node_health_check_sec`, 0 =
    // disabled) and writes the results back. Concurrency is bounded by
    // `tcp_ping_all`'s internal worker queue (a pool of `concurrency` workers
    // pulling from a shared index), so a big node set is tested in a controlled
    // stream rather than all at once. The `remove_after_fails` threshold still
    // applies, so nodes that fail N consecutive checks get pruned here too.
    {
        let st = state.clone();
        tokio::spawn(async move {
            loop {
                let sec = *st.node_health_check_sec.lock_ok();
                if sec == 0 {
                    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                    continue;
                }
                tokio::time::sleep(std::time::Duration::from_secs(sec)).await;
                // re-check in case it was disabled (or changed) while we slept
                if *st.node_health_check_sec.lock_ok() == 0 {
                    continue;
                }
                // 先锁测速轮次，再取节点快照，避免旧快照在新一轮之后落盘。
                let _speedtest_guard = speedtest_lock().clone().lock_owned().await;
                // Snapshot every node under a short lock, then release before the
                // (potentially long) test so we never hold the store across .await.
                // 已停用的订阅不参与定时重测：`health.enabled` 是用户意图
                // （备份恢复里也会带回该状态），继续探测等于在测用户关掉的东西，
                // 还会把结果写回并影响连续失败计数。
                let (all, enabled_ids): (Arc<Vec<Proxy>>, std::collections::HashSet<String>) = {
                    let g = st.store.lock_ok();
                    let ids = g
                        .iter()
                        .filter(|s| s.health.enabled)
                        .map(|s| s.id.clone())
                        .collect();
                    let proxies = g
                        .iter()
                        .filter(|s| s.health.enabled)
                        .flat_map(|s| s.proxies.iter().cloned())
                        .collect();
                    (Arc::new(proxies), ids)
                };
                if all.is_empty() {
                    continue;
                }
                // Bounded concurrency: a fixed worker pool regardless of how many
                // nodes exist, so we never open thousands of sockets simultaneously.
                let concurrency = 20usize;
                let timeout_ms = 4000u64;
                run_health_check_core(&st, Arc::clone(&all), timeout_ms, concurrency, &enabled_ids)
                    .await;
                persist_background(&st);
                // 定时清理「连续 N 天无可用节点」的订阅（阈值 > 0 时生效）。
                if let Err(error) = prune_dead_subscriptions(&st, now_ms()) {
                    eprintln!("[db] 后台清理后保存失败: {error}");
                }
            }
        });
    }

    let app = build_router(state.clone(), admin_token);

    // 取出监听地址（state 已通过上面的 clone 移入 Router，这里读取原 state 副本）。

    // 取出监听地址（state 已通过上面的 clone 移入 Router，这里读取原 state 副本）。
    let bind_addr_str = state.bind_addr.lock_ok().clone();

    let port: u16 = std::env::var("SUBHUB_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3005);

    // 监听地址：默认 0.0.0.0（允许局域网 / 公网其他设备访问 /sub）。
    // 可用 SUBHUB_BIND 提供默认值，或通过设置 API 写入持久化值（仅接受 IP 字面量）。
    // 解析失败时 **fail-closed 回退 127.0.0.1**：用户若本想只开本机，绝不能因为
    // 写错格式（如 "127.0.0.1:3005" / "localhost"）而被静默放大成 0.0.0.0。
    let addr = match resolve_bind_addr(&bind_addr_str, port) {
        Ok(addr) => addr,
        Err(error) => {
            eprintln!(
                "[bind] {error}；已回退 127.0.0.1:{port}（仅本机可访问）。请把 bind_addr 改成 IP 字面量，如 0.0.0.0 或 127.0.0.1"
            );
            SocketAddr::from(([127, 0, 0, 1], port))
        }
    };

    println!("SubHub server listening on http://{addr} (bind: {bind_addr_str})");

    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("failed to bind {addr}: {e}");
            std::process::exit(1);
        }
    };

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .unwrap();
    true
}

/// 路由与中间件集中在这里，生产启动和 HTTP 层测试共用同一份注册顺序。
fn build_router(state: AppState, admin_token: Option<String>) -> Router {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/subscriptions", get(list_subscriptions))
        .route("/api/subscriptions", post(add_subscriptions))
        .route("/api/subscriptions/:id", delete(delete_subscription))
        .route("/api/subscriptions/:id", patch(rename_subscription))
        .route("/api/subscriptions/:id/refresh", post(refresh_subscription))
        .route(
            "/api/subscriptions/:id/speedtest",
            get(speedtest_subscription),
        )
        .route("/api/subscriptions/export", get(export_subscriptions))
        .route("/api/subscriptions/import", post(import_subscriptions))
        .route("/api/subscriptions/prune", post(prune_subscriptions))
        .route("/api/import", post(import_raw))
        .route("/api/proxies", get(list_proxies))
        .route("/api/proxies/delete", post(delete_proxy))
        .route("/api/dashboard", get(dashboard))
        .route("/api/trends", get(trends))
        .route("/api/settings", get(get_settings))
        .route("/api/settings", post(set_settings))
        .route("/api/settings/export", get(export_settings))
        .route("/api/settings/import", post(import_settings))
        .route("/api/export", post(merge_export))
        .route("/sub", get(sub_export))
        .route("/sub/", get(sub_export))
        .route("/api/speedtest", get(speedtest))
        .route("/api/proxy-yaml", get(proxy_yaml))
        .route("/api/proxy-test", post(proxy_test))
        .route("/api/geo-detect", post(geo_detect))
        .route("/api/unlock-detect", post(unlock_detect))
        .route("/api/nodes/cleanup", post(cleanup_bad))
        .route("/api/nodes/top", get(nodes_top))
        .route("/api/gist/upload", post(gist_upload))
        // 静态资源：磁盘优先（开发热更新）→ 内嵌兜底（发行版自包含），
        // 响应统一带 `no-cache`，避免 webview 缓存旧 app.js/style.css。
        .fallback(static_handler)
        // Axum 的 layer 只覆盖注册时已存在的路由，因此鉴权与请求体限制必须
        // 放在全部路由之后，否则敏感 API 会完全没有中间件保护。
        .layer(DefaultBodyLimit::max(8 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(admin_token, admin_auth))
        .with_state(state)
}

/// Minimal in-memory `AppState` for unit tests across the crate.
#[cfg(test)]
pub(crate) fn test_state() -> AppState {
    use std::collections::VecDeque;
    use std::sync::Arc;
    use std::sync::Mutex;
    use subhub_core::Subscription;

    AppState {
        store: Arc::new(Mutex::new(vec![Subscription::new(
            "s".to_string(),
            "pasted".to_string(),
            vec![],
        )])),
        history: Arc::new(Mutex::new(VecDeque::new())),
        data_version: Arc::new(AtomicU64::new(0)),
        etag_epoch: new_etag_epoch(),
        sub_cache: Arc::new(Mutex::new(None)),
        dashboard_cache: Arc::new(Mutex::new(None)),
        list_cache: Arc::new(Mutex::new(None)),
        node_index: Arc::new(Mutex::new(None)),
        db: None,
        use_proxy: Arc::new(Mutex::new(false)),
        auto_refresh_sec: Arc::new(Mutex::new(0)),
        node_health_check_sec: Arc::new(Mutex::new(0)),
        default_fetch_proxy: Arc::new(Mutex::new(None)),
        top_n: Arc::new(Mutex::new(0)),
        engine_bin: Arc::new(Mutex::new(None)),
        remove_after_fails: Arc::new(Mutex::new(0)),
        bind_addr: Arc::new(Mutex::new("127.0.0.1".to_string())),
        external_host: Arc::new(Mutex::new(None)),
        github_user: Arc::new(Mutex::new(None)),
        github_token: Arc::new(Mutex::new(None)),
        gist_id: Arc::new(Mutex::new(None)),
        gist_lock: Arc::new(tokio::sync::Mutex::new(())),
        remove_sub_after_days: Arc::new(Mutex::new(0)),
        lan_ip: None,
        persist_lock: Arc::new(Mutex::new(())),
    }
}

#[cfg(test)]
mod tests;
