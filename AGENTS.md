# SubHub — 项目入口（给 AI Agent）

订阅聚合 + 测速 + 多格式导出工具：Rust 核心（解析/算子/测速/导出）+ axum WebUI +
Tauri v2 桌面壳。

## 怎么跑

- WebUI 调试：`cargo run -p subhub-server` → `http://127.0.0.1:3005`
- 桌面端：`cargo run -p subhub-app`（系统托盘常驻）
- 发布：`cargo build --release -p subhub-app` → `target/release/subhub-app.exe`
- 端口 3005（`SUBHUB_PORT` 覆盖）；SQLite `data/subhub.db` （`SUBHUB_DB`
  覆盖）；测速引擎 `SUBHUB_ENGINE_BIN`
- **仓库是 public：任何带 token
  的订阅地址、面板分享链接、Gist/代理凭据一律不得提交**（含一次性脚本与测试用例——`docs/test_subhub.py`
  只用
  `127.0.0.1` + 占位密码）。真实订阅列表只留在本地 DB 与本地脚本里；需要保留带凭据的一次性脚本，放
  `local/`（已 gitignore），不要放 `docs/`。
- **用户报障原文复制进测试 / 文档前必须先脱敏**：主机名换成
  `*.example.com`、凭据换成全零 uuid 或占位串。AnyTLS
  夹具就踩过这个坑——直接把用户在用节点的密码和真实域名写进了断言，事后要重写历史才能抹掉。

## 不踩坑的硬规则（改前必读）

- **用户实际跑的是 `subhub-app.exe`（Tauri 内嵌 server），不是
  `subhub-server.exe`。** 任何改动要生效，必须
  `cargo build --release -p subhub-app` + 重启
  `subhub-app.exe`；只构建/重启 server 对用户**完全无效**。
- **构建前先 `Stop-Process subhub-app`**，否则 exe 被占用、
  `failed to remove file ... subhub-app.exe`。
- **发布版必须替换 `dist\subhub-app.exe` 并重启**：`cargo build --release` 只产出
  target 里的 exe，不算交付；用户实际运行的是 `dist\subhub-app.exe`。共享
  `Z:\rust_target` 构建遇到 `h2` `STATUS_ACCESS_VIOLATION` 或 cargo 锁竞争时，用独立
  `CARGO_TARGET_DIR=Z:\rust_target\subhub-app` 构建；成功后再覆盖 dist 并重启。
- **DB 路径相对进程 CWD**：用户当前从 `dist` 启动，真库是
  `dist\data\subhub.db`；从 `target\release` 启动会读另一份库，节点数可能完全不同。
  重启桌面端必须用 `-WorkingDirectory D:\workspace\sub-aggregate\dist`，并清掉
  `SUBHUB_*` 环境变量。
- WebUI 静态资源：磁盘优先（源码 `webui/`，可用 `SUBHUB_WEBUI_DIR` 覆盖）→
  exe 内嵌副本兜底。改前端重启即生效；发行版更新内嵌副本需重新构建 app。
- 新增全局设置字段需同步以下 7 处，漏改会 E0063：`AppState` 字段、 `run_server`
  读取与初始化、`AppState` 构造、`SettingsReq`/`SettingsResp`、
  `apply_settings`、`build_settings_resp`、测试模块里的 `AppState` 字面量。
- **同一机器只允许一个 SubHub 实例**：进程级文件锁在清理孤儿引擎之前取得；
  跑隔离 E2E 或真实订阅副本前先停止桌面端，否则测试服务会直接退出。
- **E2E 必须三重隔离**：`SUBHUB_TEST_ALLOW=1` + 本机 `SUBHUB_TEST_BASE` +
  服务端 `SUBHUB_TEST_MODE=1` 空库；脚本会拒绝非空库。远程管理另需
  `SUBHUB_ADMIN_TOKEN`，本机回环免登录，公开 `/sub` 始终匿名。
