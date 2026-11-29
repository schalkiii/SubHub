# SubHub 项目审计报告（2026-11-29）

> 审计范围：`core/`、`server/`、`app/`、`webui/`、`tools/`、`docs/`、根目录文档与 CI 配置。
>
> 审计方式：全量结构盘点、关键路径代码阅读、文档与实现交叉核对、测试与静态检查基线实跑。本文同时记录审计发现和本轮处置结果。

## 一、现状描述

### 1.1 规模与结构

项目是 Rust workspace，版本 `0.2.0`，由三个 crate 组成：

- `subhub-core`：模型、订阅解析、合并去重、算子、导出、评分、测速。
- `subhub-server`：axum HTTP 服务、SQLite 持久化、WebUI 托管。
- `subhub-app`：Tauri v2 桌面壳，内嵌同一个 server。

排除 `target/`、`local/`、`.codebuddy/`
后，Rust 与 WebUI 共有 24 个源文件，约 1.46 万物理行；其中 Rust
21 个文件、14,635 行，WebUI
3 个文件、2,716 行。当前有 159 个内联 Rust 测试（core 135、server
24），另有一个手动端到端脚本 `docs/test_subhub.py`。

### 1.2 v2rayN 订阅能力结论

**支持 v2rayN 常见的 Base64 URI 列表订阅，也支持 Xray/v2rayN 的 `outbounds`
JSON 配置。**

- 可直接导入 Base64 包装的 `vmess://`、`vless://`、`trojan://`、`ss://`
  等 URI 列表；这是 v2rayN 分享链接常见的订阅形态。
- 可导入 Xray/v2rayN 的 `outbounds[]`
  JSON 对象或裸数组，并支持导出为 v2rayN 可读取的 `outbounds` 数组。
- **不支持** SIP008
  JSON 订阅，也不支持把任意扁平 JSON 节点数组当作 v2rayN 订阅。这两种形态不是 v2rayN 的标准分享链接订阅，本轮不扩展该格式。
- `base64` 导出格式是 Clash YAML 的 Base64，不是 v2rayN URI 列表的 Base64。

### 1.3 质量基线

- `cargo test --locked -p subhub-core -p subhub-server`：159 个测试全部通过。
- `cargo fmt --all -- --check`：通过。
- `cargo clippy --locked --all-targets -p subhub-core -p subhub-server -- -D
  warnings`：通过，零警告。
- `cargo llvm-cov`：本机 Windows GNU 工具链缺少
  `profiler_builtins`，无法生成行覆盖率；MSVC 工具链未安装
  `llvm-tools`。本轮不擅自安装工具链组件，改用“已有测试数 + 已确认未覆盖分支数”记录覆盖缺口。
- `markdownlint`：基线时 README、CHANGELOG 和历史文档存在大量既存格式问题。
  用户选择全量格式化后，本轮涉及的 README、CHANGELOG、AGENTS、审计报告和
  协议索引全部通过零错误检查。

## 二、七个维度结论

### 2.1 文档一致性

发现两类漂移：

- `README.md:12` 仍写“P0 ~ P25 全部完成”，同页状态表已列到 P28。
- README 的导入格式表没有明确区分“v2rayN 标准 URI 订阅”与“SIP008/任意扁平 JSON”，容易被理解为支持所有 v2rayN 相关
  JSON。

其余启动命令、端口、DB 路径、导出格式和协议矩阵与当前实现一致。

### 2.2 文档缺漏

v2rayN 订阅的边界说明不足；四个解析缺陷中，AnyTLS YAML、VLESS 缺省安全层、Trojan
gRPC 服务名、sing-box HTTP 往返均没有对应回归测试或文档约束。

### 2.3 架构优化点

`core` 纯逻辑、`server` 负责 IO、`app`
只做桌面壳的分层清晰，本轮未发现需要改架构的高置信问题。`server/src/lib.rs`、`core/src/parse.rs`、`webui/app.js`
偏大，但拆分会扩大回归面，列为后续独立优化项，不在本轮执行。

### 2.4 代码写法

确认四个可复现的解析缺陷：

1. Clash YAML 的 `type: anytls` 没有映射到 `ProxyType::AnyTls`，会变成 `Other`
   并在导出时被过滤。
2. VLESS URI 省略 `security` 时默认启用 TLS；VLESS 规范默认值是 `none`。
3. Trojan URI 的 gRPC `serviceName`
   未读取，导出到 v2ray/Clash/sing-box 时丢失服务名。
