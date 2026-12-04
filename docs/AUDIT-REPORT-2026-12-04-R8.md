# SubHub 全面审计报告（2026-12-04 · R8）

审计对象：`D:\workspace\sub-aggregate`，`master` 分支，基线提交
`de86d69`（R7 修复后）。审计方式：只读复核 + 运行现有门禁。

## 一、R7 问题闭环

- **A1 已关闭**：`README.md` 的 P13 与 P15 之间已补 P14「单节点 YAML
  复制（跨客户端 1:1 比对调试）」，`rg -n "P14" README.md` 可见，
  markdownlint 通过。
- **A2 已关闭**：`core/src/export.rs::insert_transport_opts` 不再使用
  `p.host.clone().unwrap()` / `p.service_name.clone().unwrap()`；WebSocket、
  HTTP/2、gRPC 三个分支都改为 `as_deref().filter(...)` 一次性取值。
- **A3 已关闭**：`hysteria2_gecko_packet_sizes_are_ignored_for_salamander_and_invalid_pairs`
  已补 sing-box 的 `min_packet_size` / `max_packet_size` 不存在断言。
- **A4 仍为 pending**：本机 `cargo llvm-cov` 仍因 GNU 工具链
  `profiler_builtins` 缺失无法产出数字；CI 尚未加覆盖率任务。该缺口不冒充
  已解决，交付说明继续写“行覆盖率未量化”。

## 二、复核结果

- `cargo test --workspace --locked`：179 个 core + 64 个 server 用例通过，
  1 个需要真实引擎的用例 ignored。
- `cargo fmt --all -- --check`：通过。
- `cargo clippy --locked --all-targets --workspace -- -D warnings`：0 警告。
- 隔离 E2E `docs/test_subhub.py`：全部通过，包含 Gecko 包大小、Surge
  边界、导入导出保真和 CSRF 门禁。
- `node --check webui/app.js` 与 `uv run --with flake8 flake8 docs`：通过。
- 发行版 `subhub-app.exe` 已从 `target\release` 重启，
  `/api/health` 返回 `{"status":"ok","test_mode":false}`。

## 三、七个维度结论

1. **文档一致性**：R7 的 P14 断档已消除；README、CHANGELOG、AGENTS、
   protocol-reference-index 对 P31 的字段、默认值、上限和测试索引一致；
   本维度无新问题。
2. **文档缺漏**：P31 的 URI / Clash / sing-box / Surge 边界与已知限制均有
   记录；本维度无新问题。
3. **架构优化点**：R7 的改动只在导出函数的局部取值方式，没有改变模块边界
   或依赖方向；本维度无新问题。
4. **代码写法**：`insert_transport_opts` 的三处隐式 unwrap 已消除；全仓库
   仍无 `TODO/FIXME/HACK`、无 `unsafe`；本维度无新问题。
5. **测试覆盖率**：A3 的 sing-box 分支断言已补齐；243 个用例 + E2E 覆盖
   P31 的主要分支；行覆盖率数字仍受 A4 限制，不能量化。
6. **测试严谨性**：新增断言检查具体字段不存在，不是只断言不 panic；现有
   用例继续检查具体字段值；本维度无新问题。
7. **工程规范**：工作区干净；fmt、clippy、测试、E2E、flake8、前端语法和
   markdownlint 均通过；CI 门禁未削弱；本维度无新问题。

## 四、审计结论

R7 的三项可修问题已全部关闭，复核没有发现新的代码、测试或文档问题。
唯一未闭环的是 A4 的“行覆盖率数字”验证口径：当前环境无法产出可信百分比，
已在交付说明中如实标记 pending，不宣称覆盖率已达到某个数字。
