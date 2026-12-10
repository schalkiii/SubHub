//! Optional protocol-level checks via an external connection engine
//! (mihomo / sing-box). Best-effort: every failure yields `None` for that node,
//! so it never breaks the primary TCP-latency path. Enabled when the engine
//! binary is configured in the UI settings (fallback: `SUBHUB_ENGINE_BIN`).
use crate::Proxy;

use subhub_core::export::to_singbox_json;
use subhub_core::to_clash_meta;

use std::collections::BTreeMap;
use std::collections::HashSet;
use std::ffi::OsStr;

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use std::net::{TcpListener, TcpStream};

use std::process::Child;

use std::path::Path;
use std::process::Command;

use std::time::{Duration, Instant};

/// Hard cap on simultaneously running engine processes. Each check spawns a
/// full mihomo/sing-box OS process per node; anything beyond a handful stalls
/// the whole machine, so the per-request concurrency is clamped to this.
const MAX_ENGINE_PROCESSES: usize = 4;

/// 单实例模式下每个 engine 进程承载的节点数上限。
///
/// 一个 mihomo 进程能可靠处理的 delay 请求数是有界的：把整批（数千）节点
/// 塞进同一个 config 后，实测 4897 个节点测到 4727 就彻底卡死，进程 3 小时
/// 不退出。分批让每批的 engine 进程在资源耗尽前就完成任务并被回收。
/// 取值权衡：太大 → mihomo 内部排队退化；太小 → 进程创建次数上升（每次
/// 含最长 15s 的冷启动等待）。100 在实测区间内兼顾两者。
const SHARED_BATCH_SIZE: usize = 100;

/// 单批内向同一个 mihomo 进程并发投递的 delay 请求数。
///
/// 与 `MAX_ENGINE_PROCESSES` 无关（后者约束 OS 进程数，此处是同一进程内的
/// HTTP 请求）。mihomo 用 goroutine 并发处理 delay，64 并发既填满其处理
/// 能力、又不会像「数千排队」那样耗尽内部资源导致卡死。
///
/// 实测卡死与并发无关：原先并发仅 4 时照样卡死，根因是**单进程累积测了
/// 数千个节点**后的资源泄漏。分批已消除累积，故批内并发可以放心拉高 ——
/// 实测 250 节点（含 234 个死节点，各需等满一次超时）并发 32 耗时 273s，
/// 提到 64 后死节点的超时等待被重叠，总耗时显著下降。
const SHARED_BATCH_CONCURRENCY: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EngineKind {
    Mihomo,
    SingBox,
}

fn parse_engine_type(value: &str) -> Result<EngineKind, String> {
    let value = value.trim().to_ascii_lowercase();
    match value.as_str() {
        "" | "mihomo" | "clash" => Ok(EngineKind::Mihomo),
        "sing-box" | "singbox" => Ok(EngineKind::SingBox),
        _ => Err(format!("未知 SUBHUB_ENGINE_TYPE: {value}")),
    }
}

fn engine_kind(bin: &str) -> Result<EngineKind, String> {
    if let Ok(value) = std::env::var("SUBHUB_ENGINE_TYPE") {
        return parse_engine_type(&value);
    }
    let name = std::path::Path::new(bin)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    Ok(if name.contains("sing-box") || name.contains("singbox") {
        EngineKind::SingBox
    } else {
        EngineKind::Mihomo
    })
}

pub(crate) fn engine_is_runnable(bin: &str) -> bool {
    std::path::Path::new(bin).is_file()
}

fn engine_args(kind: EngineKind, config_path: &Path) -> Vec<&OsStr> {
    match kind {
        EngineKind::Mihomo => vec![OsStr::new("-f"), config_path.as_os_str()],
        EngineKind::SingBox => vec![OsStr::new("run"), OsStr::new("-c"), config_path.as_os_str()],
    }
}

/// RAII guard that guarantees the spawned engine process and its temp config
/// directory are cleaned up no matter how `with_engine` exits — including the
/// early `?` returns that happen *after* `cmd.spawn()` but *before* the old
/// explicit `child.kill()` calls (e.g. building the reqwest client for an
/// unsupported proxy URL). Without this, those paths leaked both the OS
/// process and the `subhub-engine-<port>` directory.
struct EngineGuard {
    child: Child,
    dir: std::path::PathBuf,
}

impl Drop for EngineGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        // `kill()` 只是发出终止请求，进程真正退出与句柄释放需要一点时间。
        // 不等到退出就 `remove_dir_all`，Windows 上 mihomo 仍持有 `config.yaml`
        // 句柄时删除必然失败，而错误被吞掉 —— 于是每批测速都留下一个
        // `subhub-engine-*` 目录（数千节点 = 上百个残留目录 + 未回收的子进程）。
        // 有界轮询（通常 1-2 轮就退出），最坏 ~500ms，不会拖慢整轮测速。
        for _ in 0..25 {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if std::fs::remove_dir_all(&self.dir).is_err() {
            // 句柄还没放开：再试一次；仍失败就留给下次启动的清扫
            // （`cleanup_stale_engine_processes` 会删掉所有 `subhub-engine*`）。
            std::thread::sleep(Duration::from_millis(120));
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

/// 正在被某次 engine 启动占用的端口集合。
///
/// 只做「bind 一下拿个空闲端口再立刻释放」有两个真实问题：
/// - 同一批里连续两次取端口可能拿到**同一个**号（listener 已关闭，OS 可以马上
///   复用），于是 `mixed-port == external-controller`，mihomo 启动失败，
///   整批 100 个节点静默回落 TCP；
/// - 并发批次之间也会分到同一个端口，两个引擎抢同一个号。
///
/// 因此把「已分配但引擎还没退出」的端口登记起来，只有引擎进程被回收后才归还
/// （见 `PortLease` 的 Drop）。
static PORTS_IN_USE: std::sync::OnceLock<std::sync::Mutex<HashSet<u16>>> =
    std::sync::OnceLock::new();

fn ports_in_use() -> &'static std::sync::Mutex<HashSet<u16>> {
    PORTS_IN_USE.get_or_init(|| std::sync::Mutex::new(HashSet::new()))
}

/// 一次 engine 启动持有的端口租约；Drop 时归还。
struct PortLease(Vec<u16>);

impl Drop for PortLease {
    fn drop(&mut self) {
        if let Ok(mut set) = ports_in_use().lock() {
            for p in &self.0 {
                set.remove(p);
            }
        }
    }
}

/// 申请 `n` 个互不相同、且当前未被其他 engine 占用的本地端口。
/// 端口只是「挑出来」的：真正的 bind 由引擎进程完成，因此这里必须尽快释放
/// 探测用的 listener，同时用上面的租约集合避免窗口期内被别人（或自己）重复使用。
fn alloc_ports(n: usize) -> Option<PortLease> {
    let mut chosen: Vec<u16> = Vec::with_capacity(n);
    // 有限次重试：极端情况下 OS 连续给出已被占用的端口。
    for _ in 0..64 {
        if chosen.len() >= n {
            break;
        }
        let l = TcpListener::bind("127.0.0.1:0").ok()?;
        let p = l.local_addr().ok()?.port();
        drop(l);
        let mut set = ports_in_use().lock().ok()?;
        if chosen.contains(&p) || set.contains(&p) {
            continue;
        }
        set.insert(p);
        chosen.push(p);
    }
    if chosen.len() < n {
        // 没凑齐：把已登记的释放掉。
        if let Ok(mut set) = ports_in_use().lock() {
            for p in &chosen {
                set.remove(p);
            }
        }
        return None;
    }
    Some(PortLease(chosen))
}

/// engine 进程数的**全局**上限信号量。
///
/// 必须放在进程级：以前信号量在每次 `probe_all` 里新建，只约束单次调用，
/// 用户同时点「测速」「出口地区」「解锁」时，实际存活引擎数会成倍超过
/// 注释里承诺的硬上限 4，正是「测速期间同机的 Clash Verge 网络异常」的成因之一。
fn engine_process_sem() -> &'static Arc<tokio::sync::Semaphore> {
    static SEM: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();
    SEM.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(MAX_ENGINE_PROCESSES)))
}

