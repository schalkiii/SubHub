//! Request / response DTOs for the HTTP API.
//!
//! Pure move from `lib.rs` (R4-14 step 3); no fields or serde attributes changed.

use serde::{Deserialize, Serialize};
use subhub_core::{Proxy, Transform};

/// A single dashboard snapshot recorded over time (trend chart).
#[derive(Debug, Clone, Serialize)]

pub struct TrendPoint {
    pub t: u64,

    pub total: usize,

    pub available: usize,

    pub unavailable: usize,

    pub untested: usize,

    pub avg_latency_ms: Option<u64>,

    pub best_latency_ms: Option<u64>,
}

// ----------------------- request / response DTOs -----------------------

#[derive(Deserialize)]

pub struct AddReq {
    pub urls: Vec<String>,

    /// optional upstream proxy used to fetch every URL in this batch
    /// (e.g. "http://127.0.0.1:7890" or "socks5://127.0.0.1:1080")
    pub fetch_proxy: Option<String>,
}

#[derive(Deserialize)]

pub struct ImportReq {
    pub content: String,

    /// optional display name for the local subscription (e.g. "我的节点");
    /// when absent a name is auto-derived ("本地导入 N").
    pub name: Option<String>,
}

#[derive(Deserialize)]
pub struct RenameSubReq {
    /// new display name for the subscription (trimmed; must be non-empty).
    pub name: String,
}

#[derive(Deserialize)]

pub struct ExportReq {
    pub format: Option<String>,

    /// optional transform pipeline (filter / sort / rename)
    pub transform: Option<Transform>,

    /// optional: only merge these subscription ids (default = all)
    pub sub_ids: Option<Vec<String>>,

    /// optional: when set (> 0), only the N highest-scoring nodes are exported
    pub top_n: Option<u64>,
}

#[derive(Deserialize, Clone, PartialEq, Eq, Hash)]

pub struct ListQuery {
    pub r#type: Option<String>,

    pub region: Option<String>,

    pub q: Option<String>,

    /// 1-based page index (default 1)
    pub page: Option<usize>,

    /// items per page (default 50, clamped to 1..=500)
    pub page_size: Option<usize>,

    /// global sort key applied BEFORE pagination:
    /// name | latency | tcplat | httplat | speed | score
    pub sort: Option<String>,

    /// sort descending when true; ascending otherwise (default false).
    /// Parsed as a string so both `desc=1` (documented) and `desc=true`
    /// (WebUI) work — serde rejects `1` for a bool.
    pub desc: Option<String>,
}

/// Query params for `GET /api/subscriptions`. Supports a keyword search across
/// the subscription name and source URL (case-insensitive) so the WebUI can
/// offer a quick "find a subscription" box.
#[derive(Deserialize)]

pub struct SubListQuery {
    /// keyword matched against `name` and `source` (contains, case-insensitive)
    pub q: Option<String>,
}

/// Response wrapper for `/api/proxies` now that the list is paginated.
#[derive(Serialize)]

pub struct ProxiesResp {
    pub total: usize,

    pub page: usize,

    pub page_size: usize,

    pub items: Vec<serde_json::Value>,
}

/// Query params for the direct-pull local subscription URL (`GET /sub`).
/// Lets a proxy client (mihomo/clash/etc.) subscribe to the merged output and
/// optionally encode a small transform pipeline via the URL itself.
#[derive(Deserialize, Clone, PartialEq, Eq, Hash)]

pub struct SubQuery {
    pub format: Option<String>,

    /// comma-separated subscription ids to merge (default: all)
    pub sub: Option<String>,

    pub sort: Option<String>,

    pub desc: Option<String>,

    pub rename_pat: Option<String>,

    pub rename_rep: Option<String>,

    /// include-only filter on node name (contains, case-insensitive)
    pub q: Option<String>,

    /// include-only filter on region code (contains)
    pub region: Option<String>,

    pub r#type: Option<String>,

    /// optional: keep only the N highest-scoring nodes (e.g. `top_n=20`).
    /// Lets the standing subscription URL respect the same Top-N idea as the
    /// manual export — handy for a small "best nodes" subscribe link.
    pub top_n: Option<String>,

    /// 数值质量阈值（可选）：导出时排除带宽低于 `min_bw` 或延迟高于 `max_lat`
    /// 的节点。单位与内存字段一致 —— 带宽是**字节/秒**（`download_speed_bps`
    /// 的名字有历史误导），延迟是 ms。与手动导出 `Transform.min_bandwidth_bps` /
    /// `max_latency_ms` 对应，便于把「只要快节点」编码进常驻订阅网址。
    pub min_bw: Option<String>,

