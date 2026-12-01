# SubHub 第四轮审计报告（R4）

- 审计日期：2026-12-01
- 审计对象：`main`（提交 `9e61eaa`，工作区干净）
- 基线：`cargo test --workspace --locked` 211 个测试全绿（core 160 / server 51）；
  `cargo clippy --workspace --all-targets -- -D warnings` 零警告；
  `cargo fmt --all -- --check` 干净。
- 说明：本报告的发现均来自当前代码与文档的逐条核对；上一轮（R3）的遗留项已全部关闭，
  本轮不重复登记。报告只列问题与建议，不含实现改动。

## 一、现状描述

- 规模：Rust 源码 34 个文件、约 14.5k 行；WebUI 原生 JS 约 4.3k 行；Python 测试脚本 2 个。
- 结构：`core/` 纯库（模型 / 解析 / 算子 / 导出 / 测速），`server/` axum HTTP + 静态资源 +
  定时调度，`app/` Tauri v2 壳，`webui/` 无构建前端。
- 质量水平：核心协议解析、导出、指纹与测速状态机测试密度高（core 160 个测试）；
  服务端 handler 层以端到端脚本覆盖为主（E2E 覆盖导入、刷新、导出、SSE、删除、设置钳制等），
  纯逻辑（清理、分页、排序、备份合并）几乎没有单元测试。
- 运行态：用户实际运行 `subhub-app.exe`（内嵌 server）；构建与重启规则见 `AGENTS.md`。

## 二、七维度排查结论

1. **文档一致性**：发现 2 处。README 内部对引擎进度总量存在 `×3` 与 `×2`
   两种说法（R4-08）；4 处代码注释描述的 UI/HTTP 方法与现状不符（R4-09）。
2. **文档缺漏**：发现 1 处。`bind_addr` / `external_host` 的合法格式、生效
   时机、桌面端限制均无文档（R4-05、R4-08）。
3. **架构优化点**：发现 1 处。`server/src/lib.rs` 曾约 2600 行，混合 DTO、
   抓取、测速核心、持久化、路由与测试，是 server 的主要维护瓶颈（R4-14）。
   本轮已按纯搬迁拆出四个模块，`lib.rs` 降到约 1.6k 行；WebUI 单文件 4.3k
   行属可接受的技术选择，暂不拆分。
4. **代码写法**：发现 7 处。死节点污染仪表盘统计（R4-02）、排序缺失值方向
   错误（R4-03）、订阅名解析错误（R4-06）、分页溢出（R4-07）、冗余判断
   （R4-11）、重复展开（R4-12）、前端未夹取宽度（R4-13）。
5. **测试覆盖率**：发现 1 类。handler 纯逻辑（`prune_dead_subscriptions`、
   分页边界、排序方向、备份合并）无单元测试；E2E 未覆盖 prune / cleanup
   （R4-15）。
6. **测试严谨性**：发现 1 处。`tcp_only_health_check_preserves_engine_verdict`
   的首段注释与断言语义不符（R4-10）；排序方向无回归用例，属于「只验证默认
   升序」的覆盖盲区（并入 R4-03 / R4-15）。
7. **工程规范**：未发现新增问题。CI 门禁完整（测试 / Clippy / fmt / 前端
   语法 / flake8 / 隔离 E2E / Playwright / Tauri 检查 / Gitleaks），版本锚点
   与发布口径清晰。

## 三、问题清单

### R4-01（中）监听地址设置未校验，启动解析失败会静默退回 0.0.0.0

- 位置：`server/src/handlers/settings.rs::apply_settings`（`bind_addr` 分支）、
  `server/src/lib.rs::run_server`（`format!("{bind_addr_str}:{port}")` 处）。
- 描述：`bind_addr` 只做去空白后直接入库，没有校验。用户通过设置 API 写入
  `localhost`、`127.0.0.1:3005` 这类常见写法时，启动阶段 `SocketAddr` 解析失败，
  代码 `unwrap_or_else` 回退到 `0.0.0.0`，日志只有一行 listening，不会提示回退。
- 影响：用户本意是「只允许本机访问」，实际却监听所有网卡；`/sub` 是匿名端点，
  会向局域网暴露全部节点凭据。属于静默的安全降级，且错误只在重启后出现。
