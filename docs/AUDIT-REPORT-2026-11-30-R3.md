# SubHub 项目第三轮审计报告（2026-11-30）

> 审计基线：`5cbdd8d`。
>
> 审计范围：核心解析/导出/测速、服务端并发与持久化、桌面端、WebUI、E2E、CI、当前文档和工作区。
>
> 审计方式：核心、服务端、前端与工程三条只读审计线并行复核，主线程核对代码、运行 194 个测试、全 workspace Clippy 和格式检查。本文记录问题、处置范围和验证方式。

## 一、现状描述

项目仍为 Rust workspace：`subhub-core`、`subhub-server`、`subhub-app`，版本
`0.2.0`。核心与服务端源码约 1.2 万行，WebUI 原生 JavaScript 约 2 千行；当前有
194 个内联 Rust 测试（core 154、server 40）。项目具备 TCP/HTTP 双延迟、mihomo
共享批次、sing-box 逐节点探测、SQLite 持久化、SSE 进度、多格式导出和桌面壳。

基线测试、Clippy、fmt 全部通过。第三轮风险集中在多目标配置解析、节点身份、
DNS/取消边界、旧库迁移、设置写入、存储型 XSS、E2E 隔离、公开上传过滤和远程
管理访问。核心分层清楚，本轮不重排模块。

## 二、七维度结论

### 2.1 文档一致性

README 的订阅摘要字段和 SSE 事件类型仍与实现不一致；引擎失败语义、E2E
安全门禁和远程管理风险说明基本准确。

### 2.2 文档缺漏

缺少 Xray 多目标/多用户展开规则、Surge 凭据转义规则、远程管理令牌配置方式、
测试服务标记和旧库摘要迁移说明。

### 2.3 架构优化点

`server/src/lib.rs` 仍偏大，但本轮不拆文件。多实例启动清理、DB 全量快照和
管理 API 同监听器是架构风险；本轮用进程级文件锁和远程管理鉴权收敛边界。

### 2.4 代码写法

确认 TUIC 指纹漏密码、Xray 只取首目标/首用户、普通 TLS 导出漏 uTLS、Surge
部分凭据未转义、DNS 并发重复解析且只试首地址、取消时在途结果丢失、非有限
带宽破坏排序，以及旧库 `NULL` 摘要导致保存失败。

### 2.5 测试覆盖率

上述分支均缺少针对性回归；另缺设置写故障/并发、无引擎检测保留、远端管理
鉴权、存储型 XSS、E2E 种子库拒绝、公开上传拦截和桌面多实例测试。

### 2.6 测试严谨性

E2E 只验证 loopback 与 opt-in，仍可能误连真实 3005 实例并删除首个订阅；
部分前端危险操作没有确认，GitHub token 留空保存会清空旧值。

### 2.7 工程规范

`.gitignore` 未忽略 SQLite WAL/SHM；CI 未覆盖前端、Python E2E、Tauri app
和密钥扫描。CI 流水线变更需要单独授权，本轮只修忽略规则，CI 扩展登记为
待决项。

## 三、问题清单

### 核心与测量

- **R3-01（高）** `core/src/parse.rs:866-889`：Xray `vnext/servers` 只取首项，
  `users` 只取首用户，多目标配置静默丢节点。
- **R3-02（高）** `core/src/model.rs:921-932`：TUIC 指纹未包含 password，同地址、
  同 UUID、不同密码的节点会被去重或串用测速结果。
- **R3-03（中）** `core/src/export.rs:464-473`：普通 TLS 的 v2ray 导出遗漏
  `tlsSettings.fingerprint`，uTLS 特性丢失。
- **R3-04（高）** `core/src/export.rs:982-1085`：Surge 多协议凭据未统一转义，
  逗号、换行或等号可破坏配置或注入额外代理行。
- **R3-05（中）** `core/src/speedtest.rs:120-159`：DNS 先查后解析存在并发重复解析，
  且只试首个 IP；双栈首地址失败会把可用端点误判为失败并缓存。
- **R3-06（中）** `core/src/speedtest.rs:237-271`：取消只阻止取下一节点，在途及
  `OnceLock` 等待者仍回调；触发取消的已完成结果反而未发送。
- **R3-07（中）** `core/src/ops.rs:227-239`：NaN 比较退化为 Equal，Inf 参与速度
  排序，排序失去稳定全序。

### 服务端与桌面端

- **R3-08（高）** `server/src/db.rs:263-279`：旧行 `len/hash=NULL` 读取为 i64
  失败，事务回滚，`persist_all` 吞错，重启丢失新变更。
- **R3-09（高）** `app/src/main.rs:24-28`、`server/src/lib.rs:113-124`、
  `server/src/engine.rs:1240-1265`：二次启动会清理首实例正在使用的引擎；异端口
  同库的全量快照可能互删订阅。
- **R3-10（中）** `server/src/handlers/settings.rs:78-211`、
  `server/src/db.rs:361-374`：`meta_set` 吞错仍返回 200；并发 PATCH 可使内存与
  DB 不一致。