    pub max_lat: Option<String>,
}

#[derive(Deserialize)]

pub struct SpeedTestReq {
    pub timeout_ms: Option<u64>,

    pub concurrency: Option<usize>,

    /// Test-scope filter for the "仅测未测 / 仅失败" WebUI selector:
    /// - `None` / `""` / `"all"` -> test every node (default)
    /// - `"untested"` -> only nodes that have no latency data yet
    ///   (`tcp_latency_ms == None && http_latency_ms == None`), i.e. nodes
    ///   still showing "—" in both columns regardless of `last_tested_at`.
    /// - `"failed"`   -> only nodes currently marked unavailable
    ///   (`available == Some(false)`)
    ///
    /// Mirrors the incremental behaviour of the auto-refresh path so re-runs
    /// don't re-hammer already-known nodes.
    pub mode: Option<String>,

    /// Restrict the manual speedtest to specific nodes, identified by their
    /// `fingerprint`. The value is a **URL-encoded JSON array** of fingerprints
    /// (`ids=["<fp1>","<fp2>"]`), NOT a comma-joined string: fingerprints
    /// themselves contain commas (e.g. a vless+ws `path` field), so a comma
    /// delimiter would fragment them and silently match nothing — breaking the
    /// WebUI "测速选中节点" multi-select for exactly those nodes. When absent or
    /// empty, every node is tested. Fingerprints not found in the store are
    /// silently ignored.
    pub ids: Option<String>,
}

/// Live speed-test progress event, streamed to the WebUI over SSE so the test
/// view can show a progress bar and the node currently being reported. One
/// `Progress` is emitted per completed node; a single `Done` closes the stream
/// with the run summary. `type` is the SSE event name (`progress` / `done`).
#[derive(Serialize)]
#[serde(tag = "type")]
pub(crate) enum SpeedEvent {
    Progress(ProgressView),
    Done(SummaryView),
}

/// One node's in-progress result (emitted as the `progress` SSE event).
#[derive(Serialize)]
pub(crate) struct ProgressView {
    pub(crate) done: usize,
    pub(crate) total: usize,
    pub(crate) name: String,
    /// 节点 fingerprint —— 前端据此定位表格行并就地 patch（实时更新）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) fingerprint: Option<String>,
    pub(crate) available: Option<bool>,
    pub(crate) latency_ms: Option<u64>,
    /// TCP 延迟（TCP 阶段填入，供前端实时刷新 TCP 延迟列）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tcp_latency_ms: Option<u64>,
    /// HTTP 延迟（引擎阶段填入，供前端实时刷新 HTTP 延迟列 + 可用状态）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) http_latency_ms: Option<u64>,
    pub(crate) bandwidth_bps: Option<f64>,
    /// Node host, so the WebUI can flag loopback/localhost addresses (their
    /// bandwidth is local memory copy, not a real proxy speed).
    pub(crate) server: String,
    /// "tcp"、"http" 或 "skip"；skip 只补齐进度，不修改节点行。
    pub(crate) phase: String,
}

/// Final summary (emitted as the `done` SSE event) — mirrors the old
/// per-node result shape so the WebUI can render the same post-run message.
#[derive(Serialize)]
pub(crate) struct SummaryView {
    pub(crate) tested: usize,
    pub(crate) reachable: usize,
    pub(crate) avg_latency_ms: Option<u64>,
    pub(crate) with_http: usize,
    pub(crate) removed: usize,
    pub(crate) threshold: u64,
}

#[derive(Deserialize)]

pub struct ProxyTestReq {
    /// upstream proxy to validate, e.g. "http://127.0.0.1:7890"
    pub proxy: String,

    /// optional URL to probe through the proxy (defaults to a connectivity check)
    pub url: Option<String>,
}

/// Global runtime settings (read/get + patch/post).
#[derive(Serialize, Deserialize)]

pub struct SettingsResp {
    /// master proxy switch: when false, no upstream proxy is used for fetch/refresh
    pub use_proxy: bool,

    /// auto-refresh interval in seconds for remote subscriptions (0 = disabled)
    pub auto_refresh_sec: u64,

    /// node-health re-test interval in seconds (0 = disabled). Independent of
    /// `auto_refresh_sec`: re-probes every node's connectivity/latency on a timer.
    pub node_health_check_sec: u64,

    /// default upstream proxy prefilled into the "pull proxy" box (server-side
    /// source of truth, replaces the old browser-local "remember" checkbox)
    pub default_fetch_proxy: Option<String>,

