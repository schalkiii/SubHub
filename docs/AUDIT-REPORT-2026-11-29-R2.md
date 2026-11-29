# SubHub 项目第二轮审计报告（2026-11-29）

> 审计基线：`c69559d`。
>
> 审计范围：核心解析/导出/测速、服务端并发与持久化、文档、测试、CI 和工作区。
>
> 审计方式：三条只读审计线并行复核，主线程运行 182 个测试、全 workspace Clippy、
> 格式检查和 neat-freak 盘点。本文记录问题、处置范围和验证结果。

## 一、现状描述

项目仍为 Rust workspace：`subhub-core`、`subhub-server`、`subhub-app`，版本
`0.2.0`。当前有 182 个内联 Rust 测试（core 147、server 35），CI 覆盖 core/server
的 test、clippy、fmt；WebUI 为原生 HTML/CSS/JS，Tauri app 单独构建。

节点测量链路已具备 TCP 探测、mihomo 共享批次、sing-box 逐节点原生 JSON、
HTTP 实测延迟、健康计数、持久化和真实节点回归能力。当前主要风险集中在
边界格式、缓存键、凭据拆分、过滤口径、测试安全和少量服务端故障路径。

## 二、七维度结论

### 2.1 文档一致性

README 的测速可用性说明仍保留“引擎未实际运行时保留 TCP 结论”的旧表述，与当前
“完整测速引擎失败置为未知”的实现不一致。v2rayN、sing-box、mihomo 的支持边界
基本准确。

### 2.2 文档缺漏

E2E 脚本缺少“默认拒绝连接非隔离实例”的安全提示；管理 API 无鉴权、默认监听
全部网卡的风险只在旧审计中记录，README 当前说明不够醒目。

### 2.3 架构优化点

核心分层仍然清晰。服务端 `lib.rs` 仍偏大，但本轮不重排架构；管理 API 与公共
`/sub` 同监听器、SQLite 故障传播、单节点引擎取消是后续架构改进项。

### 2.4 代码写法

确认六个核心缺陷：sing-box AnyTLS 无导入映射、DNS 缓存键缺端口、userinfo
先解码后拆分、Trojan flow 未进指纹、带宽阈值使用未实测估计、Surge TUIC 丢 TLS。

### 2.5 测试覆盖率

现有测试数量充足，但上述六个分支均缺少针对性回归；E2E 还依赖外网和固定端口。

### 2.6 测试严谨性

部分历史夹具仍含真实域名和同一 UUID，违反公开仓库脱敏红线；E2E 默认连接
3005 且会删除首个订阅，误连真实桌面实例时可能造成数据损失。

### 2.7 工程规范

CI 只覆盖 core/server，未覆盖 Tauri app、前端和 Python E2E；Ruff 缓存已清理。
公开仓库凭据卫生需要继续作为提交前硬门禁。

## 三、问题清单

### 核心与测量

- **R2-01（高）** `core/src/parse.rs:635-651`：sing-box AnyTLS 落成 `Other`，
  自己导出的配置无法往返。
- **R2-02（高）** `core/src/speedtest.rs:85,136-143`：DNS 缓存键只有 host，值却含
  port，同域名不同端口会探测错误端点。
- **R2-03（高）** `core/src/parse.rs:1079-1081,1468-1471`：userinfo 先百分号解码
  再拆冒号，`p%3Ass` 会被拆成错误用户名/密码。
- **R2-04（高）** `core/src/model.rs:941-950`：Trojan `flow` 未进指纹，不同 flow
  节点可能被合并或串用测速结果。
- **R2-05（中）** `core/src/ops.rs:150-155`：带宽下限把未实测的 TCP 上行估计
  当真实带宽，质量过滤口径与评分器不一致。
- **R2-06（中）** `core/src/export.rs:1061-1073`：Surge TUIC 未输出 SNI、证书校验、
  uTLS、ALPN，导出后可能握手失败。

### 隐私与测试安全