4. sing-box 导出器会写出 `type: "http"`，但解析器没有该类型映射，无法往返。
5. `persist_all` 先取内存快照再抢持久化锁，旧快照可能最后写入并覆盖新快照；
   `save_rows` 写失败后仍继续提交，可能留下半份数据。
6. 指纹把 `|` 替换成未转义的 `#`，导致 `a|b` 与 `a#b`
   碰撞，合并或增量刷新可能静默丢节点。
7. 当前 Windows GNU 工具链下 `cargo check -p subhub-app` 必然失败：tauri-build
   2.6.3 多回溯一层目录，读取不存在的 `target/debug/build/build`。
8. SSE 断开后 TCP 阶段虽停止，仍可能继续启动引擎；shared 引擎批次绕过全局进程上限。
9. 订阅返回 0 节点时日志打印正文前 400 字符，可能把密码或 token 写入日志。

### 2.5 测试覆盖率

现有 159
个测试覆盖了主要协议、导出格式、持久化和处理器路径。上述四个解析分支均无专门用例；持久化回滚、指纹碰撞、自动删除后的健康计数、日志脱敏也缺少回归保护。本轮计划新增对应测试，覆盖正常路径和关键边界。行覆盖率因工具链限制未量化，不虚构覆盖率百分比。

### 2.6 测试严谨性

现有测试普遍使用明确字段断言和往返测试，不是“跑通即通过”。缺口集中在：

- Clash AnyTLS 只测了 URI，没有测 YAML 导入。
- VLESS 只显式测了 `Security=None`，没有测省略 `security`。
- Trojan 没有测 URI gRPC 服务名到 v2ray 导出的保留。
- sing-box HTTP 只测了导出，没有测导出后再导入。

### 2.7 工程规范

CI 已覆盖 core/server 的 test、clippy、fmt；工作区基线干净。Tauri
app 在当前工具链下无法通过
`cargo check`，说明现有 CI 绿灯漏掉了用户真正运行的桌面端。前端和 Python 端到端脚本未进入
CI，且脚本依赖外网和固定端口，也属于已存在的工程覆盖缺口。

公开仓库凭据卫生仍需外部闭环：`CHANGELOG.md:20`
明确记录历史泄露的 token、分享链接和 AnyTLS 密码必须在服务商侧轮换。仓库代码无法证明该动作已完成。

## 三、问题清单

- **A1（高）** `core/src/parse.rs:485-496`：Clash AnyTLS 类型映射缺失。AnyTLS
  YAML 节点变成 `Other`，导出时被过滤。
- **A2（中）** `core/src/parse.rs:1215-1218`：VLESS 缺省 `security`
  被当成 TLS。明文 VLESS 节点被错误启用 TLS，必然握手失败。
- **A3（中）** `core/src/parse.rs:1238-1260`：Trojan gRPC 服务名未解析。gRPC
  Trojan 节点导出后缺服务名，无法连接。
- **A4（中）** `core/src/parse.rs:627-642`：sing-box
  HTTP 类型未映射。本项目导出的 sing-box HTTP 节点无法重新导入。
- **D1（低）** `README.md:12`：状态说明停留在 P25，与状态表矛盾。
- **D2（低）**
  `README.md:271-286`：v2rayN 订阅格式边界不明确，用户可能误以为支持 SIP008 或任意扁平 JSON。
- **S1（高）**
  `CHANGELOG.md:20`：历史泄露凭据的外部轮换状态未知。公共历史中的凭据可能仍然有效，代码无法修复。
- **A5（高）**
  `server/src/lib.rs:1231-1257`、`server/src/db.rs:246-327`：持久化快照与锁顺序不一致，写失败仍提交；自动删除节点后未重算健康计数。
- **A6（高）** `core/src/model.rs:919-926,1042-1048`：指纹分隔符转义不充分，
  `a|b` 与 `a#b` 会生成同一指纹；Trojan
  gRPC 服务名未进指纹，ALPN 逗号拼接也会碰撞。
- **A7（高）** `app/build.rs:1-11`、`tauri-build 2.6.3`：Windows
  GNU 下 app 检查因上游目录计算 bug 失败。
- **A8（中）** `server/src/handlers/speedtest.rs:273-345`、
  `server/src/engine.rs:360-407`：断开后仍可能跑引擎，shared
  批次绕过全局进程上限；取消后还可能把部分结果写入并触发失败计数。
- **A9（中）**
  `server/src/handlers/subscription.rs:146-157,689-696`：0 节点日志输出订阅正文，且 URL 路径可能含
  token，可能泄露凭据。