    /// when exporting a "top-N" subscription, keep only the N highest-scoring
    /// nodes (0 = all nodes)
    pub top_n: u64,

    /// external speed-test engine binary path (mihomo / sing-box compatible);
    /// `None` = engine disabled (basic TCP latency + throughput estimate only)
    pub engine_bin: Option<String>,

    /// auto-remove a node after this many consecutive failed speed tests
    /// (0 = disabled)
    pub remove_after_fails: u64,

    /// 服务器监听地址（默认 0.0.0.0，允许局域网 / 公网访问）
    pub bind_addr: String,

    /// 生成订阅网址时使用的外部可达主机（如 192.168.10.111）；为空表示使用本机 IP
    pub external_host: Option<String>,

    /// GitHub 用户名（用于上传 Gist 远程订阅）
    pub github_user: Option<String>,

    /// 是否已配置 GitHub token（true = 已保存；出于安全不返回明文）
    pub has_github_token: bool,

    /// 连续多少天「没有任何可用节点」则自动删除该订阅（0 = 禁用）
    pub remove_sub_after_days: u64,

    /// 启动时探测到的本机局域网 IP（只读，供 WebUI 预填外部访问地址）
    pub lan_ip: Option<String>,
}

#[derive(Deserialize)]

pub struct SettingsReq {
    /// optional: when present, updates the auto-refresh interval (seconds)
    pub auto_refresh_sec: Option<u64>,

    /// optional: when present, updates the node-health re-test interval (seconds)
    pub node_health_check_sec: Option<u64>,

    /// optional: when present, updates the default pull proxy (empty string
    /// clears it)
    pub default_fetch_proxy: Option<String>,

    /// optional: when present, updates the master proxy switch (partial
    /// updates are allowed, so a settings POST may omit fields it doesn't want
    /// to change)
    pub use_proxy: Option<bool>,

    /// optional: when present, updates the "top-N" export size (0 = all nodes)
    pub top_n: Option<u64>,

    /// optional: when present, updates the external engine binary path
    /// (mihomo / sing-box). Empty string clears it (engine disabled).
    pub engine_bin: Option<String>,

    /// optional: when present, updates the "auto-remove after N consecutive
    /// failed speed tests" threshold (0 = disabled)
    pub remove_after_fails: Option<u64>,

    /// optional: when present, updates the "auto-remove a subscription after N
    /// consecutive days with zero available nodes" threshold (0 = disabled)
    pub remove_sub_after_days: Option<u64>,

    /// optional: when present, updates the server bind address (e.g. "0.0.0.0"
    /// for LAN / "127.0.0.1" for localhost only). Takes effect after restart.
    pub bind_addr: Option<String>,

    /// optional: when present, updates the external host used in generated
    /// subscription URLs (e.g. "192.168.10.111"). Empty string clears it.
    pub external_host: Option<String>,

    /// optional: when present, updates the GitHub username for Gist upload.
    /// Empty string clears it.
    pub github_user: Option<String>,

    /// optional: when present, updates the GitHub personal access token for
    /// Gist upload. Empty string clears it. Never returned in get_settings.
    pub github_token: Option<String>,
}

/// One subscription as stored in an export file. `proxies` carries the full
/// node list (including any previously measured latency/bandwidth), so the
/// file is self-contained and re-importable offline.
fn default_true() -> bool {
    true
}

#[derive(Serialize, Deserialize, Clone)]
pub struct SubExportItem {
    /// Informational id (sequential `sub_N`). Import matches subscriptions by
    /// `source` URL, never by this id, so a crafted file cannot overwrite an
    /// unrelated subscription; a re-imported remote sub keeps its local id.
    pub id: String,
    /// Stable backup identity; used to make local/pasted restores idempotent.
    #[serde(default)]
    pub uid: String,
    pub name: String,
    pub source: String,
    pub source_type: String,
    pub fetch_proxy: Option<String>,
    #[serde(default = "default_true")]
    pub health_enabled: bool,
    pub proxies: Vec<Proxy>,

    // Health / usage metadata. Optional so backups produced by older versions
    // (which only carried nodes) still import; when present it is restored so
    // the usage card, last-error state and "days without a healthy node" clock
    // survive a backup/restore cycle.
    #[serde(default)]
    pub last_checked_at: Option<u64>,
    #[serde(default)]
    pub last_updated_at: Option<u64>,
    #[serde(default)]
    pub last_healthy_at: Option<u64>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub upload: Option<u64>,
    #[serde(default)]
    pub download: Option<u64>,
    #[serde(default)]
    pub total: Option<u64>,
    #[serde(default)]
    pub expire: Option<u64>,
}

