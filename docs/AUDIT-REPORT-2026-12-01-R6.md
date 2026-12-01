# SubHub 第六轮审计报告（R6）

- 审计日期：2026-12-01
- 审计对象：`master`（提交 `78814a7`，工作区干净）
- 基线：`cargo test --workspace --locked` 226 通过（core 164 / server 62，
  1 ignored）；Clippy 零警告；fmt 干净。
- 范围：R5 修复后的测速回写路径、订阅命名、入口参数边界，以及 WebUI /
  备份 / 定时任务与内存 store 的一致性。前五轮已关闭的条目不再重复登记。

## 一、现状描述

- 结构：`server/src/lib.rs` 约 1.6k 行，DTO / 抓取 / 测速核心 / 单测已拆到
  `api.rs` / `fetch.rs` / `speedtest_core.rs` / `tests.rs`；`handlers/*` 按领域
  拆分。
- 测速：TCP / 引擎 HTTP 两阶段，结果按 `fingerprint` 回写内存并 `persist_all`；
  手动测速、单订阅测速、添加 / 刷新后的自动测速、定时健康检查共用同一条回写
  函数。
- 运行态：用户实际运行 `subhub-app.exe`；本轮改动仍需重建并重启桌面端。
- 质量水平：解析、导出、排序、清理路径测试密度高；本轮问题集中在「一次测速
  只覆盖部分订阅，但回写按全库 fingerprint 匹配」这一边界。

## 二、七维度排查结论

1. **文档一致性**：`rename_subscription` 的注释声称拒绝「仅由控制字符构成」
   的名字，实现只检查空串和长度；单订阅测速文档写「in isolation / 不碰其他
   订阅」，实现会按 fingerprint 改到其他订阅。
2. **文档缺漏**：AGENTS 已写测速参数上限，但没有写「结果回写必须限定在本轮
   实际测过的订阅」；本轮补入。
3. **架构优化点**：回写函数参数随 R5/R6 增加，已收成 `PersistOptions`
   结构，避免继续堆参数；模块边界无需再拆。
4. **代码写法**：发现 3 处边界问题（R6-01 / R6-02 / R6-03），均可用小改动
   修复，不需要动数据结构。
5. **测试覆盖率**：新增「scope 限定只写目标订阅」「订阅名控制字符」「零超时
   下限」用例；此前没有覆盖「同指纹节点跨订阅」场景。
6. **测试严谨性**：R6-01 的用例直接构造两条含同指纹节点的订阅，断言未选中
   订阅的 `available` / `last_tested_at` 不被改写，而不是只看目标订阅。
7. **工程规范**：CI 门禁未变；fmt / Clippy / markdownlint 保持零告警。

## 三、问题清单

### R6-01（中）测速结果按 fingerprint 全库回写，污染未选中的订阅

- 位置：`server/src/lib.rs::persist_results_with_mode`，
  `server/src/handlers/speedtest.rs::speedtest_subscription`，
  `server/src/lib.rs::run_health_check_core` 及其调度器。
- 描述：回写函数遍历 `state.store` 的全部订阅，只按节点 `fingerprint` 匹配。
  单订阅测速只取一条订阅的节点快照，但同一节点（同指纹）若同时存在于另一条
  订阅，另一条也会被写入 `available` / `latency` / `last_tested_at`，并可能
  被 `remove_after_fails` 删除。定时健康检查虽然只快照 `health.enabled`
  的订阅，回写仍会命中停用订阅里的同指纹节点。
- 影响：用户只测 A 订阅，B 订阅（甚至已停用的订阅）的可用状态和时间戳被
  改写；配置了自动移除时，可能删掉用户没打算动的订阅里的节点。与
  `speedtest_subscription` 文档的「in isolation」语义相矛盾。

### R6-02（低）订阅重命名接受控制字符

- 位置：`server/src/handlers/subscription.rs::rename_subscription`。
- 描述：`trim()` 只去掉空白，`"\u{0007}"` 这类控制字符仍是非空字符串，会
  通过长度检查写入 store，并进入备份 / 导出 / 日志。旧注释写的是「避免仅由
  控制字符构成的非空名写入」，实现并没有对应判断。