- **A10（中）**
  `README.md:106,122,150,195-196,365,376`、`AGENTS.md:18`：重置、构建、API
  方法、引擎回退语义和设置同步清单存在文档漂移。
- **E1（低）**
  `.github/workflows/ci.yml:23-49`：app、前端、端到端脚本未进 CI。桌面壳和页面回归依赖人工验证。

## 四、改进建议

### S1：修复四个解析缺陷

- 具体做法：在 `core/src/parse.rs`
  做最小映射和默认值修复；每个缺陷先补失败测试，再改实现，最后跑 core 全量测试。
- 涉及文件：`core/src/parse.rs`。
- 验证方式：四个新增回归测试、core 全量测试、server 全量测试、fmt、clippy。

### S2：同步文档与变更记录

- 具体做法：修正 README 状态，增加 v2rayN 订阅边界说明；CHANGELOG 增加本轮修复和测试记录；本审计报告记录处置结果。
- 涉及文件：`README.md`、`CHANGELOG.md`、 `docs/AUDIT-REPORT-2026-11-29.md`。
- 验证方式：文档与代码交叉核对、全部涉及文档 markdownlint、链接检查。

### S3：外部凭据轮换

- 具体做法：在服务商侧轮换历史泄露的订阅 token、分享链接和 AnyTLS 密码，并清理个人 Gist 中的相同链接。
- 涉及文件：无。
- 验证方式：旧凭据失效、服务商控制台确认轮换。该项标记
  `pending`，不由代码改动代替。

### S4：扩展 CI 覆盖面

- 具体做法：为 Tauri app 构建、前端静态检查和 Python 端到端脚本增加独立 job。
- 涉及文件：`.github/workflows/ci.yml`、可能的测试脚本。
- 验证方式：CI 实跑。本轮标记
  `out-of-scope`，避免在没有 Windows/macOS 实机验证条件时引入不稳定门禁。

### S5：修复持久化一致性与健康计数

- 具体做法：`persist_all` 先取持久化锁，再取 store 锁并持有到写入完成；
  `save_rows` 返回错误并在任何写入失败时回滚事务；自动删除节点后重算健康度。
- 涉及文件：`server/src/lib.rs`、`server/src/db.rs`。
- 验证方式：新增 SQLite 故障注入回滚测试；扩展自动删除测试检查健康计数；并发代码路径审查。

### S6：修复指纹碰撞

- 具体做法：指纹字段同时转义反斜杠和分隔符，保持普通字段指纹不变；Trojan
  gRPC 服务名纳入指纹，ALPN 列表元素转义逗号。
- 涉及文件：`core/src/model.rs`。
- 验证方式：新增 `|`、`#`、`\` 组合的碰撞回归测试；core 全量测试。

### S7：修复 Windows GNU 下的 Tauri 检查

- 具体做法：在 `app/build.rs` 中绕过 tauri-build
  2.6.3 的目录回溯 bug，并把 WebView2Loader.dll 复制到真正的目标目录。
- 涉及文件：`app/build.rs`。
- 验证方式：`cargo check --locked -p subhub-app`。

### S8：闭合测速取消与引擎进程上限

- 具体做法：流 Drop 置位取消标记；TCP 阶段取消后不再进入引擎阶段；等待许可后重新检查；shared 批次获取全局进程许可；取消后不写回部分结果。
- 涉及文件：`server/src/handlers/speedtest.rs`、`server/src/lib.rs`、
  `server/src/engine.rs`。
- 验证方式：server 全量测试、真实引擎冒烟、代码路径审查。

### S9：日志脱敏与文档对齐

- 具体做法：0 节点日志只记录 scheme、host、端口、字节数和格式特征，不输出正文或路径；修正 README 与 AGENTS
  的过期规则，并把设置同步清单放入 tracked 规则文件。
- 涉及文件：`server/src/handlers/subscription.rs`、`README.md`、`AGENTS.md`、
  `.codebuddy/memory/MEMORY.md`。
- 验证方式：canary 日志测试、文档交叉核对、全部涉及文档 markdownlint。

## 五、优先级与并行性

- **P0**：S3 外部凭据轮换。独立，可由用户并行处理。
- **P1**：S5 持久化、S6 指纹、S7
  Tauri 检查。均可能造成数据丢失或用户实际运行路径不可构建，优先修复。
- **P2**：S1 四个解析缺陷、S8 测速取消与进程上限、S9 日志脱敏。
- **P3**：S2/S9 文档同步。与代码文件不重叠，可与代码修复并行；本轮串行执行以便记录验证结果。
- **后续**：S4 CI 扩展。独立，不在本轮执行。

## 六、测试改进计划

- `clash_anytls_yaml_is_parsed_and_exportable`：覆盖 A1。输入合成 AnyTLS
  YAML，含密码、SNI、指纹，并另含缺密码节点；检查正常节点为
  `AnyTls`、TLS 开启且可导出，缺密码节点不可导出。
- `vless_uri_without_security_defaults_to_plaintext`：覆盖 A2。输入省略
  `security` 与显式 `Security=None` 两条 VLESS URI；检查两条均为
  `tls = Some(false)`，且不是REALITY。
- `trojan_grpc_service_name_survives_v2ray_export`：覆盖 A3。输入
  `type=grpc&serviceName=...` 的 Trojan URI；检查解析保留服务名，v2ray JSON 的
  `grpcSettings.serviceName` 一致。
- `singbox_http_outbound_round_trips`：覆盖 A4。导出明文和 TLS
  HTTP 节点为 sing-box JSON 再导入；检查类型、凭据、端口和 TLS 状态逐项一致。
- `save_rows_rolls_back_all_changes_on_write_failure`：覆盖 A5。用 SQLite
  触发器强制第二行写入失败；检查第一行更新也被回滚，旧快照完整保留。
- `auto_remove_after_consecutive_failures`：扩展覆盖 A5。删除节点后检查
  `health.node_count` 与派生计数同步归零。
- `fingerprint_escapes_pipe_hash_and_backslash`：覆盖 A6。对 `|`、`#`、`\`
  的名称与密码组合逐项比较，确保不同输入生成不同指纹。