/// Monotonic counter to make each engine temp dir unique even when two
/// `free_port()` calls race to the same OS-assigned port (the port is
/// released immediately after probing, so a later call can reuse it).
/// Including the pid + this counter guarantees a collision-free directory
/// name, so concurrent engine spawns never clobber each other's config.
static ENGINE_DIR_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Spin up the engine for one proxy, wait for its SOCKS5/mixed listener, hand
/// a proxied `reqwest::Client` to `f`, then tear the engine down. Returns
/// `None` if the engine can't start / the port never opens / the node isn't
/// exportable (so the engine couldn't run it anyway) —never throws.
async fn with_engine<R, F, Fut>(
    p: &Proxy,
    bin: &str,
    timeout_ms: u64,
    cancel: Option<Arc<AtomicBool>>,
    f: F,
) -> Option<R>
where
    F: FnOnce(reqwest::Client) -> Fut,

    Fut: std::future::Future<Output = R>,
{
    // Skip nodes the engine can't represent (e.g. `Other` type, or a node

    // missing required fields). Spawning an engine for them is wasted work —    // they can never be measured and the TCP path already handles liveness.

    if !p.is_exportable() || is_cancelled(&cancel) {
        return None;
    }

    let ports = alloc_ports(1)?;
    let port = ports.0[0];

    let kind = match engine_kind(bin) {
        Ok(kind) => kind,
        Err(error) => {
            eprintln!("[engine] {error}");
            return None;
        }
    };
    let cfg = build_engine_config(p, port, kind);
    if cfg.is_empty() {
        return None;
    }

    let seq = ENGINE_DIR_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "subhub-engine-{}-{}-{}",
        std::process::id(),
        port,
        seq
    ));

    let _ = std::fs::create_dir_all(&dir);

    let cfg_path = dir.join("config.yaml");

    {
        let mut file = std::fs::File::create(&cfg_path).ok()?;

        let _ = file.write_all(cfg.as_bytes());
    }

    let mut cmd = Command::new(bin);
    // mihomo 使用 `-f`；sing-box 必须显式带 `run` 子命令，否则只打印帮助。
    for arg in engine_args(kind, &cfg_path) {
        cmd.arg(arg);
    }
    cmd
        // mihomo 的启动/转发日志走 **stdout**（实测如此，不是 stderr），是诊断
        // 「HTTP 探测为何失败」的唯一线索：此前把 stdout/stderr 全部丢弃，节点探测
        // 失败（502 / 连接失败 / DNS 解析失败）时完全无日志可查，只能看到「未实测」。
        // 两者都继承父进程 stderr，便于集中排查。
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit());
    // Engines are console programs; without this flag every spawn pops up a
    // visible console window on Windows (hundreds during a speedtest).
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let child = cmd.spawn().ok()?;
    // Owned guard: drops the process + temp dir on every exit path (including
    // the `?` returns below that previously leaked both).
    let mut _guard = EngineGuard {
        child,
        dir: dir.clone(),
    };

    // 冷启动（首次测速，引擎二进制尚在 OS 缓存外、且本批并发拉起大量引擎进程）
    // 时 mihomo 起进程 + 开 mixed-port 常超过 4s；超时过短会让这些节点被误判
    // engine 不可用 → 回退 TCP → 错误标「可用」。放宽到 15s：端口一旦就绪立即返回，
    // 只兜底真正起不来的少数节点，不会拖慢已热身的引擎。
    if !engine_ready(
        &mut _guard.child,
        port,
        Duration::from_millis(15000),
        cancel.clone(),
    )
    .await
    {
        return None;
    }

    // Hysteria2/TUIC 的 QUIC 隧道初始化比 TCP 节点慢：mixed-port 已经监听
    // 不代表出站握手可用。实测立即请求会连续拿到 502，约 2 秒后同一节点
    // 返回 204。给 UDP-only 节点一个短暖机，避免把健康节点误判为不通。
    if p.type_.is_udp_only() {
        tokio::time::sleep(Duration::from_millis(1500)).await;
    }

    // 统一走 HTTP 代理 CONNECT 通道；mihomo 与 sing-box 的 mixed 入站都提供
    // HTTP/SOCKS5，但 reqwest 的 SOCKS5 握手在部分引擎上不稳定。
    let proxy = reqwest::Proxy::all(format!("http://127.0.0.1:{port}")).ok()?;

    let client = reqwest::Client::builder()
        .proxy(proxy)
        .timeout(Duration::from_millis(timeout_ms))
        .build()
        .ok()?;

    await_with_cancel(cancel, f(client)).await
}

/// 单个节点完成的探测结果集合。mihomo 的 HTTP 存活探测走共享批次引擎；
/// sing-box 与带宽、出口地区、解锁等自定义请求走单节点引擎。
///
/// `http_latency` / `bandwidth` 沿用三层 Option 语义（调用方 `persist_results`
/// 依赖它区分「引擎跑了但失败」与「引擎根本没跑」，否则可用/不可用会反复翻转）：
///   - `Some(Some(v))` 引擎已运行且探测成功
///   - `Some(None)`   引擎已运行但探测失败（节点死 / 目标不可达）
///   - `None`         引擎未运行（无二进制 / 节点不可导出被跳过）
#[derive(Debug, Default)]
pub struct EngineProbe {
    pub http_latency: Option<Option<u64>>,
    pub bandwidth: Option<Option<f64>>,
    /// 出口国家（2 字母码）；`None` = 引擎未运行或全部 geo channel 失败。
    pub country: Option<String>,
    pub unlock: subhub_core::model::ProxyUnlock,
}

/// 引擎探测完成时回调传回的结构（供 SSE 实时更新 UI）。携带 fingerprint
/// 让前端能定位到表格行并就地 patch，而不必等整批测完后重拉。
#[derive(Clone)]
struct ProbeHooks {
    on_http: Option<Arc<dyn Fn(EngineProgress) + Send + Sync>>,
    on_bw: Option<Arc<dyn Fn(String) + Send + Sync>>,
    cancel: Option<Arc<AtomicBool>>,
}

#[derive(Debug, Clone)]
pub struct EngineProgress {
    pub fingerprint: String,
    pub name: String,
    /// Node host, carried alongside the event so SSE consumers never have to
    /// map a callback counter back onto the input list (which drifts once a
    /// non-exportable node is skipped and emits no callback).
    pub server: String,
    /// `Some(Some(ms))` = HTTP 探测成功；`Some(None)` = 探测失败；`None` = 未探测。
    pub http_latency: Option<Option<u64>>,
}

/// 本次探测要执行哪些项目。按需开启，避免为用不到的探测项付出请求与耗时
/// （例如仅做出口国家检测时不该去下载测速分片）。
#[derive(Debug, Clone, Copy, Default)]
pub struct ProbePlan {
    pub http_latency: bool,
    pub bandwidth: bool,
    pub country: bool,
    pub unlock: bool,
}

/// 一次探测任务的全部参数。集中成结构体而非长位置参数列表，调用点可读性更好，
/// 也避免新增探测项时不断加长签名。
// 不派生 Debug：`Arc<dyn Fn(..)>` 里的回调闭包不实现 Debug。
#[derive(Clone)]
pub struct ProbeTask<'a> {
    /// 待探测节点
    pub proxies: &'a [Proxy],
    /// 引擎二进制路径
    pub bin: &'a str,
    /// 存活 / 出口地区 / 解锁探测的超时（ms）
    pub timeout_ms: u64,
    /// 带宽下载专用超时（ms）：存活探测用的 `timeout_ms` 远不够拉完一个测速分片，
    /// 调用方需传更大的值（见 `run_engine_passes`）。
    pub bandwidth_timeout_ms: u64,
    /// 并发上限，会被 clamp 到 `MAX_ENGINE_PROCESSES`
    pub concurrency: usize,
    pub plan: ProbePlan,
    /// 存活探测完成回调（SSE 进度用），携带 fingerprint + http_latency 供前端就地 patch。
    pub on_http: Option<Arc<dyn Fn(EngineProgress) + Send + Sync>>,
    /// 带宽探测完成回调（SSE 进度用）
    pub on_bw: Option<Arc<dyn Fn(String) + Send + Sync>>,
    /// 调用方断开后置位；引擎在批次与节点边界检查，避免继续白跑。
    pub cancel: Option<Arc<AtomicBool>>,
}

fn is_cancelled(cancel: &Option<Arc<AtomicBool>>) -> bool {
    cancel
        .as_ref()
        .is_some_and(|flag| flag.load(Ordering::Relaxed))
}

