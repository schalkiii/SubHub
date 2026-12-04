# SubHub 审计报告 R10（P32 收尾复审）

日期：2026-12-04
范围：`dc10b11..222bb33` 加当前工作区；重点复核 R9 四项是否闭环，并重新扫安全边界、
覆盖率门禁和 HTTP 写入路径。
基线：`cargo test --workspace` 247 通过（core 179 + server 68，1 个真实引擎用例 ignored）；
`cargo fmt --check`、Clippy、flake8、markdownlint 均通过。覆盖率采用 CI 运行
`47249162525` 的数据：core 92.64%、core + server 74.30%。

## 一、现状描述

- 仓库 24 个 Rust 源文件（约 17.3k 行）、3 个 WebUI 文件，根目录 3 份 Markdown，
  `docs/` 12 份 Markdown；workspace 版本 `0.2.0`，分支 `master`。
- `core` 是纯库（模型 / 解析 / 算子 / 导出 / 测速），`server` 是 axum HTTP 与 WebUI
  托管，`app` 是 Tauri v2 壳，`webui` 是原生 JS。
- R9 的 A1/A2/A3/A4 已闭环：README 到 P32、CHANGELOG 测试数 247、覆盖率阈值和本地命令
  已写入文档、只读接口补了响应体断言、`upload-artifact` 升到 v5。
- CI 九个 job 已全绿；覆盖率门禁 `scripts/coverage_gate.py` 的当前口径是 core ≥90%、
  core + server 合计 ≥70%。

## 二、七维度结论

1. 文档一致性：**未发现新问题**。R9 的旧口径已清除，全文搜索 `243`、`P0 ~ P31`、
   `upload-artifact@v4` 均无命中。
2. 文档缺漏：**未发现新问题**。覆盖率阈值、命令、产物名和 CI 门禁已写入 README/AGENTS。
3. 架构优化点：**未发现新问题**。`build_router` 统一生产与测试路由，`LockExt` 统一
   毒锁恢复，模块边界没有新的交叉依赖。
4. 代码写法：**有问题**。`core/src/model.rs` 地区识别仍在生产路径用
   `chars().next().unwrap()`；`server/src/lib.rs` 的 Origin 校验只比主机名，没有比端口。
5. 测试覆盖率：**有已知缺口**。server 49.42%，`import_raw`、重命名、删除等写入路径没有
   HTTP 层测试；core 92.64% 已达标。
6. 测试严谨性：**有问题**。覆盖率门禁没有要求 lcov 必须包含 server 记录，server 记录
   整体消失时仍可能靠 core 分数通过；同源校验也没有“同主机不同端口”的反例测试。
7. 工程规范：**未发现新问题**。CI job、缓存、超时、密钥扫描、Tauri 检查均正常；
   `upload-artifact@v5` 已生效。

## 三、问题清单与改进建议

### A1（中，代码写法 / 安全边界）

- 位置：`server/src/lib.rs::same_origin_host` 与 `admin_auth`。
- 问题：`same_origin_host` 先用 `authority_host` 把 Origin 和 Host 都削成主机名，
  端口被丢掉。请求 `Host: 127.0.0.1:3005`、`Origin: http://127.0.0.1:9999`
  会被判为同源；`https://127.0.0.1:3005` 也会被接受。
- 影响：本机另一个端口上的页面可以绕过 Origin 这层防护；与 README/AGENTS 写的
  “同源 Origin”不一致。自定义请求头和 CORS 仍是第二层，但不应该靠第二层兜底。
- 建议：改成比较完整 authority（主机 + 端口，IPv6 保留方括号），Origin 必须能
  剥出 `http://` 或 `https://` 且不含路径 / 查询 / 片段；补两条测试：
  同主机不同端口返回 403，同主机同端口返回 200。
- 涉及文件：`server/src/lib.rs`、`server/src/tests.rs`。
- 验证：`cargo test -p subhub-server remote_admin_requires_token_but_public_routes_stay_open`
  通过；把端口比较删掉时新断言应失败。
- 优先级：高；可并行：是（只改 server 源文件与测试，不与覆盖率脚本重叠）。

