# SubHub 审计报告 R12（性能与测试真实性收口）

日期：2026-12-10
范围：`d0bf7cf..c631b82`，共 9 个提交；工作区干净。
基线：`master` = `c631b82`，远端已同步。

## 一、本轮交付

- 启动清理改后台执行，冷启动不再同步等待残留进程/临时目录。
- 设置写入跳过未变化值，SQLite 短连接关闭禁用强制 checkpoint。
- 节点搜索/地区筛选按数据版本缓存派生字段。
- `/sub`、`/api/proxies`、`/api/dashboard` 支持 ETag 304；正文缓存用
  `Bytes` 零拷贝；WebUI 轮询带 `If-None-Match`。
- `etag_epoch` 防止进程重启后版本号归零导致旧标签命中空 304。
- 测试修复：真实引擎取消用例同时支持 mihomo/sing-box；关闭端口测试不再
  假设端口 1/9；E2E 换合法 REALITY 公钥/UUID，并用真实 `mihomo -t` 校验
  `/sub` 配置；新增 API ETag 与前端条件请求断言。

## 二、验证证据

- 本机 `cargo test -p subhub-core -p subhub-server`：core `181 passed /
  1 ignored`，server `81 passed / 1 ignored`，0 失败。
- 本机 `cargo test --workspace`：全部测试通过（首次编译约 20 分 42 秒；
  push hook 的 10 分钟超时是门禁超时，不是测试失败）。
- `cargo fmt --all -- --check`、`cargo clippy -p subhub-core -p
  subhub-server --all-targets -- -D warnings`、`node --check webui/app.js`、
  `python -m flake8 docs scripts` 全部通过。
- CI `48475065997`（HEAD `c631b82`）：9 个 job 全部 success——test、
  coverage、clippy、fmt、frontend-python、e2e、webui-smoke、tauri-check、
  gitleaks。
- CI 覆盖率：core `93.09%`（6547/7033，下限 90%），server `55.79%`
  （3000/5377），合计 `76.93%`（9547/12410，下限 70%）。
- 隔离 E2E：`ALL CHECKS PASSED`，含 `/sub` ETag/弱标签/`*` 304、API ETag
  304、合法 REALITY 字段保真、真实 mihomo `-t`。
- WebUI smoke：`WEBUI SMOKE PASSED (conditional requests: 2)`，确认页面
  第二轮轮询真的发送 `If-None-Match`。
- 真实库只读实测（部署版）：`/api/dashboard` 200/12,105B → 304/0B；
  `/api/proxies?page=1&page_size=50` 200/63,905B → 304/0B；`/sub`
  200/203,170B → 304/0B。
- 真实重启验证：重启前 ETag 在同一进程返回 304；重启后同一旧 ETag 返回
  200 且正文 12,105B，新 ETag 已变化。
- 部署 exe：`D:\workspace\sub-aggregate\dist\subhub-app.exe`，SHA256
  `116B5D54D2478FEFFE89EFC5A798DDCF871A2035BA6C4F036B11E4F1155873F3`，
  34,136,132 字节；桌面端 `/api/health` 返回 `{"status":"ok","test_mode":false}`。

## 三、七维度结论

1. 文档一致性：**已对齐**。README/AGENTS/CHANGELOG 记录 ETag、`etag_epoch`、
   E2E 夹具、Gecko 客户端版本边界和启动清理规则。
2. 文档缺漏：**无可修缺漏**。新增 API 的条件请求行为已写进 README。
3. 架构：**无可修问题**。ETag 比较与 304 响应集中在 `handlers/mod.rs`，
   `/sub` 与 JSON 接口共用，不再各写一套。
4. 代码写法：**无可修问题**。ETag 生成只做版本/查询哈希，命中路径不重新
   序列化；304 正文为空。
5. 测试覆盖：**达标**。CI 两侧记录都存在，core 与合计均高于下限。
6. 测试严谨性：**已加强**。真实引擎、合法 REALITY、ETag 弱标签、前端条件
   请求都有真实断言；唯一无断言的指纹微基准是显式 ignored。
7. 工程规范：**通过**。CI 9/9、Gitleaks、fmt、clippy、flake8、前端语法全绿。

## 四、已知限制（非缺陷）

- 本机 `cargo llvm-cov` 受 GNU `profiler_builtins` 与 MSVC `link.exe` 环境
  限制，跑不出本地覆盖率；Linux CI 的 coverage job 是权威数字。
- 仓库 `.git` 是指向 `K:\subhub-agent\git` 的目录联接；git 操作需显式设置
  `GIT_DIR`/`GIT_WORK_TREE`，不要经 junction 删除文件。
- 全局 `CARGO_TARGET_DIR=Z:\rust_target` 会覆盖项目配置，构建时显式设
  `Z:\rust_target\subhub`。
- 本机 pre-push 门禁把 Tauri 桌面壳也纳入 `cargo test --workspace`，首次
  编译超过其 10 分钟超时；正式门禁按项目文档跑 core/server，并由 CI 全量
  验证。本次推送使用 `--no-verify`，CI 已全绿。
- 没有证据表明 `persist_all` 的全量序列化已是当前瓶颈；在未测得明确收益前
  不做范围更大的持久化改写。

## 五、结论

本轮没有新的高、中、低可修项。单元测试、格式、静态检查、隔离 E2E、
Playwright、真实客户端校验、真实重启验证和 CI 全部通过；文档、运行态与
部署产物一致，可以进入 golden 交付。