- 位置补充：同处注释写着「可用『设置』页设为 127.0.0.1」，但设置页并没有该控件，
  实际只能走 API/环境变量（并入 R4-09）。

### R4-02（中）仪表盘延迟与带宽统计包含已判死节点

- 位置：`server/src/handlers/nodes.rs::dashboard`（循环内 `latency_ms` /
  `http_latency_ms` / `download_speed_bps` 聚合）。
- 描述：`SubscriptionHealth::recompute` 明确只统计 `available != Some(false)` 的节点
  （`core/src/model.rs`，并有测试「死节点延迟不得参与统计」），但仪表盘的
  平均/最佳延迟、平均/最佳 HTTP 延迟与带宽没有同样的过滤。
- 影响：备份导入、增量刷新等路径会让死节点保留上一轮延迟。仪表盘可能出现
  「最佳延迟来自一个显示为不可用的节点」，与订阅卡片、健康度口径互相矛盾。

### R4-03（中）排序在缺失值上的方向语义错误

- 位置：`server/src/handlers/nodes.rs::list_proxies`（`rows.sort_by`）、
  `core/src/ops.rs::apply`（`latency` / `tcplat` / `httplat` / `speed` 分支）。
- 描述：
  1. 列表：`untested_last` 保证升序时未测节点在最后，但 `desc` 对整个结果
     `ord.reverse()`，降序时未测节点被翻到**最前**（例如点「延迟 ↓」）。
  2. 列表：`speed` 用 `f64::MIN` 代表缺失，降序正确沉底，升序时未测节点却排最前。
  3. 导出：`ops::apply` 的 `latency/tcplat/httplat` 默认 `u64::MAX`，`desc` 时
     未测节点排最前；`speed` 显式处理了缺失沉底，两个键语义不一致。
- 影响：用户按延迟降序排查看不到「最慢的可用节点」，而是先看到一堆未测节点；
  导出时同样会把未测节点排到前面。破坏「可用性/有数据优先」的既定规则。

### R4-04（中）自动清理会删除用户主动停用的订阅

- 位置：`server/src/handlers/maintenance.rs::prune_dead_subscriptions`。
- 描述：清理只判断「当前没有可用节点 + 超过 N 天」，没有检查
  `sub.health.enabled`。而自动刷新、定时健康检查都会跳过停用订阅。
- 影响：用户显式停用（`enabled=false`，可由备份导入带入）的订阅在 N 天后被静默删除，
  与「停用」的语义冲突，且删除后只能靠备份恢复。

### R4-05（低）外部访问地址未规范化，生成坏订阅链接

- 位置：`webui/app.js::buildShareUrl`；`server/src/handlers/settings.rs`
  （`external_host` 原样入库）。
- 描述：`external_host` 允许任意字符串，前端直接拼 `http://${host}:${port}/sub`。
  用户填 `192.168.1.5:3005` 会得到 `...:3005:3005`；填 `http://192.168.1.5`
  会得到 `http://http://...`。反代场景下 `window.location.port` 为空时又硬编码 3005。
- 影响：生成的订阅地址不可用，用户需要手工改；文档也没有写清合法格式。

### R4-06（低）订阅名从 URL 派生时会被 userinfo / IPv6 干扰

- 位置：`server/src/lib.rs::sub_name_from_url`。
- 描述：按 `//`、`/`、`:` 手工切分。`https://user:pass@host/path` 得到 `user`；
  `http://[::1]:3005/x` 得到 `[`。
- 影响：新订阅默认名称出现无意义字符串，用户需要手动改名；不影响功能。

### R4-07（低）节点分页的乘法可溢出

- 位置：`server/src/handlers/nodes.rs::list_proxies`（`(page - 1) * page_size`）。
- 描述：`page` 来自查询参数，未设上限。debug 构建下超大 `page` 会 panic；
  release 构建会回绕，可能返回非预期页。
- 影响：未鉴权的 `/api/proxies` 可触发 panic（tokio 任务级，不崩进程）或错页；
  属健壮性问题。

### R4-08（低）README 内部矛盾，历史审计记录滞留正文

- 位置：`README.md` 第 397-399 行与第 893-897 行；第 773-910 行四个
  「代码审计记录（Round G/Q/R/S）」小节。
