# SubHub 审计报告 R9（覆盖率闭环复审）

日期：2026-12-04
范围：`aa2ef60..dc10b11` 加上当前工作区；重点核对新加的覆盖率任务、路由测试和文档口径。
基线：`cargo test --workspace` 247 通过（core 179 + server 68，1 个真实引擎用例 ignored）；CI 运行
`47249162525` 全部 9 个 job 成功。

## 一、现状描述

- 新增 `.github/workflows/ci.yml` 的 `coverage` job：Linux + `cargo-llvm-cov`，统计
  `subhub-core` 与 `subhub-server`，上传 `lcov.info`。
- 新增 `scripts/coverage_gate.py`：core 行覆盖率下限 90%，core + server 合计下限 70%。
- `server/src/lib.rs` 抽出 `build_router(state, admin_token)`，生产启动与 HTTP 层测试共用同一份
  路由和中间件注册顺序。
- `server/src/tests.rs` 新增 4 个 HTTP 层测试：只读路由、设置写入与非法监听地址、未知 ID 的变更
  接口、空批量导入/清理。
- 实测覆盖率：core 92.64%（6070/6552），core + server 74.30%（8457/11382），server 49.42%
  （2387/4830）。`coverage` job 在本轮 CI 中通过。
- 新增代码通过 `cargo fmt`、clippy、flake8、workspace 测试；CI 全部 job 成功。

## 二、七维度结论

1. 文档一致性：**有问题**。README 仍写“P0 ~ P31”，CI 说明没有覆盖率 job；CHANGELOG 仍写
   243 个测试（179 + 64），与当前 247（179 + 68）不一致。
2. 文档缺漏：**有问题**。覆盖率门禁的阈值、本地复现命令、lcov 产物位置没有写进 README/AGENTS。
3. 架构优化点：**未发现新问题**。`build_router` 抽取消除了“生产路由与测试路由各写一份”的漂移
   风险，职责边界清晰。
4. 代码写法：**未发现新问题**。`coverage_gate.py` 无第三方依赖，缺记录时显式失败；路由抽取后
   `run_server` 只保留启动职责。
5. 测试覆盖率：**有已知缺口，但已量化并设门禁**。core 92.64% 达 90% 下限；server 49.42%，
   低覆盖主要集中在 `engine.rs`（24.63%）、`fetch.rs`（27.64%）、`handlers/speedtest.rs`
   （27.73%），这些路径依赖真实引擎、外网或长时序，当前由隔离 E2E 覆盖。合计 74.30% 高于 70%
   下限，不再存在“没有可信覆盖率数字”的问题。
6. 测试严谨性：**有问题**。新增只读路由测试只断言 HTTP 200，没有校验关键响应体；对
   `/api/health`、`/api/settings`、`/api/proxies` 这类有稳定 JSON 契约的接口，状态码通过不足以
   证明返回内容正确。
7. 工程规范：**有问题**。`actions/upload-artifact@v4` 在 CI 中触发 Node.js 20 弃用告警；
   不影响本次结果，但应在下一个门禁维护窗口升到 v5。

## 三、问题清单与改进建议

### A1（中，文档一致性）

- 位置：`README.md` 状态段与“开发与质量门禁”、`CHANGELOG.md` 测试计数。
- 问题：阶段号、CI job 列表、测试数量落后于代码。
- 影响：用户和后续 Agent 会按旧口径判断“没有覆盖率门禁”或“只有 243 个测试”。
- 建议：README 增加 P32（覆盖率门禁）并把状态改为 P0 ~ P32；CI 说明补 `coverage`；本地检查
  补 `cargo llvm-cov` 与 `python scripts/coverage_gate.py`；CHANGELOG 测试计数改为 247。
- 涉及文件：`README.md`、`CHANGELOG.md`、`AGENTS.md`。
- 验证：`markdownlint` 通过；全文搜索 `243`、`P0 ~ P31`、`coverage` 不再出现旧口径。
- 优先级：高；可并行：否（三份文档同一口径，串行改）。

### A2（低，文档缺漏）

- 位置：`README.md` 开发与质量门禁。
- 问题：没有写 core 90% / 合计 70% 两个阈值，也没有写 lcov 产物名。
- 影响：本地改动后无法按 CI 同口径自检。
- 建议：在 README 增加三行：`cargo llvm-cov ... --lcov --output-path lcov.info`、
  `python scripts/coverage_gate.py lcov.info`、产物名 `coverage-lcov`。
- 涉及文件：`README.md`。
- 验证：命令在 Linux CI 与本机可复制执行；阈值与脚本常量一致。
- 优先级：中；可并行：否（与 A1 同一段）。

### A3（低，测试严谨性）

- 位置：`server/src/tests.rs::read_only_api_routes_are_wired_and_return_ok`。
- 问题：只断言 200，未校验响应体。
- 影响：路由返回空对象或错误字段时测试仍绿。
- 建议：对 `/api/health` 断言 `status == "ok"`；对 `/api/settings` 断言 `bind_addr` 存在；
  对 `/api/proxies` 断言 `total == 0` 且 `items` 为空数组。其余路由保留 200 断言。
- 涉及文件：`server/src/tests.rs`。
- 验证：`cargo test -p subhub-server
  read_only_api_routes_are_wired_and_return_ok` 通过；故意改坏字段时测试应失败。
- 优先级：中；可并行：是（只改测试文件，与文档改动无重叠）。

### A4（低，工程规范）

- 位置：`.github/workflows/ci.yml` 的 `Upload lcov`。
- 问题：`actions/upload-artifact@v4` 触发 Node.js 20 弃用告警。
- 影响：未来 GitHub 强制 Node.js 24 时该步骤可能失效，覆盖率产物丢失。
- 建议：升级到 `actions/upload-artifact@v5`；其余参数不变。
- 涉及文件：`.github/workflows/ci.yml`。
- 验证：下一次 CI `coverage` job 成功，告警消失，`coverage-lcov` 产物仍可下载。
- 优先级：低；可并行：是（只改 workflow，与 A3 无重叠）。

## 四、优先级与并行性

1. A1 + A2（串行，同一文档段）→ 文档口径统一。
2. A3（可与 A1/A2 并行）→ 测试断言补强。
3. A4（可与 A1/A2/A3 并行）→ CI 产物 action 升级。

完成以上四项后做 R10 复审：如果七维度无新问题，覆盖率门禁、测试、文档、CI 均闭环，可进入
golden 交付；否则继续下一轮。