- **R2-07（高）** `core/src/parse.rs:1663,1681` 与
  `docs/competitive-analysis-and-plan.md:371,408`：历史夹具和文档仍含真实域名、
  同一 UUID 或订阅入口特征。
- **R2-08（高）** `docs/test_subhub.py:12,18-21,854-860`：默认连接 3005，仅注释
  建议隔离，误运行可能删除真实订阅。
- **R2-09（中）** `docs/test_subhub.py:79-108,118-123`：自动测速访问外网域名，
  离线或 DNS 变化时结果不稳定。
- **R2-10（中）** `server/src/handlers/speedtest.rs:278-280`：HTTP 进度分母按全部
  节点计数，不可导出节点被跳过时进度条无法到 100%。

### 服务端

- **R2-11（高）** `server/src/handlers/speedtest.rs:279,369-377`、
  `server/src/lib.rs:933-934,963`：进度使用轮次开始快照，但实际探测在 TCP 后
  重读引擎设置，切换设置会导致总数、结果和摘要互相矛盾。
- **R2-12（高）** `server/src/handlers/speedtest.rs:225-243`：畸形 `ids` 被当成
  空集合，静默退化为全量测速，可能误删未选中节点。
- **R2-13（中）** `server/src/lib.rs:817-830`：无 Content-Length 的响应直接
  `bytes()` 全量读入，超过 16 MiB 才报错，可被内存耗尽攻击。
- **R2-14（中）** `server/src/handlers/subscription.rs:216-231`：重复添加只删除
  旧节点、没有新增节点时不重测，过期健康计数可能落库。
- **R2-15（高）** `server/src/lib.rs:1938-1948,2114-2156`：管理 API 无鉴权且默认
  监听全部网卡，`engine_bin` 可指向任意路径程序。
- **R2-16（高）** `server/src/db.rs:120-139,246-320`：启动读失败返回空库后，下次
  快照可能删除旧订阅；写失败只记日志，API 仍报成功。
- **R2-17（中）** `server/src/engine.rs:825-858,892-941`：单节点引擎任务启动后
  不响应取消，SSE 断开后仍会占住测速锁直到超时。

### 工程规范

- **R2-18（中）** `.github/workflows/ci.yml:23-49`：未覆盖 Tauri app、前端和
  Python E2E，桌面壳回归可能逃过 CI。

## 四、改进建议与处置范围

### 本轮修复

- **S1 核心六项**：只改 `core/src/parse.rs`、`speedtest.rs`、`model.rs`、
  `ops.rs`、`export.rs`，每项先补失败回归再修实现。
- **S2 隐私与 E2E 安全**：合成化真实域名/UUID；E2E 默认要求显式测试地址和
  `SUBHUB_TEST_ALLOW=1`，否则拒绝运行。
- **S3 进度与设置快照**：轮次开始快照引擎路径，进度、探测、持久化共用；跳过
  不可探测节点时补进度事件，保证 `done == total`。
- **S4 服务端故障路径**：畸形 `ids` 返回 400；订阅响应改流式限长；重复添加合并后
  重算健康计数；引擎路径拒绝 UNC 和非普通文件；DB 读取失败或存在无法恢复的
  损坏记录时禁用持久化，避免空库覆盖旧数据。
- **独立复核补充**：同一端点的并发首次探测共享一次拨号结果；空 `ids=[]` 明确
  表示不选择节点，省略 `ids` 才测当前范围全部节点。
- **S5 文档**：统一引擎失败语义，补充 E2E 安全说明和本轮变更记录。

### 明确暂不做

- **S6 管理 API 鉴权与默认监听调整**：涉及局域网 `/sub` 使用方式和前端登录交互，
  保留既有产品取舍，在 README 和本报告中继续提示风险。
- **S7 SQLite 写失败全链路 5xx**：需要改造所有 handler 返回类型，本轮先保证读失败
  不覆盖旧库、写失败事务回滚并记录日志。
- **S8 单节点引擎取消**：需要把取消令牌贯穿 `probe_one/with_engine` 和子进程生命周期，
  作为后续独立改动。