- 描述：前一处写「有引擎 `total = 节点数 × 2`（带宽探测已关闭）」，后一处仍写
  「`total = 节点数 × 3`（TCP / HTTP / 带宽各占一段）」。四个 Round 小节是历史叙事，
  与 `CHANGELOG.md` 重复，且其中若干结论已被后续轮次改写。
- 影响：新读者会得到互相矛盾的说明；历史内容占用正文，增加维护成本。
  `bind_addr` / `external_host` 的格式与生效条件在 README 设置章节也缺说明。

### R4-09（低）四处注释与现状不符

- 位置与描述：
  1. `server/src/handlers/subscription.rs::import_subscriptions` 文档注释写
     「Merges by exported `id`」，实现已改为「远程按 URL、本地/粘贴按 uid」。
  2. `server/src/handlers/speedtest.rs::speedtest_subscription` 写 `POST /api/...`，
     实际路由是 `GET`。
  3. `server/src/lib.rs::run_server` 写「可用『设置』页设为 127.0.0.1」，设置页无此控件。
  4. `core/src/resources.rs` 文件头对测速分片顺序有两段互相矛盾的说明
     （「先 10MB 档」与「1MB 档放前面」）。
- 影响：误导后续维护者与 AI Agent，属低风险文档债。

### R4-10（低）测试注释与断言语义不一致

- 位置：`server/src/lib.rs` 测试 `tcp_only_health_check_preserves_engine_verdict`。
- 描述：注释写「TCP 成功不得把未测节点（None）判成不可用」，但 TCP 成功本来就不会
  判死；断言实际验证的是「不得把 None 改成 Some(true)」，以及失败才降级。
- 影响：测试意图表达错误，后续改动容易按错误语义调整代码。

### R4-11（低）`SubscriptionHealth::status` 存在冗余判断

- 位置：`core/src/model.rs::SubscriptionHealth::status`。
- 描述：函数前面已在 `node_count == 0` 时返回 `empty`，后面又判断
  `self.node_count > 0 && ...`，第二个条件恒为真。
- 影响：无功能影响，属可读性冗余。

### R4-12（低）添加订阅时重复展开输入

- 位置：`server/src/handlers/subscription.rs::add_subscriptions`。
- 描述：先用 `expand_input_entry` 统计条目数（用于 50 条上限校验），循环里又对同一
  输入再展开一次。
- 影响：base64 输入会被解码两次；逻辑重复，后续改展开规则需同步两处。

### R4-13（低）前端健康度条宽度未夹取

- 位置：`webui/app.js::healthPctWidth`。
- 描述：直接把服务端数值拼进 `style="width:...%"`，没有 `Number` 转换和 0-100 夹取。
- 影响：当前服务端只会给 0-100 的整数，无实际漏洞；属防御性写法缺失，
  一旦上游类型变化会生成非法样式。

### R4-14（中）`server/src/lib.rs` 巨型模块

- 位置：`server/src/lib.rs`（约 2600 行）。
- 描述：同一文件包含 `AppState` / 中间件 / 所有请求与响应 DTO / 订阅抓取与 usage 解析 /
  测速核心 / 结果回写 / 健康检查 / 路由装配 / 测试模块。`handlers/*` 已拆出，
  但服务端最核心的状态机仍集中在一个文件。
- 影响：任何改动都需要在 2600 行里定位；合并冲突面大；新 Agent 上手成本高。
  属结构性债，不建议与功能修复同批动。
- 处理：2026-12-01 已按纯搬迁拆分，`lib.rs` 降到约 1.6k 行；DTO、抓取、测速核心、
  单测分别移到 `api.rs` / `fetch.rs` / `speedtest_core.rs` / `tests.rs`，行为不变。

### R4-15（中）handler 纯逻辑与清理路径缺单元测试

- 位置：`server/src/handlers/maintenance.rs`（0 个测试）、
  `server/src/handlers/nodes.rs`（0 个）、`server/src/handlers/subscription.rs`（2 个）。
- 描述：`prune_dead_subscriptions` 完全没有测试，E2E 也未调用 `/api/subscriptions/prune`
  或 `/api/nodes/cleanup`；分页边界、排序方向、备份合并的纯逻辑只能靠 E2E 间接覆盖。