async fn wait_for_cancel(cancel: Option<Arc<AtomicBool>>) {
    let Some(flag) = cancel else {
        std::future::pending::<()>().await;
        return;
    };
    while !flag.load(Ordering::Relaxed) {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn await_with_cancel<R>(
    cancel: Option<Arc<AtomicBool>>,
    future: impl std::future::Future<Output = R>,
) -> Option<R> {
    tokio::select! {
        biased;
        _ = wait_for_cancel(cancel) => None,
        result = future => Some(result),
    }
}

/// 对每个节点**只拉起一次** engine 进程，在同一进程内串行完成 `plan` 要求的探测项，
/// 返回结果集合（与 `proxies` 同序）。
///
/// engine 的 client 超时取 `timeout_ms` 与 `bandwidth_timeout_ms` 的较大值 —— 它只是
/// 异常时的上限，不影响本就快速返回的存活探测。
///
/// `on_http` / `on_bw` 分别在**对应探测项完成时**（而非节点全部探测完成时）回调，
/// 因此 SSE 进度事件的时序与分阶段语义和重构前保持一致。
/// 只做「HTTP 延迟」探测时走单实例批量模式：拉起 **一个** engine 进程测完
/// 整批节点，而不是每节点一个进程。见 `probe_all_shared` 的动机说明。
fn is_http_only(plan: ProbePlan) -> bool {
    plan.http_latency && !plan.bandwidth && !plan.country && !plan.unlock
}

/// 单实例批量测速：只拉起 **一个** engine 进程，把整批节点塞进同一个 config，
/// 再用 Clash External Controller 的 `/proxies/{name}/delay` 逐个测 HTTP 延迟。
///
/// 相比原先「每节点一个进程」（`probe_one` → `with_engine`），进程创建次数从
/// N 降到 1。全量测速（数千节点）时，原方案会产生数千次 mihomo 进程
/// 创建/销毁 + 临时目录 IO + 每次最长 15s 的冷启动等待，把系统网络栈打爆 ——
/// 表现为同机运行的 Clash Verge 在测速期间网络异常（用户实测现象）。
/// 单实例还让测速整体快一个数量级，且不再需要 4 个进程并发抢占资源。
///
/// 仅用于 HTTP 延迟探测；带宽 / 出口地区 / 解锁需要经指定节点发**自定义请求**，
/// 单实例的 select 组无法指定出口，仍走 `probe_all` 的每节点一进程路径。
pub async fn probe_all_shared(task: ProbeTask<'_>) -> Vec<EngineProbe> {
    let ProbeTask {
        proxies,
        bin,
        timeout_ms,
        bandwidth_timeout_ms,
        concurrency,
        plan,
        cancel,
        ..
    } = task;

    let mut out: Vec<EngineProbe> = (0..proxies.len()).map(|_| EngineProbe::default()).collect();

    if !std::path::Path::new(bin).exists() || proxies.is_empty() {
        return out;
    }

    // 分批：整批节点（可达数千）不能塞进同一个 mihomo config。实测 4897 个
    // 节点单实例测到 ~96%（4727）后彻底卡死，engine 进程 3 小时不退出 ——
    // mihomo 内部连接池 / goroutine 被数千个排队中的 delay 请求耗尽，后续
    // 请求被接收但不再处理，SSE 进度条就此冻结。
    // 分批后每批独立进程、测完即被 EngineGuard drop，任一时点仍只有 1 个
    // engine 进程（不打爆系统），进程创建次数从 N 降到 ceil(N/BATCH)。
    let mut start = 0usize;
    while start < proxies.len() {
        if is_cancelled(&cancel) {
            break;
        }
        let end = (start + SHARED_BATCH_SIZE).min(proxies.len());

        // shared 批次同样受全局 OS 进程上限约束，不能绕过 per-node 路径的信号量。
        let global = tokio::select! {
            biased;
            result = engine_process_sem().clone().acquire_owned() => result,
            _ = wait_for_cancel(cancel.clone()) => break,
        };
        let Ok(_global) = global else {
            break;
        };
        if is_cancelled(&cancel) {
            break;
        }
        // 回调直接透传：EngineProgress 自带 fingerprint，外层无需改写索引。
        // 共享批次最怕「一个坏节点毒死整批」：只要 config 里有一个 mihomo
        // 不认的字段，进程就起不来，整批都会变成 None，随后被当成「全部节点
        // 不通」。失败时把批次对半拆开重试，直到定位到坏节点；健康节点仍会
        // 在较小的批次里拿到真实结果。预算 16 次失败启动，避免引擎本身坏掉
        // 时把几千个节点逐个拉起。
        let mut pending: Vec<(usize, usize)> = vec![(start, end)];
        let mut failed_batches = 0usize;
        while let Some((s, e)) = pending.pop() {
            if is_cancelled(&cancel) {
                break;
            }
            let batch = &proxies[s..e];
            let (batch_out, engine_ok) = probe_shared_batch(ProbeTask {
                proxies: batch,
                bin,
                timeout_ms,
                bandwidth_timeout_ms,
                concurrency,
                plan,
                on_http: task.on_http.clone(),
                on_bw: None,
                cancel: cancel.clone(),
            })
            .await;
            if engine_ok || e - s <= 1 {
                for (j, r) in batch_out.into_iter().enumerate() {
                    out[s + j] = r;
                }
                if !engine_ok {
                    failed_batches += 1;
                }
            } else {
                failed_batches += 1;
                if failed_batches >= 16 {
                    eprintln!(
                        "[engine] 共享批次连续 {} 次启动失败，停止拆分；剩余 {} 个节点保留未实测",
                        failed_batches,
                        e - s
                    );
                    break;
                }
                let mid = s + (e - s) / 2;
                // 先处理前半，后半入栈；顺序不影响结果，只影响进度顺序。
                pending.push((mid, e));
                pending.push((s, mid));
            }
        }
        start = end;
    }

    // 共享 delay API 对 QUIC/UDP-only 协议不可用（mihomo 固定 503），
    // 这些节点在 `build_multi_engine_config` 里已被跳过；现在用每节点一个
    // 单引擎、经 mixed 入站发真实 HTTP 请求补齐结果。
    let udp = probe_udp_only_http(
        proxies,
        bin,
        timeout_ms,
        concurrency,
        task.on_http.clone(),
        cancel.clone(),
    )
    .await;
    for (i, probe) in udp.into_iter().enumerate() {
        if probe.http_latency.is_some() {
            out[i].http_latency = probe.http_latency;
        }
    }
    out
}

/// Probe UDP-only nodes (Hysteria2/TUIC/WireGuard) through a real HTTP request
/// on a one-node mihomo/sing-box mixed inbound.
///
/// mihomo's `/proxies/{name}/delay` returns 503 for Hysteria2 even when the
/// same node proxies a real request successfully. Using that API would mark
/// every UDP-only node dead; `with_engine` + `latency_via` exercises the actual
/// tunnel, which is the only verdict we can trust.
async fn probe_udp_only_http(
    proxies: &[Proxy],
    bin: &str,
    timeout_ms: u64,
    concurrency: usize,
    on_http: Option<Arc<dyn Fn(EngineProgress) + Send + Sync>>,
    cancel: Option<Arc<AtomicBool>>,
) -> Vec<EngineProbe> {
    let mut out: Vec<EngineProbe> = (0..proxies.len()).map(|_| EngineProbe::default()).collect();
    let sem = Arc::new(tokio::sync::Semaphore::new(
        concurrency.clamp(1, MAX_ENGINE_PROCESSES),
    ));
    let mut tasks = Vec::new();
    for (i, p) in proxies.iter().enumerate() {
        if !p.type_.is_udp_only() || !p.is_exportable() {
            continue;
        }
        let permit = tokio::select! {
            biased;
            result = sem.clone().acquire_owned() => result,
            _ = wait_for_cancel(cancel.clone()) => break,
        };
        let Ok(permit) = permit else {
            break;
        };
        let global = tokio::select! {
            biased;
            result = engine_process_sem().clone().acquire_owned() => result,
            _ = wait_for_cancel(cancel.clone()) => break,
        };
        let Ok(global) = global else {
            break;
        };
        if is_cancelled(&cancel) {
            break;
        }
        let p = p.clone();
        let bin = bin.to_string();
        let hooks = ProbeHooks {
            on_http: on_http.clone(),
            on_bw: None,
            cancel: cancel.clone(),
        };
        tasks.push(tokio::spawn(async move {
            let _permit = permit;
            let _global = global;
            (
                i,
                probe_one(
                    p,
                    bin,
                    timeout_ms,
                    timeout_ms,
                    ProbePlan {
                        http_latency: true,
                        ..Default::default()
                    },
                    hooks,
                )
                .await,
            )
        }));
    }
    for task in tasks {
        match task.await {
            Ok((i, probe)) => out[i] = probe,
            Err(e) => eprintln!("[engine] UDP-only 探测任务异常结束: {e}"),
        }
    }
    out
}

/// 单批（≤ `SHARED_BATCH_SIZE` 个节点）用一个 engine 进程测完 HTTP 延迟。
/// 由 `probe_all_shared` 分批调用；`out` 顺序与传入的 `proxies` 一致。
async fn probe_shared_batch(task: ProbeTask<'_>) -> (Vec<EngineProbe>, bool) {
    let ProbeTask {
        proxies,
        bin,
        timeout_ms,
        bandwidth_timeout_ms: _,
        concurrency: _,
        plan: _,
        on_http,
        on_bw: _,
        cancel,
    } = task;

    let mut out: Vec<EngineProbe> = (0..proxies.len()).map(|_| EngineProbe::default()).collect();

    if !std::path::Path::new(bin).exists() || proxies.is_empty() {
        return (out, false);
    }
    let kind = match engine_kind(bin) {
        Ok(EngineKind::Mihomo) => EngineKind::Mihomo,
        Ok(EngineKind::SingBox) => return (out, false),
        Err(error) => {
            eprintln!("[engine] {error}");
            return (out, false);
        }
    };

    // 两个端口一起申请：`mixed-port` 与 `external-controller` 撞号会让 mihomo
    // 直接启动失败，整批节点静默回落 TCP（见 `alloc_ports` 的说明）。
    let ports = match alloc_ports(2) {
        Some(p) => p,
        None => return (out, false),
    };
    let port = ports.0[0];
    let ctrl_port = ports.0[1];

    let (cfg, names) = build_multi_engine_config(proxies, port, ctrl_port);
    // 整批节点引擎都无法表示（不可导出）时不必启动进程。
    if names.iter().all(|n| n.is_none()) {
        return (out, false);
    }

    let seq = ENGINE_DIR_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "subhub-engine-shared-{}-{}-{}",
        std::process::id(),
        port,
        seq
    ));
    let _ = std::fs::create_dir_all(&dir);
    let cfg_path = dir.join("config.yaml");
    {
        let mut file = match std::fs::File::create(&cfg_path) {
            Ok(f) => f,
            Err(_) => return (out, false),
        };
        let _ = file.write_all(cfg.as_bytes());
    }

    let mut cmd = Command::new(bin);
    for arg in engine_args(kind, &cfg_path) {
        cmd.arg(arg);
    }
    cmd.stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let t_spawn = Instant::now();
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[engine] 启动 engine 失败: {e}");
            let _ = std::fs::remove_dir_all(&dir);
            return (out, false);
        }
    };
    // RAII：无论从哪个分支返回，进程与临时目录都会被清理。
    let mut guard = EngineGuard {
        child,
        dir: dir.clone(),
    };
    if is_cancelled(&cancel) {
        return (out, false);
    }

    // 引擎起不来 / 端口没开是**基础设施故障**，与「这个节点不通」是两件事。
    // 这里返回的整批 `None` 会被 `persist_results` 当作「本轮没跑引擎」处理
    // （只降级不升级），所以不会把死节点标绿；但如果日志里只有「未就绪」一行，
    // 用户看到的就是「全部节点变成未实测」，无从判断是引擎坏了还是订阅坏了。
    if !engine_ready(
        &mut guard.child,
        port,
        Duration::from_millis(15000),
        cancel.clone(),
    )
    .await
    {
        eprintln!(
            "[engine] mixed-port {port} 未就绪 —— 本批 {} 个节点未做引擎实测（引擎故障，非节点不通）",
            proxies.len()
        );
        return (out, false);
    }
    if !engine_ready(
        &mut guard.child,
        ctrl_port,
        Duration::from_millis(15000),
        cancel.clone(),
    )
    .await
    {
        eprintln!(
            "[engine] external-controller {ctrl_port} 未就绪 —— 本批 {} 个节点未做引擎实测（引擎故障，非节点不通）",
            proxies.len()
        );
        return (out, false);
    }
    eprintln!(
        "[engine][perf] 批 {} 节点: mihomo 启动+就绪 {:.1}s",
        proxies.len(),
        t_spawn.elapsed().as_secs_f64()
    );

    // delay 是单个 HTTP 往返，超时沿用存活探测下限；它只是异常时的上限。
    // `.no_proxy()` 必须：这个 client 只用于调本机 mihomo 的 External
    // Controller API（127.0.0.1:{ctrl_port}），绝不能走系统代理。reqwest
    // 默认读 HTTP_PROXY / HTTPS_PROXY 环境变量，若用户手动设了（或被其他
    // 工具注入），localhost API 调用会被劫持到系统代理 → 请求发到 Clash
    // Verge:7890 → 形成无意义的代理环路，测速全超时。
    let probe_timeout = timeout_ms.max(HTTP_PROBE_MIN_TIMEOUT_MS);
    let client = match reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(probe_timeout + 2000))
        .build()
    {
        Ok(c) => c,
        Err(_) => return (out, false),
    };

    // 注意：曾在此处加过「预热」（先探测批内第一个节点并丢弃结果），实测
    // **无效且拖慢** —— 100 节点对照：并发 64 有重试时，无预热 48 通过/26s，
    // 有预热 49 通过/35s（并发 8 时甚至从 43 掉到 41）。冷启动成本已被
    // `delay_via_api` 自身的重试覆盖，预热只是重复付一次代价。
    // 并发问询 delay API：mihomo 内部对同一进程的测速请求会排队，但并发投递
    // 能让慢节点不阻塞队首之后的快节点。
    // 这里**不用** MAX_ENGINE_PROCESSES：那个常量限制的是 OS 进程数，而此处
    // 并发的是同一进程内的 HTTP 请求（mihomo 用 goroutine 处理，不受 4 影响）。
    // 沿用 4 会让 100 节点/批 × 数十批的全量测速慢到不可接受。
    let sem = Arc::new(tokio::sync::Semaphore::new(SHARED_BATCH_CONCURRENCY));
    let mut tasks = Vec::new();
    for (i, name_opt) in names.iter().enumerate() {
        if is_cancelled(&cancel) {
            break;
        }
        let Some(name) = name_opt.clone() else {
            continue;
        };
        let permit = tokio::select! {
            biased;
            result = sem.clone().acquire_owned() => result,
            _ = wait_for_cancel(cancel.clone()) => break,
        };
        let Ok(permit) = permit else {
            break;
        };
        if is_cancelled(&cancel) {
            break;
        }
        let client = client.clone();
        let target = subhub_core::resources::ALIVE_TARGET.to_string();
        let fp = proxies[i].fingerprint();
        let disp_name = proxies[i].name.clone();
        let disp_server = proxies[i].server.clone();
        tasks.push(tokio::spawn(async move {
            let _permit = permit;
            let res = delay_via_api(&client, ctrl_port, &name, &target, probe_timeout).await;
            (i, fp, disp_name, disp_server, res)
        }));
    }

    let t_probe = Instant::now();
    let mut ok_cnt = 0usize;
    let mut tasks = tasks.into_iter().enumerate();
    while let Some((j, mut t)) = tasks.next() {
        let completed = tokio::select! {
            biased;
            _ = wait_for_cancel(cancel.clone()) => {
                t.abort();
                for (_, remaining) in tasks {
                    remaining.abort();
                }
                break;
            }
            result = &mut t => result,
        };
        let (i, fp, disp_name, disp_server, res) = match completed {
            Ok(v) => v,
            // 任务 panic / 被取消：仍要发一个进度事件，否则前端那一行永远停在
            // 「未实测」并且日志里没有任何线索（旧写法是 `if let Ok(..)` 静默跳过）。
            Err(e) => {
                eprintln!("[engine] delay 任务 {j} 异常结束: {e}");
                continue;
            }
        };
        if res.is_some() {
            ok_cnt += 1;
        }
        out[i].http_latency = Some(res);
        if let Some(cb) = &on_http {
            cb(EngineProgress {
                fingerprint: fp,
                name: disp_name,
                server: disp_server,
                http_latency: out[i].http_latency,
            });
        }
    }
    eprintln!(
        "[engine][perf] 批 {} 节点: delay 探测 {:.1}s，通过 {}/{}",
        proxies.len(),
        t_probe.elapsed().as_secs_f64(),
        ok_cnt,
        proxies.len()
    );
    (out, true)
}