### A2（中，测试严谨性 / 工程规范）

- 位置：`scripts/coverage_gate.py::summarize`。
- 问题：`total_lines` 统计 lcov 里所有记录，只有 `core_lines` 被单独检查；没有
  `server_lines` 变量，也没有“server 记录必须存在”的判断。若 `cargo llvm-cov`
  因包名或参数变化只产出 core 记录，total 等于 core 的 92%，仍然通过 70% 下限。
- 影响：覆盖率门禁会在 server 完全没统计时给出绿色结果，属于“门禁看起来生效、
  实际漏检”。
- 建议：分别累计 core 和 server 的命中 / 行数，只把这两个目录计入 total；
  任一日录没有记录就显式失败；输出 server 一行；用 `with open(...)` 关闭文件。
  增加一个最小 Python 单测：只有 core 记录的 lcov 必须被拒绝，core + server
  记录才通过。
- 涉及文件：`scripts/coverage_gate.py`、`scripts/tests/test_coverage_gate.py`、
  `.github/workflows/ci.yml`（flake8 job 增加 `python3 -m unittest discover`）。
- 验证：`python3 -m unittest discover -s scripts/tests -v` 通过；构造只有 core 的
  lcov 时脚本返回 1。
- 优先级：高；可并行：是（只改脚本、脚本测试和 CI 的一步，不与 A1 重叠）。

### A3（低，代码写法）

- 位置：`core/src/model.rs:933`。
- 问题：`t[code.len()..].chars().next().unwrap()` 在生产路径解包；当前能保证
  前缀是 ASCII 且后缀非空，所以不会 panic，但依赖“前缀一定是 ASCII”的隐含前提。
- 影响：以后给地区表加非 ASCII 代码或改匹配方式时，切片可能落在字符边界外，
  由 `unwrap` 变成 panic。
- 建议：改成 `t[code.len()..].chars().next().is_some_and(|c| !c.is_alphabetic())`，
  不改变匹配语义；补一个带非 ASCII 后缀的回归用例。
- 涉及文件：`core/src/model.rs`。
- 验证：`cargo test -p subhub-core region` 通过；新增用例覆盖 `cn节点` 这类后缀。
- 优先级：低；可并行：是（只改 core 模型与测试）。

### A4（中，测试覆盖率）

- 位置：`server/src/tests.rs`；覆盖数据来自 CI `47249162525` 的 `lcov.info`。
- 问题：server 行覆盖率 49.42%，`handlers/subscription.rs` 50.66%。`import_raw`
  （粘贴导入）、`rename_subscription`、`delete_subscription` 没有 HTTP 层测试；
  现有测试主要覆盖只读路由、设置写入和空批量操作。
- 影响：导入、重命名、删除是用户最常用的写操作，回归只能在手工 E2E 发现。
- 建议：补两条 HTTP 测试：一条验证空内容返回 400、合法节点导入返回 200 且
  store 增加；一条导入后重命名、删除，验证列表与 404。测试节点用 `127.0.0.1`
  回环地址，测速会直接跳过，不访问外网。
- 涉及文件：`server/src/tests.rs`。
- 验证：`cargo test -p subhub-server` 通过；覆盖率任务中 server 行覆盖率高于当前
  49.42%，且不低于合计 70% 门禁。
- 优先级：中；可并行：是（只改 server 测试，与 A2 脚本不重叠）。

## 四、优先级与并行性

1. A1（高，安全边界）→ 先改 Origin 校验与反例测试。
2. A2（高，覆盖率门禁）→ 与 A1 可并行，文件和写集不重叠。
3. A4（中，HTTP 写入测试）→ 与 A1/A2 可并行，但会改 `server/src/tests.rs`，
   与 A1 的测试改动同文件，实际执行时串行排在 A1 之后。
4. A3（低，生产 unwrap）→ 可最后做，单独跑 core 测试。

完成以上四项后做 R11 复审：如果七维度无新问题，且 CI 覆盖率、测试、文档、安全边界
全部闭环，再进入 golden 交付判定。