- 影响：列表里出现不可见名字，重命名后用户找不到；控制字符进入日志会破坏
  行结构。仅影响展示与备份，不影响测速逻辑。

### R6-03（中）`timeout_ms=0` 会让整批 TCP 探测立即失败

- 位置：`server/src/api.rs::clamp_speedtest_timeout` 及四个测速 / 检测入口。
- 描述：R5 只加了上限，0 原样传给下层。`TcpStream::connect_timeout(_, 0)`
  会立刻返回超时，整批节点被判 `available=false` 并累加连续失败计数；若
  `remove_after_fails` > 0，一轮请求即可删掉大量节点。
- 影响：API 调用方（脚本 / 远程管理）传 0 时会造成批量假阴性，属于破坏性
  输入；WebUI 不暴露该参数，所以普通用户不受影响。

## 四、改进建议

### S6-01（对应 R6-01，P1）

- 做法：给 `persist_results_with_mode` 增加 `scope: Option<&HashSet<String>>`，
  只遍历 scope 内的订阅；`None` 保持全库语义。单订阅测速传该订阅 id，
  添加 / 粘贴 / 刷新传受影响订阅 id，定时健康检查传启用订阅 id 集合。
  参数与 `mode` / `engine_configured` 一起收进 `PersistOptions`，避免参数
  过多。
- 文件：`server/src/lib.rs`、`server/src/handlers/speedtest.rs`、
  `server/src/handlers/subscription.rs`、`server/src/tests.rs`。
- 验证：新增跨订阅同指纹用例；手动测速 / 单订阅测速 / 健康检查全量测试通过；
  隔离 E2E 通过。

### S6-02（对应 R6-02，P2）

- 做法：抽出 `validate_sub_name`，空串返回 `empty_name`，含
  `char::is_control()` 返回 `invalid_name`，长度 > 256 返回 `name_too_long`；
  handler 统一映射为 400。
- 文件：`server/src/handlers/subscription.rs`。
- 验证：单测覆盖正常名、空白、控制字符、超长四类输入。

### S6-03（对应 R6-03，P1）

- 做法：`clamp_speedtest_timeout` 改为 `value.clamp(1_000, 60_000)`；最小值
  1s，既不让 0 变成立即超时，也不影响正常 4s / 8s 默认值。
- 文件：`server/src/api.rs`。
- 验证：单测覆盖 0 / 500 / 4000 / `u64::MAX`。

## 五、优先级与并行性

- **P1**：S6-01 回写范围。涉及 `lib.rs` 与两个 handler，需串行改调用点。
- **P1**：S6-03 超时下限。只改 `api.rs`，可与 S6-01 并行（文件不重叠）。
- **P2**：S6-02 名称校验。只改 `subscription.rs` 与其测试，可与 S6-01
  同文件但不同函数，建议排在 S6-01 之后串行提交。

## 六、执行记录

- 2026-12-01：完成第六轮七维度审计，基线 226 个测试、Clippy、fmt 全过。
- 2026-12-01：R6-01 / R6-02 / R6-03 已修复：
  - 测速回写增加 `PersistOptions.scope`；单订阅测速、粘贴导入、刷新、
    定时健康检查只写本轮实际测过的订阅，全量手动测速仍为全库。
  - 订阅名拒绝控制字符，保留空名 / 超长检查。
  - 测速超时下限 1s，`timeout_ms=0` 不再批量判死。
- 验证：`cargo test --workspace --locked` 228 通过（core 164 + server 64，
  1 ignored）；Clippy 零警告；fmt 干净；隔离 E2E（`subhub-server.exe` +
  `SUBHUB_TEST_MODE=1` 空库，端口 3006）全部通过，临时目录已删除。
- 2026-12-01：发行版重建并从 `target\release` 重启桌面端；健康接口 ok，
  25 个真实订阅未丢失。