/// Top-level document returned by `GET /api/subscriptions/export`.
#[derive(Serialize)]
pub struct SubExportDoc {
    pub kind: &'static str,
    pub version: u32,
    pub exported_at: u64,
    pub engine_bin: Option<String>,
    pub subscriptions: Vec<SubExportItem>,
}

/// Request body for `POST /api/subscriptions/import`.
#[derive(Deserialize)]
pub struct SubImportReq {
    pub subscriptions: Vec<SubExportItem>,
}

/// Result of importing a subscription list.
#[derive(Serialize)]
pub struct SubImportResp {
    /// new subscriptions added
    pub added: usize,
    /// existing subscriptions updated (matched by source URL)
    pub replaced: usize,
    /// total node count across all subscriptions after import
    pub total: usize,
    /// number of subscriptions after import
    pub subscriptions: usize,
}

#[derive(Serialize)]

pub struct CountResp {
    pub added: usize,

    pub total: usize,

    pub subscriptions: usize,
}

#[derive(Serialize, Clone)]

pub struct SubSummary {
    pub id: String,

    pub name: String,

    pub source: String,

    pub source_type: String,

    pub enabled: bool,

    pub count: usize,

    pub healthy: usize,

    pub unknown: usize,

    /// health percentage = healthy_node_count * 100 / node_count
    /// (None when the subscription has no nodes); used for the health-degree
    /// badge. Aligns with the `degraded` status threshold (< 50%).
    pub health_pct: Option<u8>,

    pub avg_latency_ms: Option<u64>,

    pub best_latency_ms: Option<u64>,

    pub status: String,

    pub last_checked_at: Option<u64>,

    pub last_updated_at: Option<u64>,

    pub last_error: Option<String>,

    /// traffic usage (clash info block / `Subscription-Userinfo` response
    /// header). All `Option` — absent for pasted/local subscriptions or those
    /// without usage info. `total == Some(0)` means "unlimited".
    pub upload: Option<u64>,

    pub download: Option<u64>,

    pub total: Option<u64>,

    pub expire: Option<u64>,
}

/// 测速 / 解锁 / 出口检测共用 `SpeedTestReq`，其 `timeout_ms` 与
/// `concurrency` 直接来自查询串。没有上限时，`timeout_ms=u64::MAX`
/// 可以让 64 个 TCP worker（或引擎进程）几乎永久占用，属于低成本的
/// 本地/局域网 DoS；并发也无需超过 TCP 层的 64 上限。下限同样重要：
/// `timeout_ms=0` 会让所有 TCP 连接立即失败并被判成不可用。
pub(crate) const MAX_SPEEDTEST_TIMEOUT_MS: u64 = 60_000;
/// 下限不是「随便填 0 就立即超时」：`TcpStream::connect_timeout(_, 0)` 会
/// 立刻失败，随后 `available=false` 还会累加连续失败计数，配置了自动移除
/// 时甚至会误删节点。给一个 1s 的保底值，既不让 0 变成破坏性输入，也不
/// 影响正常调用方的 4s/8s 默认值。
pub(crate) const MIN_SPEEDTEST_TIMEOUT_MS: u64 = 1_000;
pub(crate) const MAX_SPEEDTEST_CONCURRENCY: usize = 64;

pub(crate) fn clamp_speedtest_timeout(value: u64) -> u64 {
    value.clamp(MIN_SPEEDTEST_TIMEOUT_MS, MAX_SPEEDTEST_TIMEOUT_MS)
}

pub(crate) fn clamp_speedtest_concurrency(value: usize) -> usize {
    value.min(MAX_SPEEDTEST_CONCURRENCY)
}

#[cfg(test)]
mod tests {
    use super::{clamp_speedtest_concurrency, clamp_speedtest_timeout};

    #[test]
    fn speedtest_inputs_are_clamped() {
        assert_eq!(clamp_speedtest_timeout(4_000), 4_000);
        assert_eq!(clamp_speedtest_timeout(u64::MAX), 60_000);
        assert_eq!(clamp_speedtest_timeout(0), 1_000, "0 不得变成立即超时");
        assert_eq!(clamp_speedtest_timeout(500), 1_000);
        assert_eq!(clamp_speedtest_concurrency(20), 20);
        assert_eq!(clamp_speedtest_concurrency(usize::MAX), 64);
        assert_eq!(clamp_speedtest_concurrency(0), 0, "0 由下层 clamp 到 1");
    }
}
