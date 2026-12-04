# SubHub 全面审计报告（2026-12-04 · R7）

审计对象：`D:\workspace\sub-aggregate`，`master` 分支，基线提交 `17c6589`。
审计方式：只读代码与文档、运行现有门禁；本报告不修改任何代码。

## 一、现状描述

- 规模：Rust 源码 24 个文件、约 72.8 万字节；前端 `webui/` 为 1 个 HTML、
  1 个 CSS、1 个 JS，共约 12.5 万字节。
- 结构：`core` 8 个 Rust 文件（模型 / 解析 / 算子 / 导出 / 测速），
  `server` 15 个（axum、SQLite、抓取、处理器、测速编排、测试），`app` 1 个
  （Tauri v2 壳）；依赖方向仍是 `core ← server ← app`，没有反向依赖。
- 文档：`README.md` 836 行，`CHANGELOG.md` 1004 行，
  `docs/protocol-reference-index.md` 322 行；现有审计报告到
  `AUDIT-REPORT-2026-12-01-R6.md`。
- 测试基线：`cargo test --workspace --locked` 为 179 个 core + 64 个 server
  用例通过，1 个需要真实引擎的用例 ignored；隔离 E2E、Playwright WebUI
  smoke、前端语法、flake8、markdownlint 均已在 CI 或本地通过。
- 运行态：发行版 `target/release/subhub-app.exe` 已由 `17c6589` 构建并运行，
  `/api/health` 返回 `{"status":"ok","test_mode":false}`。

## 二、问题清单

### A1（中，文档一致性）README 的 P0–P31 状态列表漏掉 P14

- 位置：`README.md` 第 42–46 行，P13 直接跳到 P15。
- 描述：README 顶部声明“P0 ~ P31 全部完成”，但阶段列表没有 P14；
  `CHANGELOG.md` 第 873 行明确记录了 P14「单节点 YAML 复制」。这是可被读者
  直接看到的阶段编号断档。
- 影响范围：只影响文档可信度与交接阅读，不影响运行时代码。
- 建议：在 P13 与 P15 之间补一条 P14，内容按 CHANGELOG 的「单节点 YAML
  复制（跨客户端 1:1 比对调试）」写，状态 ✅。
- 涉及文件：`README.md`。
- 验证方式：`rg -n "P14" README.md` 能看到该条；`npx --yes
  markdownlint-cli2 README.md` 通过。

### A2（低，代码写法）`insert_transport_opts` 的三处 `unwrap()` 依赖布尔守卫

- 位置：`core/src/export.rs` 第 378–406 行。
- 描述：`p.host.clone().unwrap()`（WebSocket Host 头、HTTP/2 host 列表）和
  `p.service_name.clone().unwrap()`（gRPC）都先由 `has_host` / `has_svc`
  判断非空。当前逻辑安全，但“判空布尔”和“取值”是两份独立条件；后续若有
  人只改其中一处，就会在畸形节点上 panic。
- 影响范围：导出路径，属于潜在维护陷阱，不是当前可复现的功能错误。
- 建议：改成 `if let Some(host) = p.host.as_deref().filter(|s|
  !s.is_empty())` 一类的一次性取值，让判空与取值共用同一个 `Option`；行为
  保持不变。
- 涉及文件：`core/src/export.rs`。
- 验证方式：`cargo test -p subhub-core` 全绿；`cargo clippy --locked
  --all-targets -p subhub-core -- -D warnings` 零警告；现有 ws / h2 / grpc
  导出测试继续通过。

### A3（低，测试严谨性）Gecko 非法包大小只断言了 clash，没有断言 sing-box

- 位置：`core/src/export.rs` 第 1753–1774 行，测试
  `hysteria2_gecko_packet_sizes_are_ignored_for_salamander_and_invalid_pairs`。
- 描述：Salamander 分支同时断言了 clash 与 sing-box 都不出现包大小键；但
  “Gecko 且 min > max”分支只断言了 clash，没有断言 sing-box。若未来
  sing-box 导出分支被改坏，这个用例不会失败。
- 影响范围：测试覆盖缺口，当前实现经人工阅读是正确的
  （`normalize_gecko_packet_sizes` 返回 `(None, None)`，导出层不会写键）。
- 建议：在 min > max 的 clash 断言后补 sing-box 断言：
  `!sb.contains("min_packet_size")` 且 `!sb.contains("max_packet_size")`。