- **跑完 E2E 恢复桌面端前必须清掉 `SUBHUB_*`**：同一个 PowerShell 会话里
  设过 `SUBHUB_PORT` / `SUBHUB_DB` / `SUBHUB_TEST_MODE` 后直接
  `Start-Process subhub-app.exe`，子进程会继承这些变量。曾出现 app 跑到
  测试端口 3006、读测试库，3005 健康检查失败，被误判成 app 崩溃。恢复桌面端
  要用干净环境启动，并确认 `http://127.0.0.1:3005/api/health` 返回
  `"test_mode": false`。
- **引擎取消必须贯穿子进程生命周期**：新增探测路径要把 `cancel` 传入启动等待、
  在途 future 和信号量等待；只停止调度下一节点不算取消。
- **共享 mihomo `/delay` 只做初筛**：`delay_via_api` 只认 `delay>0`，不读目标
  HTTP 状态码；严格 `204` 只在单节点 `latency_via` / `probe_udp_only_http`。
  503/504 现在重试 5 次，`delay==0` 仍是快速失败。单次 `/delay` 失败不能直接
  判定节点死亡，复核要用单节点独立客户端；`probe_shared_batch` 固定 64 并发，
  不跟随传入的 `concurrency`。
- **CI 是发布硬门禁**：`.github/workflows/ci.yml` 覆盖 core/server、前端语法、
  Python flake8、隔离 E2E、Playwright WebUI smoke、Tauri app 检查和 Gitleaks
  全历史扫描；`coverage` job 用 `cargo-llvm-cov` 检查 core 行覆盖率 ≥90%、core +
  server 合计 ≥70%，并把 `lcov.info` 作为 `coverage-lcov` 产物上传。门禁脚本
  要求 core 与 server 的记录都存在，缺任一侧直接失败；改 CI 必须保持这些门禁。
- **本机 pre-push 的 workspace 超时不是测试失败**：hook 跑
  `cargo test --workspace` 并限时 10 分钟，但 Windows 首次编译 Tauri 桌面壳
  实测约 20 分 42 秒，会被误判为红灯。正式门禁按项目文档跑 core/server；
  本机推送可加 `--no-verify` 并说明原因，最终以 GitHub CI 的 9 个 job 为准，
  不要为了过 hook 删测试或降阈值。
- **管理 API 防重绑定/CSRF**：除健康检查外的 `/api/*` 要求
  `X-SubHub-Request: 1`、IP 字面量/localhost Host、同源 Origin（主机 + 端口）；
  Axum 中间件必须注册在全部路由之后，并由
  `into_make_service_with_connect_info` 提供来源 IP。
- **写库失败不能报成功**：用户写接口传播 500，SSE 不发 `Done`，后台只记录错误；
  多字段设置先在 SQLite 事务中全部提交，再更新内存。
- **只读缓存一律按 `data_version` 失效**：`sub_cache`、`dashboard_cache`、
  `list_cache`、`node_index` 都靠这个版本号判断能否复用。任何写操作必须走
  `persist_all()` 把版本号加一；不要只改内存不落库，否则列表/仪表盘/`/sub`
  会一直返回旧快照。设置变更不改 `data_version`，所以 `/sub` 的 ETag 还要把
  进程级 `etag_epoch`、全局 `top_n` 和查询参数算进去，避免重启或改 Top-N 后
  客户端仍收到旧 304。
- **只读 JSON 也要条件请求**：`/api/proxies` 的 ETag 由 `data_version` +
  `etag_epoch` + 完整 `ListQuery` 生成，`/api/dashboard` 的 ETag 看
  `data_version` + `etag_epoch`。`etag_epoch` 每个进程启动时换一次，
  防止重启后版本号归零、旧标签命中新响应却没有正文。WebUI 的仪表盘和
  节点轮询必须走 `apiConditional()` 并带 `If-None-Match`，只加服务端
  响应头、不发条件请求等于没优化。304 正文必须为空，同时接受 `W/`
  弱标签和 `*`；仪表盘 304 仍要采样趋势。