/// 用 Clash External Controller 的 `/proxies/{name}/delay` 测该节点到 `target`
/// 的 HTTP 往返延迟（ms）。`None` = 不通。
///
/// mihomo 在节点不可用 / 超时时返回 `delay: 0`，必须视为失败，否则会把死节点
/// 记成「0ms 可用」。这与 `latency_via` 判定标准一致：拿到真实往返才算通。
async fn delay_via_api(
    client: &reqwest::Client,
    ctrl_port: u16,
    node_name: &str,
    target: &str,
    timeout_ms: u64,
) -> Option<u64> {
    use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
    let enc_name = utf8_percent_encode(node_name, NON_ALPHANUMERIC).to_string();
    let enc_url = utf8_percent_encode(target, NON_ALPHANUMERIC).to_string();
    let url = format!(
        "http://127.0.0.1:{}/proxies/{}/delay?url={}&timeout={}",
        ctrl_port, enc_name, enc_url, timeout_ms
    );
    // 区分两类失败，**只有前者才重试**（这是曾经改错又改回来的关键点）：
    //
    // 1. mihomo 给出**明确结论**：HTTP 200 + 响应体含 `delay` 字段。
    //    - `delay > 0` → 通，返回延迟
    //    - `delay == 0` → 节点确凿不通（不可达/被拒），**不重试**
    // 2. mihomo **没能完成探测**：HTTP 503 / 504，响应体是
    //    `{"message": "..."}`（如 `Timeout`）而**没有** `delay` 字段。
    //    这是瞬时故障（engine 冷启动未就绪、首个请求撞上初始化窗口、偶发
    //    抖动），**必须重试**——实测同一节点首次 504、第二次即返回
    //    `delay: 524`。
    //
    // 曾用 `j.get("delay").unwrap_or(0)` 把两类混为一谈：504 的响应体没有
    // delay 字段，被 `unwrap_or(0)` 当成「节点不通」直接返回 None 且**不重试**，
    // 导致冷启动/抖动节点被大规模误判为死节点（严重假阴性）。判据必须是
    // 「delay 字段**是否存在**」，而不是「取值是否为 0」。
    for attempt in 0..DELAY_API_MAX_ATTEMPTS {
        match client.get(&url).send().await {
            Ok(r) => {
                let status = r.status();
                match r.json::<serde_json::Value>().await {
                    Ok(j) => {
                        // 只有 mihomo 真正给出了 delay 结论才定论。
                        if let Some(d) = j.get("delay").and_then(|v| v.as_u64()) {
                            return if d > 0 { Some(d) } else { None };
                        }
                        if attempt + 1 == DELAY_API_MAX_ATTEMPTS {
                            eprintln!(
                                "[engine] delay 探测失败 ({node_name}): HTTP {status} {j}，已重试 {DELAY_API_MAX_ATTEMPTS} 次"
                            );
                        }
                    }
                    Err(e) => eprintln!("[engine] delay 响应解析失败 ({node_name}): {e}"),
                }
            }
            Err(e) => eprintln!("[engine] delay 请求失败 ({node_name}): {e}"),
        }
        if attempt + 1 < DELAY_API_MAX_ATTEMPTS {
            tokio::time::sleep(Duration::from_millis(DELAY_API_RETRY_BACKOFF_MS)).await;
        }
    }
    None
}