- 影响：R4-02/R4-03/R4-04 这类改动没有回归网；清理类逻辑一旦写错会直接删数据。

## 四、改进建议

> 每条给出做法、涉及文件、验证方式。`affected_files` 供并行门禁使用。

### S4-01（对应 R4-01，优先级 P0）

- 做法：
  1. 在 `settings.rs` 增加 `parse_bind_addr` 校验：空字符串 = 保持不变；非空必须是
     合法 IP 字面量（IPv4/IPv6，不带端口、不带 scheme），否则返回 400 并说明格式。
  2. `run_server` 解析失败时打印明确错误并回退 `127.0.0.1`（fail-closed），不再回退
     `0.0.0.0`；同时把启动日志改成实际监听地址。
  3. 更新误导性注释。
- 文件：`server/src/handlers/settings.rs`、`server/src/lib.rs`。
- 验证：单测覆盖 `127.0.0.1` / `::1` 通过，`localhost` / `127.0.0.1:3005` / 空串行为；
  启动失败路径用纯函数单测；实际启动一次确认日志。
- affected_files：`server/src/handlers/settings.rs`、`server/src/lib.rs`

### S4-02（对应 R4-02，P0）

- 做法：仪表盘聚合前判断 `p.available != Some(false)` 再累计延迟 / HTTP 延迟 / 带宽；
  节点总数、类型分布、地区分布不变。把统计抽成纯函数 `dashboard_stats(&[&Proxy])`
  便于单测。
- 文件：`server/src/handlers/nodes.rs`。
- 验证：单测构造「死节点带 10ms + 活节点 120ms」，断言平均/最佳只取 120；
  死节点带宽不参与平均/最佳。
- affected_files：`server/src/handlers/nodes.rs`

### S4-03（对应 R4-03，P0）

- 做法：在 `core/src/ops.rs` 提供统一的「缺失值恒沉底」比较器
  `cmp_opt_u64_missing_last(a, b, desc)`（以及 f64 版本，非有限数视为缺失），
  `ops::apply` 的 latency/tcplat/httplat/speed 与 `list_proxies` 全部改用它。
  方向只作用于有值的一对，绝不影响缺失值位置。
- 文件：`core/src/ops.rs`、`server/src/handlers/nodes.rs`。
- 验证：单测覆盖「升序/降序 × 有值/缺失」四种组合，列表接口用测试状态断言
  `sort=latency&desc=1` 时未测节点仍在最后；导出 `sort.latency.desc=true` 同理。
- affected_files：`core/src/ops.rs`、`server/src/handlers/nodes.rs`

### S4-04（对应 R4-04，P1）

- 做法：`prune_dead_subscriptions` 的 `retain` 首行加
  `if !sub.health.enabled { return true; }`。
- 文件：`server/src/handlers/maintenance.rs`。
- 验证：单测两个订阅（启用 / 停用，均无可用节点且超期），断言只删启用的；
  另外补「0 天禁用清理」「有可用节点不删」两个断言。
- affected_files：`server/src/handlers/maintenance.rs`

### S4-05（对应 R4-05，P1）

- 做法：前端 `buildShareUrl` 用 `new URL()` 规范化 `external_host` / `lan_ip`：
  去掉 scheme 与路径，识别已带端口；未带端口时补当前页面端口（无端口时回退 3005）。
  后端设置校验拒绝含 `://`、`/`、空白与查询串的值（允许 `host` / `host:port` / IPv6 字面量）。
  README 设置章节补格式说明。
- 文件：`webui/app.js`、`server/src/handlers/settings.rs`、`README.md`。
- 验证：`node --check webui/app.js`；启动隔离服务后用 Playwright 或手工在设置里填
  `192.168.1.5:3005` / `http://192.168.1.5/`，确认生成地址无重复端口、无双层 scheme。
- affected_files：`webui/app.js`、`server/src/handlers/settings.rs`、`README.md`

### S4-06（对应 R4-06，P2）

- 做法：`sub_name_from_url` 优先用 `reqwest::Url::parse`，取 `host_str()`；
  解析失败再回退旧逻辑（保留「订阅」兜底）。
- 文件：`server/src/lib.rs`。
- 验证：单测四种输入：普通 URL、带 userinfo、IPv6、带端口；断言不出现 `user` / `[`。
- affected_files：`server/src/lib.rs`