- **S9 E2E 完全离线化与 CI 扩展**：需要本地 mock 订阅服务和 Windows/macOS runner，
  本轮不修改 CI 流水线。

## 五、优先级与并行性

- **P0**：R2-07 隐私、R2-08 E2E 安全、R2-15 引擎路径校验、R2-16 DB 读失败保护。
- **P1**：R2-01～R2-06、R2-11～R2-14。
- **P2**：R2-09、R2-10、R2-18。
- **后续**：S6～S9。

核心六项同属 `core/src`，必须串行；隐私文档、E2E 脚本和服务端修复文件不重叠，
可在核心修复后并行推进。所有写集由主 Agent 统一执行，避免并发编辑冲突。

## 六、测试改进计划

- `singbox_anytls_round_trips`：AnyTLS 导出后重新导入，断言类型、密码、SNI、uTLS。
- `dns_cache_separates_ports`：同一 host 不同端口复用缓存，断言端口不串。
- `percent_encoded_colon_stays_in_password`：SOCKS/HTTP 密码含 `%3A` 时正确拆分。
- `trojan_flow_changes_fingerprint`：仅 flow 不同的 Trojan 指纹不同。
- `unmeasured_bandwidth_does_not_satisfy_minimum`：未实测带宽不参与下限判定。
- `surge_tuic_keeps_tls_options`：SNI、证书校验、uTLS、ALPN 均输出。
- `invalid_ids_return_bad_request`：畸形 ids 零探测并返回 400。
- `skipped_nodes_complete_progress`：不可导出节点也有进度，末条 `done == total`。
- `e2e_requires_explicit_opt_in`：缺少测试环境变量时脚本非零退出。

## 七、执行记录

- 2026-11-29：完成第二轮七维度审计，基线 182 个测试、Clippy、fmt 全部通过。
- 2026-11-29：清理工作区 Ruff 缓存残留。
- 2026-11-29：本轮处置范围已确定，等待逐项修复与验证。
- 2026-11-29：完成 R2-01～R2-08、R2-10～R2-16 的代码修复；R2-09、
  R2-17、R2-18 按 S7～S9 明确暂不做，R2-15 仅完成引擎路径校验，管理 API
  鉴权和默认监听仍作为已知风险保留。
- 2026-11-29：`cargo test --locked -p subhub-core -p subhub-server` 共 194
  个测试通过（core 154、server 40）；全 workspace Clippy 零警告；Rust 格式、
  Markdownlint、flake8、Python/JavaScript 语法检查通过。
- 2026-11-29：缺少 opt-in 时 E2E 脚本按预期拒绝运行；隔离 DB、端口 3006 的
  全量 E2E 为 `ALL CHECKS PASSED`，未连接用户真实实例。
- 2026-11-29：将真实订阅一致性备份到临时 DB，使用 v2rayN 自带 sing-box
  1.14.3 对 jmssub 6 个节点回归：HTTP 实测成功 6/6，平均延迟 748ms，
  SSE 进度 12/12，畸形 `ids` 返回 400；用户原数据库未被修改。
- 2026-11-29：`cargo build --release --locked -p subhub-app` 通过，从
  `target/release` 重启桌面端后再次实测 jmssub：HTTP 成功 6/6，平均
  575ms，SSE 进度 12/12，畸形 `ids` 返回 400。
- 2026-11-29：独立复核发现并发首次端点探测会重复拨号，以及无法恢复的损坏
  JSON 记录可能在下一次保存时被删除；已分别用 `Arc<OnceLock>` 单次探测和
  启动读取失败保护修复。空 `ids=[]` 经核对表示不选择节点，已补测试和文档，
  避免被误改为全量测速。
- 2026-11-29：竞态修复后再次重建并重启桌面端，jmssub HTTP 成功 6/6，
  平均 852ms，进度 12/12；空 `ids=[]` 仅返回 `Done(tested=0)`，不触发全量测速。