/// 构建「单实例多节点」config：整批节点塞进同一个 engine 进程，并开启
/// External Controller 供逐个调 `/proxies/{name}/delay` 测延迟。
///
/// 返回 `(config, names)`，`names[i]` 是 `proxies[i]` 在 config 中的唯一名字；
/// 不可导出（引擎无法表示）的节点为 `None`，引擎测不了、保持 TCP 结果。
fn build_multi_engine_config(
    proxies: &[Proxy],
    port: u16,
    ctrl_port: u16,
) -> (String, Vec<Option<String>>) {
    let mut cfg = String::new();
    use std::fmt::Write as _;
    let _ = writeln!(cfg, "mixed-port: {port}");
    let _ = writeln!(cfg, "external-controller: 127.0.0.1:{ctrl_port}");
    // rule 模式 + MATCH,PROXY 强制所有流量经被测节点转发（global 会直连绕过代理）。
    let _ = writeln!(cfg, "mode: rule");
    let _ = writeln!(cfg, "log-level: warning");
    let _ = writeln!(cfg, "dns:");
    let _ = writeln!(cfg, "  enable: true");
    let _ = writeln!(cfg, "  ipv6: false");
    let _ = writeln!(cfg, "  enhanced-mode: normal");
    let _ = writeln!(cfg, "  nameserver:");
    let _ = writeln!(cfg, "    - 223.5.5.5");
    let _ = writeln!(cfg, "    - 119.29.29.29");

    let mut names: Vec<Option<String>> = Vec::with_capacity(proxies.len());
    let mut used: HashSet<String> = HashSet::new();
    let mut bodies: Vec<String> = Vec::new();
    let mut group: Vec<String> = Vec::new();

    for p in proxies {
        if !p.is_exportable() {
            names.push(None);
            continue;
        }
        // QUIC/UDP-only 协议不能走 mihomo 的 `/proxies/{name}/delay`：
        // 实测 1.19.29 / 1.19.31 对 Hysteria2 一律返回 503
        // `An error occurred in the delay test`，而同一节点的 mixed-port
        // 真实 HTTP 请求是 204。把它们排除出共享批次，改由
        // `probe_udp_only_http` 每节点单引擎真实请求判定。
        if p.type_.is_udp_only() {
            names.push(None);
            continue;
        }
        // mihomo 的 /proxies/{name} 按**名字**寻址，重名节点会互相覆盖，
        // 导致测出来的延迟张冠李戴。给重名节点加 "#N" 后缀保证唯一。
        let mut name = p.name.clone();
        if used.contains(&name) {
            let mut i = 2;
            loop {
                let cand = format!("{} #{}", p.name, i);
                if !used.contains(&cand) {
                    name = cand;
                    break;
                }
                i += 1;
            }
        }
        used.insert(name.clone());

        let node = to_clash_meta(std::slice::from_ref(p));
        let body = node.trim_start_matches("proxies:").trim_start().to_string();
        bodies.push(replace_node_name(&body, &name));
        group.push(escape_yaml_scalar(&name));
        names.push(Some(name));
    }

    let _ = writeln!(cfg, "proxies:");
    for b in &bodies {
        let _ = writeln!(cfg, "{b}");
    }
    let _ = writeln!(cfg, "proxy-groups:");
    let _ = writeln!(cfg, "  - name: PROXY");
    let _ = writeln!(cfg, "    type: select");
    let _ = writeln!(cfg, "    proxies: [{}]", group.join(", "));
    let _ = writeln!(cfg, "rules:");
    let _ = writeln!(cfg, "  - MATCH,PROXY");

    (cfg, names)
}

/// 把 `to_clash_meta` 生成的节点 YAML 首行 `name:` 字段换成唯一名。
/// 重名节点必须改名，否则 mihomo 的 /proxies/{name} 会互相覆盖。
fn replace_node_name(body: &str, new_name: &str) -> String {
    let escaped = escape_yaml_scalar(new_name);
    match body.find("name:") {
        Some(pos) => {
            let line_end = body[pos..]
                .find('\n')
                .map(|i| pos + i)
                .unwrap_or(body.len());
            format!("{}name: {}{}", &body[..pos], escaped, &body[line_end..])
        }
        None => body.to_string(),
    }
}