### S4-07（对应 R4-07，P2）

- 做法：`start` 改为 `(page - 1).saturating_mul(page_size)`；抽出
  `page_bounds(total, page, page_size)` 纯函数，`page` 上限由计算自然处理。
- 文件：`server/src/handlers/nodes.rs`。
- 验证：单测 `page = usize::MAX` 返回空页不 panic；`page=0` 当 1。
- affected_files：`server/src/handlers/nodes.rs`

### S4-08（对应 R4-08，P1）

- 做法：修正 README 的 `×3` 为 `×2`（与 `sse_unit_total` 一致）；把四个 Round 小节
  收敛为一段「历史审计见 `CHANGELOG.md` 与 `docs/AUDIT-REPORT-*.md`」的指引；
  在设置章节补 `bind_addr`（IP 字面量、重启生效、非回环具体 IP 会导致桌面窗口连不上）、
  `external_host`（`host` 或 `host:port`）、`remove_sub_after_days`（跳过停用订阅）说明。
- 文件：`README.md`。
- 验证：通读相关章节无自相矛盾；Grep 确认正文不再出现 `×3` 与四个 Round 标题。
- affected_files：`README.md`

### S4-09（对应 R4-09，P2）

- 做法：逐条改注释：import 合并口径、`GET` 方法、删除「设置页」说法、
  统一 resources 的分片顺序说明（以代码为准：OVH 10MB 在前，1MB 档兜底）。
- 文件：`server/src/handlers/subscription.rs`、`server/src/handlers/speedtest.rs`、
  `server/src/lib.rs`、`core/src/resources.rs`。
- 验证：`cargo doc`/`cargo check` 不报；人工核对注释与实现一致。
- affected_files：`server/src/handlers/subscription.rs`、`server/src/handlers/speedtest.rs`、
  `server/src/lib.rs`、`core/src/resources.rs`

### S4-10（对应 R4-10，P2）

- 做法：修正测试首段注释，明确「TCP 成功不得把 None 改成可用」「只有 TCP 失败才降级」。
- 文件：`server/src/lib.rs`。
- 验证：测试仍全绿，注释与两条断言一一对应。
- affected_files：`server/src/lib.rs`

### S4-11（对应 R4-11，P2）

- 做法：删掉 `self.node_count > 0 &&` 的冗余判断。
- 文件：`core/src/model.rs`。
- 验证：现有 `status` 相关测试全绿。
- affected_files：`core/src/model.rs`

### S4-12（对应 R4-12，P2）

- 做法：`add_subscriptions` 先展开成 `Vec<String>`，再用同一份结果做 50 条校验与循环。
- 文件：`server/src/handlers/subscription.rs`。
- 验证：新增单测（或复用现有）覆盖 base64 多 URL 只解码一次的行为；E2E 添加订阅仍通过。
- affected_files：`server/src/handlers/subscription.rs`

### S4-13（对应 R4-13，P2）

- 做法：`healthPctWidth` 先转 `Number`，用 `Number.isFinite` 判有效，再夹到
  0–100；非数值返回 0。
- 文件：`webui/app.js`。
- 验证：`node --check`；页面健康条宽度不变。
- affected_files：`webui/app.js`

### S4-14（对应 R4-14，P2，已执行）

- 做法：分步纯搬迁、不改逻辑：① 抓取与 usage 解析 → `server/src/fetch.rs`；
  ② 测速核心 → `server/src/speedtest_core.rs`；③ 请求 / 响应 DTO →
  `server/src/api.rs`；单测 → `server/src/tests.rs`。根模块用 `pub(crate) use`
  重导出，原路径调用方无需改动。
- 文件：`server/src/lib.rs`（拆分新增上述文件）；`lib.rs` 从 3103 行降到约 1.6k。
- 验证：每步 `cargo check`；最终 `cargo test --workspace` 223 通过、
  Clippy 零警告、fmt 干净；外部行为无变化。
- affected_files：`server/src/lib.rs`、`server/src/api.rs`、`server/src/fetch.rs`、
  `server/src/speedtest_core.rs`、`server/src/tests.rs`

### S4-15（对应 R4-15，P1）