- 涉及文件：`core/src/export.rs`。
- 验证方式：`cargo test -p subhub-core hysteria2_gecko_packet_sizes` 通过；
  故意把 sing-box 分支改成无条件写键时该用例应失败。

### A4（低，工程规范 / 覆盖率证据）本机无法产出可信的行覆盖率数字

- 位置：本机 Rust 工具链与 CI 配置。
- 描述：`cargo llvm-cov 0.9.2` 在默认 GNU 工具链下，构建脚本报
  `can't find crate for profiler_builtins`；显式 MSVC 目标又缺目标 std。
  `cargo audit` 未安装。CI 当前没有覆盖率任务，也没有依赖漏洞扫描任务。
- 影响范围：不影响已通过的 243 个用例和 E2E，但“覆盖率 golden”缺少可复现
  的百分比证据；这是验证口径缺口，不是代码缺陷。
- 建议：短期在交付说明中明确“覆盖率以测试矩阵 + E2E 证据为准，行覆盖率未
  量化”；中期在 Linux CI 增加 `cargo llvm-cov`（只上传 lcov / 不设硬阈值，
  先观察基线）与 `cargo audit`，再决定是否设阈值。不要在 Windows 本机继续
  重复失败的覆盖率命令。
- 涉及文件：`.github/workflows/ci.yml`、`README.md` 或 `docs/` 的验证说明。
- 验证方式：CI 任务能产出 `lcov.info` 工件；`cargo audit` 在锁定依赖上可
  运行。此项需要联网与 CI 运行，当前本地环境无法完成，标记 `pending`。

## 三、改进建议（按优先级）

- **A1（中）**：补 README 的 P14 条目。可并行。涉及 `README.md`。
- **A2（低）**：去掉 `insert_transport_opts` 的隐式 unwrap。可并行。涉及
  `core/src/export.rs`。
- **A3（低）**：补 Gecko 非法对的 sing-box 断言。与 A2 串行（同文件）。涉及
  `core/src/export.rs`。
- **A4（低）**：覆盖率 / 依赖审计口径补齐。需串行。涉及
  `.github/workflows/ci.yml`、`README.md`。

执行顺序建议：A1 独立做；A2 → A3 同文件串行；A4 标记 pending，等 CI 环境
可用再补。A3 与 A2 都改 `export.rs`，不能并行。

## 四、七个维度结论

1. **文档一致性**：发现 A1；`docs/protocol-reference-index.md` 的 37 个测试
   索引函数均能在源码中找到，相对链接扫描 0 个失效。
2. **文档缺漏**：P31 的 URI / Clash / sing-box / Surge 字段映射、默认值、
   上限和测试索引都已写入 `README.md`、`CHANGELOG.md`、`AGENTS.md`、
   `docs/protocol-reference-index.md`；本维度未发现新的关键缺漏。
3. **架构优化点**：`core` 无 IO、`server` 承担状态与 IO、`app` 只做壳，
   P31 沿用既有“模型归一 → 解析 → 导出”路径；本维度未发现需要在本轮改动
   的结构问题。
4. **代码写法**：发现 A2；全仓库无 `TODO/FIXME/HACK`、无 `unsafe`；生产路径
   其余 `unwrap/expect` 集中在启动不变量和测试代码。
5. **测试覆盖率**：243 个用例 + 隔离 E2E 覆盖 P31 的 URI / Clash / sing-box
   / Surge 分支；发现 A3 的 sing-box 非法对断言缺口；行覆盖率因 A4 的工具链
   问题无法量化。
6. **测试严谨性**：现有断言检查具体字段值而不是“只断言不 panic”；Surge 用例
   同时断言 `gecko-password` 存在和 `packet-size` 不存在，不是空断言；除 A3
   外未发现“跑通即通过”的用例。
7. **工程规范**：工作区 `git status` 干净；CI 覆盖 core/server 测试、clippy、
   fmt、前端语法、flake8、隔离 E2E、Playwright smoke、Tauri check 和
   Gitleaks；本维度除 A4 的覆盖率 / 依赖审计口径外未发现新问题。

## 五、审计结论

- 本轮没有高危问题，没有发现 P31 的功能性错误。
- 需要修的三项是 A1（文档断档）、A2（隐式 unwrap 维护陷阱）、A3
  （sing-box 非法对断言缺口）。
- A4 是环境与验证口径问题，当前标记 `pending`，不阻塞代码修复；交付时必须
  如实说明“行覆盖率未量化”，不能宣称已有覆盖率百分比。