- **缓存正文用 `Bytes`**：`/sub` 文本约 200KB、节点列表约 64KB，命中时
  `Bytes::clone` 只增加引用计数；不要改回 `String` / `Vec<u8>` 整块复制。
- **SQLite 短连接关闭时不要强制 checkpoint**：`Db::open` 和 `Db::connect`
  都设置了 `SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE`。设置写入每次开一个短连接，
  关连接强制 checkpoint 会把 400 字节更新放大成几十毫秒的磁盘同步；自动
  checkpoint 仍然按页数生效，WAL 不会无限增长。不要为了“更安全”改回
  每次关闭都 checkpoint。
- **启动清理必须留在后台**：`run_server` 先监听，再由后台线程清理残留
  `subhub-engine` 进程和临时目录。清理只能杀“父进程不是当前进程”的引擎，
  临时目录只删 30 分钟前的，否则会误杀刚启动的测速引擎。
- **`engine_bin` 要能原样回写**：Windows 的 `canonicalize` 会返回
  `\\?\C:\...`，校验时先去掉 `\\?\` 再拒绝 `\\?\UNC\`，持久化时也存去掉
  前缀的普通路径；否则 GET 出来的设置再 POST 回去会被当成 UNC 路径拒绝。

- **测速 / 检测入口参数必须钳制**：所有入口的 `timeout_ms` 走
  `api::clamp_speedtest_timeout`（1s≤值≤60s）、`concurrency` 走
  `api::clamp_speedtest_concurrency`（≤64），不要直接信任查询串。解锁 /
  出口检测必须和测速共用 `speedtest_lock`；解锁结果 `services` 为空表示
  本轮没跑成，不得覆盖旧矩阵与 `last_tested_at`。
- **测速结果只能回写本轮实际测过的订阅**：单订阅测速、粘贴导入、刷新、
  定时健康检查必须传 `PersistOptions.scope`（订阅 id 集合），否则按
  fingerprint 全库匹配会改到其他订阅里的同指纹节点，甚至触发
  `remove_after_fails` 误删；只有全量手动测速才允许 `scope: None`。
- **排序缺失值恒沉底**：列表与导出的延迟 / 带宽排序，未测值（`None` 或 NaN/Inf）
  在升序和降序都必须排在最后；统一用 `core::ops::cmp_opt_u64_missing_last` /
  `cmp_opt_f64_missing_last`，禁止对整体排序结果 `reverse()`。
- **导出 YAML 必须能被客户端直接吞下**：节点名里的控制字符在导出时替换为空格；
  SS 的 `cipher/method` 只允许 mihomo 支持的方法，凭据 / 传输字段含控制字符
  的节点直接跳过。Sparkle 会把 YAML 里的 `\x1F` / `\x7F` 转义还原成原始控制
  字节再校验，只靠 `serde_yaml` 转义不够；上游垃圾订阅里的坏 cipher 也会让
  mihomo 以 `unknown method` 拒载整份配置。
- **导出给 sing-box 的 uTLS 指纹必须过白名单**：mihomo 的 `unsafe` 表示
  “关闭 uTLS”，sing-box 没有这个值，1.14.3 会报
  `unknown uTLS fingerprint: unsafe` 并拒绝整份配置。非 REALITY 遇到
  `unsafe` / 未知值要省略 `tls.utls`；REALITY 必须带 uTLS，回退 `chrome`。
  E2E 必须用真实 `sing-box check` 校验 `/sub`，不能只断言 JSON 字符串。
- **Hysteria2 端口跳跃字段与单端口互斥**：`ports`（mihomo）/ `server_ports`
  （sing-box）存在时，导出的同一条目不得再带 `port` / `server_port`，否则
  mihomo 会拒载或只认其中一个；`hop_interval` 统一存秒，最小 5 秒。Surge 用
  `port-hopping="a;b-c"` + `port-hopping-interval=`。非法 `ports` 或过小的
  `hop_interval` 要在导出时退回单端口 / 钳到 5 秒，不要因此丢弃整个节点。
- **TUIC 心跳单位不能混**：mihomo 的 `heartbeat-interval` 是毫秒整数，
  sing-box 的 `heartbeat` 是带单位时长（`"10s"` / `"1500ms"`）；模型统一存
  `heartbeat_interval_ms`。sing-box 的并发流上限叫
  `max_concurrent_streams`，不是 mihomo 的 `max-open-streams`；
  `max-udp-relay-packet-size` / `disable-sni` / `fast-open` 只有 mihomo 有键，
  导出 sing-box 时必须跳过，不能硬塞未知键。
- **Hysteria2 Gecko 包大小只对 `obfs=gecko` 生效**：mihomo 是
  `obfs-min-packet-size` / `obfs-max-packet-size`，sing-box 1.14+ 是
  `obfs.min_packet_size` / `max_packet_size`；默认 512 / 1200，上限 2048。
  `max < min` 的整对丢弃，非法单值只丢该字段，不能因此丢掉节点；非 Gecko
  混淆不得保留这两个字段。**Gecko 还要求较新的 mihomo**：1.19.31 实测
  `-t` 通过，1.19.13 会报 `unknown obfs type: gecko`；旧客户端拒载属于版本
  边界，不要据此把导出键改回旧写法。
- **`bind_addr` 只接受 IP 字面量**（不带端口）；启动解析失败必须 fail-closed
  回退 `127.0.0.1` 并打印错误，不要改回 `0.0.0.0`。
- **自动清理订阅跳过停用项**：`health.enabled == false` 的订阅不得被
  `remove_sub_after_days` 清理。
- **proxy-test 只测公网目标**：拒绝回环、私网、保留地址和重定向，防止内网探测。

## 技术栈与目录

- `core/`：纯库（model/parse/ops/export/speedtest），无 IO。
- `server/`：axum HTTP + WebUI 托管；`lib.rs` 只留状态 / 路由 / 持久化，
  `api.rs`（DTO）、`fetch.rs`（抓取与用量）、`speedtest_core.rs`（测速核心）、
  `handlers/*`、`tests.rs`。
- `app/`：Tauri v2 原生窗口壳。
- `webui/`：原生 JS（`app.js` + `index.html` + `style.css`）。
- 数据一致性：任何写操作后 `persist_all()`；`Db` 只持文件路径不持
  `Connection`（非 Send）。改了 `sub.proxies` 之后先 `health.recompute()`
  再落库，否则过期的派生计数会被写进 SQLite。
- 跑端到端/基准要**整个目录删掉**再起服务：`subhub.db-wal` / `-shm`
  会把上一轮数据重放回来，只删 `.db` 等于没清库（曾把它误判成行为回归）。
- 网络类单测不要「按节点数 accept N 次再 join」：测速有端点级缓存，同
  `host:port`
  的多个节点只拨号一次，固定次数的 accept 循环会在 Linux 上永久挂住 runner（CI 实测挂死 1 小时）。accept 用无限循环且不
  join。

## 深层经验 / 踩坑

- 所有非显然的架构决策、测速根因、踩坑记录在
  `.codebuddy/memory/MEMORY.md`（跨会话长期记忆，优先读它再动手）。注意该目录被
  `.gitignore`
  排除，**是本地 Agent 记忆、不随仓库分发**；克隆到另一台机器时它不存在，此时以本文件 +
  `CHANGELOG.md` + `docs/AUDIT-REPORT-*.md` 为准。
- 改 SS 相关逻辑时务必同时看 `core/src/model.rs::is_exportable` 与
  `core/src/export.rs::to_clash_meta` 两处。
- 测速引擎单节点配置必须用 `mode: rule` + `rules: - MATCH,PROXY`，严禁
  `mode: global`。