- **R3-11（中）** `server/src/engine.rs:59-65`：引擎类型按完整路径猜测，目录名含
  `sing-box` 或二进制改名会误判类型和启动参数。
- **R3-12（中）** `server/src/handlers/nodes.rs:34-72`、
  `server/src/handlers/detect.rs:23-55`：未配置引擎或路径失效时清空国家/解锁并
  落库，违背“未运行不清除旧结果”的语义。
- **R3-13（高）** `server/src/lib.rs:1957-1967,2133-2175`：管理 API 无鉴权且默认
  监听全部网卡，远端可读取凭据、改删数据并经 `proxy-test` 访问任意内网目标。

### 前端、测试与工程

- **R3-14（高）** `webui/app.js:1244-1245`：备份导入可写入任意
  `outbound_country`，渲染未转义，形成存储型 XSS。
- **R3-15（高）** `docs/test_subhub.py:12-24,867-873`：loopback + opt-in 仍可能
  误连真实实例，覆盖设置、清 token 并删除首个订阅。
- **R3-16（高）** `webui/app.js:1663-1710,1745-1765`：Gist 上传忽略
  `unsupported`，排除/正则过滤被静默丢弃，公开内容可能包含用户本想排除的节点。
- **R3-17（中）** `webui/app.js:1114-1123`：已配置 token 时留空保存仍发送空串，
  后端会清空原 token。
- **R3-18（中）** `webui/app.js:673-679,1587-1595,1909-1915`：删除订阅、清理坏
  节点、清理长期订阅均单击即执行，缺少范围确认。
- **R3-19（中）** `.gitignore:4-6`、`.github/workflows/ci.yml:23-49`：WAL/SHM
  未忽略；CI 缺前端、E2E、Tauri app 和密钥扫描。
- **R3-20（中）** `README.md:273-276,287-291,381-386`：订阅摘要字段和 SSE 事件
  类型与实现不一致，外部客户端会取空字段或漏事件。

## 四、改进建议与处置范围

### 本轮修复

- **S1 核心测量与保真**：TUIC 密码进指纹；Xray 展开目标/用户组合；普通 TLS
  导出 uTLS；Surge 凭据统一转义；DNS 单次解析并尝试全部地址；取消后先交付
  在途结果；非有限带宽置底。
- **S2 数据与设置**：旧库 `NULL` 摘要按需重写；设置写入串行且 DB 失败返回错误；
  引擎类型按二进制文件名判断；无引擎/路径失效不清除检测结果。
- **S3 启动与远程访问**：用标准库文件锁保证单实例，成功取得锁后才清理孤儿
  引擎；管理 API 支持 `SUBHUB_ADMIN_TOKEN`，本机请求免登录，远端请求必须
  Bearer 令牌，公开 `/sub` 和健康检查保持匿名。
- **S4 前端与测试安全**：转义国家字段并在备份导入侧校验；E2E 增加测试服务
  标记与空库预检，只删本轮创建数据；Gist 遇到不支持过滤时拒绝上传；token
  留空不清除；危险操作增加确认。
- **S5 工程与文档**：忽略 `*.db-wal`/`*.db-shm`；修正 API 文档并补契约断言；
  同步 README、CHANGELOG、协议索引和记忆。

### 明确暂不做

- **S6 CI 扩展**：修改 CI/CD 流水线需单独授权；本轮登记 job 缺口和验证命令，
  不改 `.github/workflows/ci.yml`。
- **S7 完整撤销系统**：本轮只增加删除范围确认，不引入撤销存储与 UI。
- **S8 管理 API 全面重设计**：本轮保留同监听器和 `/sub` 匿名合同，只增加远端
   Bearer 鉴权；不引入用户体系、RBAC 或独立管理端口。

## 五、优先级与并行性

- **P0**：R3-02、R3-04、R3-08、R3-09、R3-13～R3-16。
- **P1**：R3-01、R3-03、R3-05～R3-07、R3-10～R3-12、R3-17～R3-18。
- **P2**：R3-19（忽略规则）、R3-20。
- **待决**：S6～S8。

核心文件同属一个模块，必须串行；服务端与前端写集不重叠，可在核心修复后
并行推进。所有写集由主 Agent 统一执行，避免并发编辑冲突。

### 结构化写集

- S1 `affected_files`: `core/src/parse.rs`、`core/src/model.rs`、
  `core/src/export.rs`、`core/src/speedtest.rs`、`core/src/ops.rs`。
- S2 `affected_files`: `server/src/db.rs`、`server/src/handlers/settings.rs`、
  `server/src/engine.rs`、`server/src/handlers/nodes.rs`、
  `server/src/handlers/detect.rs`。
- S3 `affected_files`: `server/src/lib.rs`、`server/src/main.rs`、
  `app/src/main.rs`、`webui/app.js`、`webui/index.html`。
- S4 `affected_files`: `webui/app.js`、`server/src/handlers/subscription.rs`、
  `docs/test_subhub.py`。
