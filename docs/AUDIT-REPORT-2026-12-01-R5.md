# SubHub 第五轮审计报告（R5）

- 审计日期：2026-12-01
- 审计对象：`master`（提交 `11a0cb7`，工作区干净）
- 基线：`cargo test --workspace --locked` 223 个测试全绿（core 164 /
  server 59，1 ignored）；Clippy 零警告；fmt 干净。
- 范围：R4 修复与 `server/src/lib.rs` 拆分后的复核；重点看测速 / 检测入口、
  模块可见性、并发与文档一致性。前四轮已关闭的条目不再重复登记。

## 一、现状描述

- 结构：`server/src/lib.rs` 已从 3103 行降到约 1.6k 行，DTO、抓取、测速核心、
  单测分别位于 `api.rs` / `fetch.rs` / `speedtest_core.rs` / `tests.rs`；
  `handlers/*` 保持按领域拆分。
- 测试：core 164 + server 59；R4 新增的排序、分页、清理、设置校验用例均保留。
- 运行态：用户实际运行 `subhub-app.exe`；本轮改动仍需重建并重启桌面端。
- 质量水平：核心解析、导出、测速状态机测试密度高；handler 的并发入口
  （测速 / 解锁 / 出口检测）此前缺少统一的参数上限与互斥验证。

## 二、七维度排查结论

1. **文档一致性**：未发现新的阻断项。README、AGENTS 已同步模块拆分；
   设置章节与 `bind_addr` / `external_host` 校验一致。
2. **文档缺漏**：`api.rs` 新增了参数上限常量，但 README 的 API 章节没有写
   `timeout_ms` / `concurrency` 的硬上限；属提示性缺漏，不阻塞。
3. **架构优化点**：R4-14 拆分后模块边界清晰；`run_server` 仍约 440 行，
   但职责集中在路由装配与启动，暂不再拆。
4. **代码写法**：发现 2 处入口级问题（R5-01、R5-02）与 1 处并发问题
   （R5-03）。
5. **测试覆盖率**：新增参数上限、解锁回退用例；解锁检测的「引擎整体失败」
   路径此前完全没有测试。
6. **测试严谨性**：R5-01 只测了钳制函数本身，未做端到端超时注入；
   但 R5-02 的回退语义有纯函数单测覆盖。
7. **工程规范**：CI 门禁未变；markdownlint / flake8 / clippy 仍为零告警。

## 三、问题清单

### R5-01（中）测速请求的超时与并发没有上限

- 位置：`server/src/handlers/speedtest.rs`（全局测速、单订阅测速）、
  `server/src/handlers/detect.rs`（解锁检测）、
  `server/src/handlers/nodes.rs`（出口地区检测）。
- 描述：`SpeedTestReq.timeout_ms` 与 `concurrency` 直接来自查询串，未做
  上限。`timeout_ms=u64::MAX` 会让 64 个 TCP worker 或引擎探测几乎永久
  占用；并发也没有必要超过 TCP 层的 64。
- 影响：本机 / 局域网内一个请求即可长期占用测速线程与引擎进程配额，
  后续测速排队；属于低成本 DoS，也会让「取消」外的请求迟迟不结束。

### R5-02（中）解锁检测在引擎整体失败时清空旧结果

- 位置：`server/src/handlers/detect.rs::unlock_detect`。
- 描述：`detect_unlock` 对每个节点返回一个 `ProxyUnlock`；引擎启动失败
  或整批取消时返回空 `services`。旧实现无条件 `p.unlock = Some(u.clone())`，
  把用户之前测好的解锁矩阵覆盖成「—」。
- 影响：一次瞬时引擎故障就会丢失全部解锁数据，且没有错误提示；与 R3
  「无引擎 / 路径失效时不清空国家与解锁结果」的既有语义不一致。

### R5-03（中）解锁 / 出口检测未与测速互斥

- 位置：`server/src/handlers/detect.rs::unlock_detect`、
  `server/src/handlers/nodes.rs::geo_detect`。
- 描述：两条检测路径都会拉起引擎并写回节点，但没有获取
  `speedtest_lock`，可与全量测速或彼此并发。引擎进程有全局信号量兜底，
  但两边会争抢 4 个进程配额；`last_tested_at` 也可能被并发覆盖。
- 影响：测速总耗时抖动、检测结果的时间戳不可信；极端情况下两轮探测
  互相等待，用户看到进度长时间不动。

## 四、改进建议

### S5-01（对应 R5-01，P1）

- 做法：在 `api.rs` 增加 `clamp_speedtest_timeout`（上限 60s）与
  `clamp_speedtest_concurrency`（上限 64），四个入口统一使用；下限保持
  原语义，避免改变 `0` 的既有行为。
- 文件：`server/src/api.rs`、`server/src/handlers/speedtest.rs`、
  `server/src/handlers/detect.rs`、`server/src/handlers/nodes.rs`。
- 验证：单测覆盖正常值、极值与 0；隔离 E2E 测速仍通过。

### S5-02（对应 R5-02，P1）

- 做法：只有 `services` 非空才写回 `p.unlock` 与 `last_tested_at`；
  响应侧用 `picked_unlock` 在本轮为空时回显旧值，保证 UI 与落库一致。
- 文件：`server/src/handlers/detect.rs`。
- 验证：单测覆盖「空结果保留旧矩阵」「有结果用新值」「无旧值返回空」。

### S5-03（对应 R5-03，P1）

- 做法：`unlock_detect` 与 `geo_detect` 在取节点快照前获取
  `speedtest_lock`，与手动 / 定时测速串行。
- 文件：`server/src/handlers/detect.rs`、`server/src/handlers/nodes.rs`。
- 验证：全量测试通过；E2E 的测速 / 解锁路径不回归。

## 五、优先级与并行性

- **P1**：S5-01 参数上限。可并行；改 `api.rs` 与三个 handler。
- **P1**：S5-02 解锁回退。与 S5-03 同文件，需串行。
- **P1**：S5-03 检测互斥。与 S5-02 同文件，需串行。
- 三条都只改服务端，不影响 WebUI 结构；无需前端回归。

## 六、执行记录

- 2026-12-01：完成第五轮七维度审计，基线 223 个测试、Clippy、fmt 全过。
- 2026-12-01：R5-01 / R5-02 / R5-03 已修复：
  - 四个测速 / 检测入口统一钳制 `timeout_ms <= 60s`、`concurrency <= 64`。
  - 解锁检测只在有 `services` 结果时写回；空结果回显旧矩阵。
  - 解锁 / 出口检测获取 `speedtest_lock`，与测速串行。
- 验证：`cargo test --workspace --locked` 226 通过（core 164 + server 62，
  1 ignored）；Clippy 零警告；fmt 干净；隔离 E2E（`subhub-server.exe` +
  `SUBHUB_TEST_MODE=1` 空库，端口 3006）全部通过，临时目录已删除。
- 2026-12-01：发行版重建并从 `target\release` 重启桌面端；健康接口 ok，
  25 个真实订阅未丢失。