- `fingerprint_distinguishes_trojan_grpc_service_name` 与
  `fingerprint_distinguishes_alpn_list_boundaries`：覆盖 A6 的剩余碰撞路径。
- `dropping_sse_stream_marks_speedtest_cancelled`：覆盖 A8。流 Drop 后取消标记必须置位。
- `empty_subscription_warning_omits_body_and_credentials`：覆盖 A9。日志消息包含 canary
  正文时不得输出 canary，只允许长度和格式特征。
- Tauri 检查：覆盖 A7。直接运行 `cargo check --locked -p subhub-app`。

## 七、执行记录

- 2026-11-29：完成结构盘点、七维度审计和基线验证。
- 2026-11-29：确认 v2rayN 标准 URI/Base64 订阅与 Xray `outbounds`
  JSON 支持边界。
- 2026-11-29：A1–A9 全部完成代码修复；新增 10 个回归测试，并扩展 1 个既有测试。
- 2026-11-29：测量准确性专项复核追加修复 sing-box 原生配置与 transport、
  AnyTLS/Trojan 导出、认证字段、指纹连接字段、快照锁范围、引擎失败语义、
  测速轮次串行、HTTP 主延迟和健康计数重算；最终
  `cargo test --locked -p subhub-core -p subhub-server` 为
  **182 个测试全部通过**（core 147 + server 35）。
- 2026-11-29：`cargo fmt --all -- --check`、Clippy `-D warnings`、
  `cargo check --locked -p subhub-app`、Python/JavaScript 语法检查全部通过。
- 2026-11-29：隔离 DB、端口 3006 的 `docs/test_subhub.py` 端到端回归 **ALL
  CHECKS PASSED**。
- 2026-11-29：按用户选择全量格式化 README、CHANGELOG、AGENTS、审计报告和
  协议索引；`markdownlint` 全部通过。
- 2026-11-29：`cargo llvm-cov` 因 Windows GNU 工具链缺少 profiler
  runtime 无法运行，行覆盖率未量化；已用测试数与分支缺口记录覆盖情况。
- 2026-11-29：jmssub 的 6 个节点在隔离 DB、当前代码下全部 HTTP 实测可用，
  `latency_ms` 与 HTTP 实测逐项一致，SSE 平均延迟只统计 HTTP 成功节点；
  REALITY 修复后的 release 桌面端已重启验证。
- 2026-11-29：本轮测量逻辑已重建进 release 桌面端并从 `target/release`
  重启；真实 jmssub 6/6 节点再次实测可用，主延迟与 HTTP 实测一致。
- 2026-11-29：sing-box 1.14.3 真实引擎跑测 jmssub 6/6 节点全部 HTTP 实测可用，
  平均 883ms、错误日志 0；据此修复 `run -c` 启动参数并补回归测试。
- 2026-11-29：S3 外部凭据轮换保持 `pending`；S4 CI 扩展为 `out-of-scope`。