- S5 `affected_files`: `.gitignore`、`README.md`、`CHANGELOG.md`、
  `docs/protocol-reference-index.md`、`docs/AUDIT-REPORT-2026-11-30-R3.md`。

## 六、验证计划

- 每个核心缺陷先补失败回归，再修实现并立即运行对应测试。
- Xray 2×2 夹具应得到 4 节点；TUIC 仅密码不同应得到不同指纹。
- Surge 注入夹具只能生成合法单行；DNS 首地址失败应尝试次地址且只解析一次。
- 取消测试断言已开始节点均有结果/进度，未开始节点不继续调度。
- 旧库 `NULL` 摘要保存后重启数据不丢；设置写失败返回错误且不假报成功。
- 双进程启动只能有一个持有实例锁；远端无令牌/错误令牌拒绝，本机和 `/sub` 可用。
- XSS canary 不执行；E2E 拒绝种子库；Gist 不支持过滤时零上传请求。
- 全量 Rust/Clippy/fmt、Markdownlint、flake8、JavaScript 语法、隔离 E2E。
- 真实 jmssub 节点做 SubHub/v2rayN 对照及 sing-box 真二进制回归，重建重启
  桌面端核对用户可见结果。

## 七、执行记录

- 2026-11-30：完成第三轮七维度审计，基线 194 个测试、Clippy、fmt 全部通过。
- 2026-11-30：确认 20 项问题，排除“Hysteria2 userinfo 应保留完整 user:pass”
  的误报；Hysteria2 认证只使用密码，原实现正确。
- 2026-11-30：处置范围已确定，等待逐项修复与验证。
- 2026-11-30：完成 R3-01～R3-18、R3-20 修复；R3-19 只修 `.gitignore`，
  CI 扩展按 S6 暂缓。核心/服务端测试增至 206 个，Clippy 零警告。
- 2026-11-30：隔离 DB、端口 3006 的全量 E2E 通过；非空测试库重复运行在
  首次写入前拒绝且订阅数量不变；第二服务进程立即退出，首实例继续服务。
- 2026-11-30：axum 集成测试覆盖远端无令牌 503、错误令牌 401、正确令牌 200、
  本机免登录和 `/sub`/健康检查匿名；无引擎时国家/解锁结果实际 API 回归保留。
- 2026-11-30：XSS canary 经备份导入后国家码被清空，节点渲染无脚本执行；
  Gist 过滤器 helper 返回 `unsupported=true`。内置浏览器面板未附着，点击类
  交互未做指针实测，已登记限制。
- 2026-11-30：独立差异复核补充两项边界：改名 sing-box 通过
  `SUBHUB_ENGINE_TYPE` 显式覆盖；默认拉取代理改为持持久化锁、写库成功后才
  更新内存，失败不假装成功。
- 2026-11-30：`cargo build --release --locked -p subhub-app` 通过，从
  `target/release` 重启桌面端后复测 jmssub：HTTP 成功 6/6，平均 714ms，
  SSE 进度 12/12，健康检查确认非测试模式；最终 E2E 后恢复桌面端再测为
  HTTP 6/6、平均 951ms、进度 12/12。
- 2026-11-30：用户后续授权补齐 S6 CI：新增前端语法、Python flake8、隔离 E2E、
  Tauri app 检查和 Gitleaks 全历史扫描；actionlint 与内嵌 Bash 语法检查通过。
- 2026-11-30：用户后续授权完善引擎取消：单节点与共享批次的启动等待、在途
  请求和信号量等待均响应取消；2 个常规取消用例通过，真实 sing-box 运行中
  取消用例通过。独立复核补充修复共享 delay 当前请求不中断的问题。
- 2026-11-30：用户打开内置浏览器面板后完成三项真实点击回归：GitHub token
  留空保存仍保留旧令牌；删除确认取消时零请求且订阅不变；Gist 遇不支持筛选
  时零上传请求并显示拒绝原因。
- 2026-11-30：最终隔离 E2E 全部通过；发行版重建重启后 jmssub HTTP 6/6、
  进度 12/12，共享取消修复版平均 508ms。
- 2026-11-30：继续审查确认 9 项问题并修复：持久化错误传播、Gist 元数据锁、
  设置原子写、共享引擎参数、DNS 重绑定/CSRF、proxy-test SSRF、E2E 假绿、
  Playwright smoke 和 Gitleaks 全历史扫描。
- 2026-11-30：实际请求回归发现并修复 Axum layer 注册顺序与 ConnectInfo 缺失；
  缺少请求头、恶意 Host、跨站 Origin/Sec-Fetch-Site 均返回 403，公网代理测试
  正常，私网/元数据目标被拒绝。
- 2026-11-30：211 个常规 Rust 测试、Clippy、WebUI smoke、隔离 E2E 通过；
  设置事务回滚、持久化失败 500 和代理目标边界均有自动化回归；发行版重建
  重启后 jmssub HTTP 6/6、进度 12/12，平均 650ms。