pub async fn probe_all(task: ProbeTask<'_>) -> Vec<EngineProbe> {
    // 测速主路径（只测 HTTP 延迟）走单实例：一个 engine 进程测完整批节点。
    // 带宽 / 出口地区 / 解锁需要经指定节点发自定义请求，仍用每节点一进程。
    if is_http_only(task.plan) && engine_kind(task.bin).is_ok_and(|kind| kind == EngineKind::Mihomo)
    {
        return probe_all_shared(task).await;
    }
    // 先解构：tokio::spawn 要求 future 为 'static，不能在任务内借用 task 的引用字段。
    let ProbeTask {
        proxies,
        bin,
        timeout_ms,
        bandwidth_timeout_ms,
        concurrency,
        plan,
        on_http,
        on_bw,
        cancel,
    } = task;

    if !std::path::Path::new(bin).exists() {
        return (0..proxies.len()).map(|_| EngineProbe::default()).collect();
    }

    let sem = Arc::new(tokio::sync::Semaphore::new(
        concurrency.clamp(1, MAX_ENGINE_PROCESSES),
    ));
    let mut tasks = Vec::new();
    for p in proxies {
        if is_cancelled(&cancel) {
            break;
        }
        let permit = tokio::select! {
            biased;
            result = sem.clone().acquire_owned() => result,
            _ = wait_for_cancel(cancel.clone()) => break,
        };
        let Ok(permit) = permit else {
            break;
        };
        // 全局上限：局部信号量只约束本次调用，「测速 / 出口地区 / 解锁」并发触发时
        // 存活的引擎进程会成倍超过注释承诺的硬上限，正是「SubHub 测速期间同机的
        // Clash Verge 网络异常」的成因之一。
        let global = tokio::select! {
            biased;
            result = engine_process_sem().clone().acquire_owned() => result,
            _ = wait_for_cancel(cancel.clone()) => break,
        };
        let Ok(global) = global else {
            break;
        };
        if is_cancelled(&cancel) {
            break;
        }
        let p = p.clone();
        let bin = bin.to_string();
        let hooks = ProbeHooks {
            on_http: on_http.clone(),
            on_bw: on_bw.clone(),
            cancel: cancel.clone(),
        };
        tasks.push(tokio::spawn(async move {
            let _permit = permit;
            let _global = global;
            probe_one(p, bin, timeout_ms, bandwidth_timeout_ms, plan, hooks).await
        }));
    }

    let mut out = Vec::with_capacity(proxies.len());

    for (i, t) in tasks.into_iter().enumerate() {
        out.push(match t.await {
            Ok(v) => v,
            // 任务 panic / 被取消：不静默给一个空结果，否则该节点在 SSE 进度里
            // 永远不更新（前端那一行就此卡住），日志里也查不到线索。
            Err(e) => {
                eprintln!("[engine] 节点 {i} 的探测任务异常结束（未更新结果）: {e}");
                EngineProbe::default()
            }
        });
    }

    // 任务数可能少于节点数（拿不到信号量时提前 break），补齐到同序同长，
    // 调用方按 `out[i]` ↔ `proxies[i]` 对齐。
    while out.len() < proxies.len() {
        out.push(EngineProbe::default());
    }
    out
}

/// 经代理完成一次「真实 HTTP 探测」需要：mihomo 建隧道 + 节点侧 TLS/ws 握手 +
/// 请求 gstatic 并返回。慢节点上这一串常需数秒，而 UI 传入的 `timeout_ms`
/// 默认只有 4s —— 直接拿它当上限，会让大量其实可用的节点在握手阶段就被判超时，
/// 统一回落成 502 /「未实测」（这正是此前 204 探测全军覆没、节点清一色
/// 「可用·未实测」的主因）。这里给存活探测一个 8s 下限；它只是异常时的上限，
/// 不会影响本就快速返回的探测，也不会拖快节点。
const HTTP_PROBE_MIN_TIMEOUT_MS: u64 = 8_000;

/// `/proxies/{name}/delay` 在共享批次冷启动或 64 并发时偶尔返回 503/504，
/// 这是引擎排队/初始化，不是节点结论。给这类“没有 delay 字段”的响应多留
/// 几次重试；`delay == 0` 仍是节点侧明确失败，不进入慢重试。
const DELAY_API_MAX_ATTEMPTS: usize = 5;
const DELAY_API_RETRY_BACKOFF_MS: u64 = 500;

/// 拉起一次 engine，在同一进程/连接内完成 `plan` 要求的全部探测。
async fn probe_one(
    p: Proxy,
    bin: String,
    timeout_ms: u64,
    bandwidth_timeout_ms: u64,
    plan: ProbePlan,
    hooks: ProbeHooks,
) -> EngineProbe {
    let ProbeHooks {
        on_http,
        on_bw,
        cancel,
    } = hooks;
    let name = p.name.clone();
    let fp = p.fingerprint();
    let server = p.server.clone();
    // client 超时取本节点所需探测项的最大值：带宽下载需要长超时，而它只是异常时
    // 的上限，不会拖慢本就快速返回的存活 / geo / 解锁探测。
    let client_timeout_ms = if plan.bandwidth {
        timeout_ms.max(bandwidth_timeout_ms)
    } else {
        timeout_ms.max(HTTP_PROBE_MIN_TIMEOUT_MS)
    };
    with_engine(&p, &bin, client_timeout_ms, cancel, |c| async move {
        let mut out = EngineProbe::default();
        if plan.http_latency {
            out.http_latency = Some(latency_via(&c).await);
            if let Some(cb) = &on_http {
                cb(EngineProgress {
                    fingerprint: fp.clone(),
                    name: name.clone(),
                    server: server.clone(),
                    http_latency: out.http_latency,
                });
            }
        }
        if plan.bandwidth {
            out.bandwidth = Some(bandwidth_via(&c, &name).await);
            if let Some(cb) = &on_bw {
                cb(name.clone());
            }
        }
        if plan.country {
            out.country = country_via(&c).await;
        }
        if plan.unlock {
            out.unlock = subhub_core::model::ProxyUnlock {
                services: unlock_via(&c).await,
            };
        }
        out
    })
    .await
    .unwrap_or_default()
}