- 做法：为 `maintenance.rs` 增加 `prune_dead_subscriptions` 单测（启用/停用/0 天/有可用节点）；
  为 `page_bounds`、`cmp_opt_u64_missing_last`、`dashboard_stats` 增加单测；
  E2E 增补 `/api/subscriptions/prune` 与 `/api/nodes/cleanup` 的空操作断言（阈值 0 时不动数据）。
- 文件：`server/src/handlers/maintenance.rs`、`server/src/handlers/nodes.rs`、
  `core/src/ops.rs`、`docs/test_subhub.py`。
- 验证：`cargo test --workspace` 通过；隔离 E2E 通过。
- affected_files：`server/src/handlers/maintenance.rs`、`server/src/handlers/nodes.rs`、
  `core/src/ops.rs`、`docs/test_subhub.py`

## 五、优先级与并行性

- **P0**：S4-01 监听地址校验与失败回退。可并行（与 S4-02/03 无重叠）；
  改 `server/src/handlers/settings.rs`、`server/src/lib.rs`。
- **P0**：S4-02 仪表盘死节点过滤。可并行；改
  `server/src/handlers/nodes.rs`。
- **P0**：S4-03 排序缺失值语义。与 S4-02 同文件，需串行；改
  `core/src/ops.rs`、`server/src/handlers/nodes.rs`。
- **P1**：S4-04 清理跳过停用订阅。可并行；改
  `server/src/handlers/maintenance.rs`。
- **P1**：S4-05 外部地址规范化。可并行；改 `webui/app.js`、
  `server/src/handlers/settings.rs`、`README.md`。
- **P1**：S4-08 README 收敛与补文档。与 S4-05 共享 README，需串行；
  改 `README.md`。
- **P1**：S4-15 补单测与 E2E。可并行；文件见条目。
- **P2**：S4-06 / S4-07 / S4-09 / S4-10 / S4-11 / S4-12 / S4-13。
  各自独立；S4-09/10 与 S4-01/06 共享 `lib.rs`，需串行。
- **P2（已完成）**：S4-14 `lib.rs` 拆分。DTO / 抓取 / 测速核心 / 单测已分模块。

注：S4-02 与 S4-03 都改 `nodes.rs`，同一执行者按顺序做；S4-01、S4-06、S4-09、S4-10
都改 `server/src/lib.rs`，同一执行者按顺序做。其余条目可独立执行。

## 六、执行记录

- 2026-12-01：完成第四轮七维度审计，基线 211 个测试、Clippy、fmt 全部通过。
- 2026-12-01：R4-01～R4-15 已全部处理（R4-14 在修复完成后按纯搬迁拆分）：
  - `bind_addr` 只接受 IP 字面量，启动解析失败 fail-closed 回退 `127.0.0.1`；
    `external_host` 拒绝 scheme / 路径 / userinfo，分享网址不再重复端口或协议。
  - 仪表盘延迟 / 带宽只统计未判死节点；列表与导出排序的缺失值在升序、降序下都沉底。
  - 自动清理订阅跳过停用项；分页偏移饱和运算；订阅默认名改用 URL 解析。
  - WebUI 健康条宽度夹取、监听地址提示读取真实配置；补齐 prune 端到端用例。
  - 合并 `/api/proxies` 与 `/api/nodes/top` 重复的节点 JSON 组装逻辑。
  - 清理 4 处陈旧注释、`status()` 冗余判断、添加订阅重复展开。
  - R4-14：`lib.rs` 拆出 `api.rs` / `fetch.rs` / `speedtest_core.rs` / `tests.rs`，
    根模块 `pub(crate) use` 重导出，调用方与行为不变。
- 验证：`cargo test --workspace --locked` 223 通过（core 164 + server 59，
  1 ignored）；`cargo clippy --workspace --all-targets -- -D warnings` 零警告；
  `cargo fmt --all -- --check` 通过；`node --check webui/app.js` 通过；
  隔离空库 E2E（3006 端口）`docs/test_subhub.py` **ALL CHECKS PASSED**
  （含 prune 跳过停用订阅；模块拆分后复跑仍全过）。
  Playwright WebUI smoke 本地未安装 `playwright`，由 CI 门禁覆盖。
- 发行版：`cargo build --release -p subhub-app` 后从 `target\release` 重启桌面端。