/// 探测 HTTP 存活延迟（ms）。单次探测对刚拉起的引擎/冷连接偶发瞬时超时，会造成
/// 「一轮可用一轮不可用」的翻转，故同一引擎实例内重试一次（复用同一 client，
/// 不再拉进程）以消除瞬时假阴性。
async fn latency_via(client: &reqwest::Client) -> Option<u64> {
    // mihomo 端口就绪（engine_ready）并不等于内部已完成初始化：刚拉起时发出的
    // 首个请求常撞上未就绪窗口，表现为 502 / 连接被强制关闭。手动复现时同一个
    // 节点「引擎内立刻探测失败、等几秒后探测成功（204）」，差异正出自这里。
    // 故失败后退避再试，最多 3 次：只拖慢本来就会失败的节点，成功的节点不受影响。
    for attempt in 0..3 {
        let start = Instant::now();
        match client
            .get(subhub_core::resources::ALIVE_TARGET)
            .send()
            .await
        {
            Ok(resp) => {
                let code = resp.status().as_u16();
                // 只认 gstatic 的标准 204。曾经放宽到 2xx/3xx，结果把
                // 「HTTP 能回 400 / 被出口拦截」的节点也算成可用：面板显示绿，
                // 用户浏览器走 HTTPS 却打不开。代理是否真的能上网，必须用
                // HTTPS + 204 这条完整链路证明；200/3xx 不构成证明，4xx/5xx
                // 更不能。异常码打到 stderr，便于定位节点出口的真实行为。
                if code == subhub_core::resources::ALIVE_EXPECT_CODE {
                    return Some(start.elapsed().as_millis() as u64);
                }
                eprintln!("[engine] 204 探测返回异常状态码: {code}");
            }
            Err(e) => eprintln!("[engine] 204 探测请求失败: {e}"),
        }
        if attempt < 2 {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
    None
}

/// 实测下载带宽（字节/秒）。跨多个候选端点逐级回退：每个端点先试一次，失败再试一次
/// （复用同一 client，不再拉进程），仍失败则换更小的分片，这样能在节点对大流量掐断
/// 时仍借助小分片产出真实测速，而不是静默 `None`。
async fn bandwidth_via(client: &reqwest::Client, name: &str) -> Option<f64> {
    let mut last_err: Option<String> = None;
    for url in subhub_core::resources::SPEED_DOWNLOAD_URLS {
        for attempt in 0..2 {
            let start = Instant::now();
            match client.get(*url).send().await {
                Ok(resp) => match resp.bytes().await {
                    Ok(bytes) => {
                        let secs = start.elapsed().as_secs_f64();
                        if secs > 0.0 && !bytes.is_empty() {
                            return Some(bytes.len() as f64 / secs);
                        }
                        last_err = Some(format!(
                            "empty body ({} bytes in {:.2}s)",
                            bytes.len(),
                            secs
                        ));
                    }
                    Err(e) => {
                        last_err = Some(format!("body read error: {e}"));
                        eprintln!(
                            "[bw] {} shard={} attempt={} body_err={}",
                            name, url, attempt, e
                        );
                    }
                },
                Err(e) => {
                    last_err = Some(format!("request error: {e}"));
                    eprintln!(
                        "[bw] {} shard={} attempt={} req_err={}",
                        name, url, attempt, e
                    );
                }
            }
        }
    }
    eprintln!("[bw] {} all shards failed: {:?}", name, last_err);
    None
}

/// 依次询问各 geo-IP channel，取第一个能解析出 2 字母国家码的响应。
async fn country_via(client: &reqwest::Client) -> Option<String> {
    for ch in subhub_core::resources::GEO_CHANNELS {
        if let Ok(r) = client.get(ch.url).send().await {
            if let Ok(body) = r.text().await {
                if let Some(cc) = subhub_core::resources::extract_country(&body) {
                    return Some(cc);
                }
            }
        }
    }
    None
}

/// 逐个流媒体服务探测解锁状态（BestSub `checker/tiktok.go` 风格）。
async fn unlock_via(
    client: &reqwest::Client,
) -> BTreeMap<String, subhub_core::model::UnlockResult> {
    let mut services: BTreeMap<String, subhub_core::model::UnlockResult> = BTreeMap::new();

    for svc in subhub_core::resources::STREAM_SERVICES {
        let u = match client.get(svc.url).send().await {
            Ok(r) => {
                let status = r.status().as_u16();

                match r.text().await {
                    Ok(body) => svc.detect.classify(status, &body),

                    Err(_) => subhub_core::model::UnlockResult {
                        status: "failed".into(),

                        region: None,
                    },
                }
            }

            Err(_) => subhub_core::model::UnlockResult {
                status: "failed".into(),

                region: None,
            },
        };

        services.insert(svc.id.to_string(), u);
    }

    services
}

/// Detect the outbound exit-country of each proxy (BestSub `country` pattern):
/// spin up the engine per proxy and ask the geo-IP channels for the exit IP's
/// country code. Returns `Option<String>` (2-letter code) per proxy, in input
/// order. `None` = engine missing / proxy dead / all channels failed.
pub async fn detect_outbound_country(
    proxies: &[Proxy],

    bin: &str,

    timeout_ms: u64,
    concurrency: usize,
) -> Vec<Option<String>> {
    probe_all(ProbeTask {
        proxies,
        bin,
        timeout_ms,
        bandwidth_timeout_ms: timeout_ms,
        concurrency,
        plan: ProbePlan {
            country: true,
            ..Default::default()
        },
        on_http: None,
        on_bw: None,
        cancel: None,
    })
    .await
    .into_iter()
    .map(|p| p.country)
    .collect()
}

/// Streaming-unlock matrix for each proxy (BestSub `checker/tiktok.go` style,
/// extended with Netflix/Disney/YouTube/ChatGPT). Returns a `ProxyUnlock` per
/// proxy, in input order. The map is empty when the engine is missing.
pub async fn detect_unlock(
    proxies: &[Proxy],

    bin: &str,

    timeout_ms: u64,
    concurrency: usize,
) -> Vec<subhub_core::model::ProxyUnlock> {
    probe_all(ProbeTask {
        proxies,
        bin,
        timeout_ms,
        bandwidth_timeout_ms: timeout_ms,
        concurrency,
        plan: ProbePlan {
            unlock: true,
            ..Default::default()
        },
        on_http: None,
        on_bw: None,
        cancel: None,
    })
    .await
    .into_iter()
    .map(|p| p.unlock)
    .collect()
}

/// Safely embed an arbitrary string as a YAML double-quoted flow scalar.
/// Node names come from subscription data (attacker-influenced), so a name
/// containing `"` or a newline could otherwise break out of the
/// `proxy-groups: [..]` flow sequence and inject arbitrary engine config
/// (e.g. `allow-lan`, `external-controller` + `secret`, poisoned `hosts`).
/// Wrapping in double quotes and escaping the dangerous characters prevents
/// that while keeping the node name intact.
fn escape_yaml_scalar(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// 为单节点探测生成对应引擎的原生配置，暴露本机 HTTP/SOCKS5 混合入口。
fn build_engine_config(p: &Proxy, port: u16, kind: EngineKind) -> String {
    match kind {
        EngineKind::Mihomo => build_mihomo_config(p, port),
        EngineKind::SingBox => build_singbox_config(p, port),
    }
}

fn build_mihomo_config(p: &Proxy, port: u16) -> String {
    let node = to_clash_meta(std::slice::from_ref(p));

    // `to_clash_meta` wraps in `proxies:\n  - ...`; reuse only the indented node.

    let node_body = node.trim_start_matches("proxies:").trim_start().to_string();

    let mut cfg = String::new();
    use std::fmt::Write as _;
    let _ = writeln!(cfg, "mixed-port: {port}");
    // 用 `rule` 模式配合下方 `MATCH,PROXY` 规则，强制所有流量经 PROXY 组（即被测节点）
    // 转发。切勿改成 `global`：`global` 模式会忽略 rules、使用一个默认选为 DIRECT 的全局
    // 选择器，导致 mihomo 直接直连目标、不经代理节点——表现为「所有节点测速统一失败 /
    // 测不到带宽」，与 clash 能正常测速形成反差。
    let _ = writeln!(cfg, "mode: rule");
    // warning 而非 debug：全量测速会为每个节点拉起一个引擎进程，debug 级日志
    // 量随节点数线性爆炸（数千节点时日志刷屏且拖慢 IO）。warning 只在转发失败
    // 时输出，既保留「HTTP 探测为何失败」的关键线索，又不产生日常噪音。
    let _ = writeln!(cfg, "log-level: warning");
    // 引擎内需要解析「测速目标 / 节点 server」域名。缺少 dns 配置时 mihomo 对
    // 经代理的 HTTPS 目标建立隧道会失败（外层 reqwest 报 `error sending request`），
    // 导致所有带宽/存活探测连不上目标。显式配置公共 DNS 让隧道能正常建立。
    let _ = writeln!(cfg, "dns:");
    let _ = writeln!(cfg, "  enable: true");
    let _ = writeln!(cfg, "  ipv6: false");
    let _ = writeln!(cfg, "  enhanced-mode: normal");
    let _ = writeln!(cfg, "  nameserver:");
    let _ = writeln!(cfg, "    - 223.5.5.5");
    let _ = writeln!(cfg, "    - 119.29.29.29");
    let _ = writeln!(cfg, "proxies:");
    let _ = writeln!(cfg, "{node_body}");
    let _ = writeln!(cfg, "proxy-groups:");
    let _ = writeln!(cfg, "  - name: PROXY");
    let _ = writeln!(cfg, "    type: select");
    let _ = writeln!(cfg, "    proxies: [{}]", escape_yaml_scalar(&p.name));
    let _ = writeln!(cfg, "rules:");
    let _ = writeln!(cfg, "  - MATCH,PROXY");
    cfg
}

fn build_singbox_config(p: &Proxy, port: u16) -> String {
    let exported = to_singbox_json(std::slice::from_ref(p));
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(&exported) else {
        return String::new();
    };
    let Some(outbound) = value
        .get_mut("outbounds")
        .and_then(serde_json::Value::as_array_mut)
        .and_then(|outbounds| outbounds.first_mut())
    else {
        return String::new();
    };
    outbound["tag"] = serde_json::json!("PROXY");
    serde_json::json!({
        "log": { "level": "warning" },
        "inbounds": [{
            "type": "mixed",
            "listen": "127.0.0.1",
            "listen_port": port
        }],
        "outbounds": [outbound],
        "route": { "final": "PROXY" }
    })
    .to_string()
}

/// Kill any mihomo/sing-box processes whose command line references a
/// `subhub-engine` temp directory. Called once at server startup to reap
/// orphans left by a previous crash / force-kill (the `EngineGuard` RAII
/// only fires on normal exits; a `taskkill` without `/T` strands children).
///
/// Must be safe to call when zero such processes exist (the common case).
#[cfg(windows)]
pub fn cleanup_stale_engine_processes() {
    // PowerShell one-liner: find mihomo/clash/sing-box processes whose
    // CommandLine contains "subhub-engine", then force-stop each. Using
    // CommandLine (not just process name) avoids killing the user's own
    // Clash Verge / standalone mihomo that happens to share the binary.
    let server_pid = std::process::id();
    let ps = format!(
        "Get-CimInstance Win32_Process -Filter \"Name like '%mihomo%' or Name like '%clash%' or Name like '%sing-box%'\" | Where-Object {{ $_.CommandLine -like '*subhub-engine*' -and $_.ParentProcessId -ne {server_pid} }} | ForEach-Object {{ Stop-Process -Id $_.ProcessId -Force }}"
    );
    let _ = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    // Also sweep stale temp dirs (orphaned config dirs from crashed runs).
    // Only remove dirs older than 30 minutes: a speedtest engine started while
    // this background sweep runs must keep its freshly-created config dir.
    let prefix = "subhub-engine";
    if let Some(tmp) = std::env::temp_dir().to_str() {
        let sweep = format!(
            "Get-ChildItem -Path '{}' -Directory -Filter '{}*' -ErrorAction SilentlyContinue | Where-Object {{ $_.LastWriteTime -lt (Get-Date).AddMinutes(-30) }} | Remove-Item -Recurse -Force -ErrorAction SilentlyContinue",
            tmp, prefix
        );
        let _ = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &sweep])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

#[cfg(not(windows))]
pub fn cleanup_stale_engine_processes() {
    // On Unix, orphaned engine processes are reparented to init and will be
    // cleaned up by the OS. Stale temp dirs under /tmp are handled by tmpwatch.
}

/// Wait for the engine's listener to come up, but bail out the moment the
/// engine process *exits* on its own (crash / config error / wrong binary).
/// Without this, a misconfigured or incompatible engine would make every node
/// wait the full `wait_port` timeout before failing, so a 200-node speedtest
/// against a broken engine looks frozen ("tested 10 then nothing happens").
/// Returning early turns that into a fast stream of `None` results.
async fn engine_ready(
    child: &mut Child,
    port: u16,
    timeout: Duration,
    cancel: Option<Arc<AtomicBool>>,
) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if is_cancelled(&cancel) || child.try_wait().ok().flatten().is_some() {
            return false;
        }
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return true;
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
            _ = wait_for_cancel(cancel.clone()) => return false,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::escape_yaml_scalar;

    #[tokio::test]
    async fn cancellation_interrupts_an_in_flight_probe() {
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let waiter = tokio::spawn({
            let cancel = cancel.clone();
            async move { super::await_with_cancel(Some(cancel), std::future::pending::<u8>()).await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        let result = tokio::time::timeout(std::time::Duration::from_millis(200), waiter)
            .await
            .expect("取消等待不应卡住")
            .unwrap();
        assert_eq!(result, None);
    }

    #[tokio::test]
    async fn cancellation_interrupts_engine_startup_wait() {
        let mut child = if cfg!(windows) {
            let mut command = std::process::Command::new("ping");
            command.args(["-t", "127.0.0.1"]);
            command
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap()
        } else {
            std::process::Command::new("sleep")
                .arg("30")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap()
        };
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let ready = tokio::time::timeout(
            std::time::Duration::from_millis(200),
            super::engine_ready(
                &mut child,
                9,
                std::time::Duration::from_secs(15),
                Some(cancel),
            ),
        )
        .await
        .expect("启动等待应响应取消");
        assert!(!ready);
        let _ = child.kill();
        let _ = child.wait();
    }

    #[tokio::test]
    #[ignore = "requires SUBHUB_TEST_ENGINE_BIN and a real engine binary"]
    async fn cancellation_kills_a_real_running_engine() {
        let bin = std::env::var("SUBHUB_TEST_ENGINE_BIN").expect("real engine path");
        let kind = std::env::var("SUBHUB_ENGINE_TYPE").unwrap_or_else(|_| "sing-box".into());
        let expected = super::parse_engine_type(&kind).unwrap();
        // 这个用例验证的是“真实引擎进程能被取消杀掉”，mihomo 和 sing-box
        // 都该覆盖；环境变量必须和二进制实际类型一致，避免拿 sing-box 参数
        // 去启动 mihomo 后把启动失败误判成取消失败。
        assert_eq!(
            expected,
            super::engine_kind(&bin).unwrap(),
            "SUBHUB_ENGINE_TYPE 与 SUBHUB_TEST_ENGINE_BIN 不匹配"
        );
        let mut proxy = subhub_core::Proxy::new(
            "cancel-fixture".into(),
            subhub_core::ProxyType::Ss,
            "127.0.0.1".into(),
            9,
        );
        proxy.method = Some("aes-128-gcm".into());
        proxy.password = Some("fixture-password".into());
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let started = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let task_cancel = cancel.clone();
        let task_started = started.clone();
        let task = tokio::spawn(async move {
            super::with_engine(&proxy, &bin, 1000, Some(task_cancel), move |_| {
                let started = task_started.clone();
                async move {
                    started.store(true, std::sync::atomic::Ordering::Relaxed);
                    std::future::pending::<()>().await
                }
            })
            .await
        });
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            while !started.load(std::sync::atomic::Ordering::Relaxed) {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("engine did not reach the in-flight probe");
        let start = std::time::Instant::now();
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        let result = tokio::time::timeout(std::time::Duration::from_secs(2), task)
            .await
            .expect("cancellation did not stop the running engine promptly");
        assert_eq!(result.unwrap(), None);
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn escape_yaml_scalar_quotes_and_escapes() {
        // Plain name: wrapped in quotes, unchanged otherwise.
        assert_eq!(escape_yaml_scalar("My Node"), "\"My Node\"");
        // A name containing a double quote must be escaped, not break out of
        // the flow sequence (this is the N1 injection vector).
        assert_eq!(escape_yaml_scalar("ev\""), "\"ev\\\"\"");
        // A newline must be escaped, otherwise it would start a new YAML line
        // and let a crafted name inject arbitrary config.
        assert_eq!(escape_yaml_scalar("a\nb"), "\"a\\nb\"");
        // A backslash must be escaped so it isn't read as an escape sequence.
        assert_eq!(escape_yaml_scalar("a\\b"), "\"a\\\\b\"");
        // A realistic injection attempt: try to close the scalar and add a
        // malicious `allow-lan` key. The whole thing stays inside one quoted
        // scalar, so it can never become a second YAML key.
        let evil = "x\"\nallow-lan: true";
        let got = escape_yaml_scalar(evil);
        assert!(got.starts_with('"'), "must stay quoted");
        assert!(got.ends_with('"'), "must stay quoted");
        assert!(!got.contains("\nallow-lan"), "injection must be escaped");
    }

    #[test]
    fn build_engine_config_routes_through_proxy_via_rule_mode() {
        // 关键修复验证：engine 配置必须用 rule 模式 + MATCH,PROXY，强制流量经
        // 被测节点转发。global 模式会让 mihomo 直连目标、不经代理（表现为所有
        // 节点测速统一失败 / 测不到带宽），与 clash 能正常测速形成反差。
        let mut p = subhub_core::model::Proxy::new(
            "n1".into(),
            subhub_core::model::ProxyType::Vless,
            "example.com".into(),
            443,
        );
        p.uuid = Some("u".into());
        let cfg = super::build_engine_config(&p, 12345, super::EngineKind::Mihomo);
        assert!(cfg.contains("mode: rule"), "必须使用 rule 模式而非 global");
        assert!(
            !cfg.contains("mode: global"),
            "禁止 global 模式（会直连绕过代理）"
        );
        assert!(cfg.contains("MATCH,PROXY"), "必须将所有流量经 PROXY 组转发");
        assert!(cfg.contains("mixed-port: 12345"));
        assert!(cfg.contains("proxies:"));
        assert!(cfg.contains("example.com"));
    }

    #[test]
    fn singbox_engine_config_uses_native_json_and_mixed_inbound() {
        let mut proxy = subhub_core::model::Proxy::new(
            "sb".into(),
            subhub_core::model::ProxyType::Vless,
            "singbox.example".into(),
            443,
        );
        proxy.uuid = Some("u".into());
        let config = super::build_engine_config(&proxy, 12345, super::EngineKind::SingBox);
        let value: serde_json::Value = serde_json::from_str(&config).unwrap();
        assert_eq!(value["inbounds"][0]["type"], "mixed");
        assert_eq!(value["inbounds"][0]["listen"], "127.0.0.1");
        assert_eq!(value["inbounds"][0]["listen_port"], 12345);
        assert_eq!(value["outbounds"][0]["type"], "vless");
        assert_eq!(value["outbounds"][0]["tag"], "PROXY");
        assert_eq!(value["route"]["final"], "PROXY");
    }

    #[test]
    fn singbox_engine_args_include_run_subcommand() {
        let args = super::engine_args(
            super::EngineKind::SingBox,
            std::path::Path::new("config.json"),
        );
        let args: Vec<_> = args.iter().map(|arg| arg.to_string_lossy()).collect();
        assert_eq!(args, ["run", "-c", "config.json"]);
    }

    #[test]
    fn engine_is_runnable_requires_an_existing_file() {
        assert!(super::engine_is_runnable(
            &std::env::current_exe().unwrap().to_string_lossy()
        ));
        assert!(!super::engine_is_runnable("missing-engine.exe"));
    }

    #[test]
    fn engine_kind_matches_binary_name() {
        assert_eq!(
            super::engine_kind("sing-box.exe").unwrap(),
            super::EngineKind::SingBox
        );
        assert_eq!(
            super::engine_kind("verge-mihomo.exe").unwrap(),
            super::EngineKind::Mihomo
        );
        assert_eq!(
            super::engine_kind("C:/sing-box-tools/mihomo.exe").unwrap(),
            super::EngineKind::Mihomo
        );
        assert_eq!(
            super::parse_engine_type("sing-box").unwrap(),
            super::EngineKind::SingBox
        );
        assert!(super::parse_engine_type("unknown").is_err());
    }
}
