# SubHub 审计报告 R13（真实 sing-box 校验补充）

日期：2026-12-10
范围：R12 之后的 sing-box 兼容性补充验证。
结论：**发现并修复 1 个真实协议兼容缺陷**；修复后单元测试、隔离 E2E 和
真实 933 节点导出均通过。

## 一、发现的问题

本机 V2RayN 自带 sing-box `1.14.3`。把真实库 `/api/export` 的 sing-box
输出交给 `sing-box check` 时，第一版直接失败：

```text
FATAL[0000] initialize outbound[0]: unknown uTLS fingerprint: unsafe
```

原因不是字段丢失，而是 mihomo 的 `fingerprint: unsafe` 表示“关闭 uTLS”，
sing-box 的 uTLS 只接受固定名单（chrome / firefox / edge / safari / 360 /
qq / ios / android / random / randomized），没有 `unsafe`。真实库 933 个
节点里有 6 个这种节点，只要有一个就会让整份配置被拒载。R12 只用 mihomo
`-t` 和字符串断言，没覆盖到这个客户端差异。

## 二、修复

- 新增 sing-box 指纹白名单，合法值统一转小写；旧 chrome 指纹收口到
  `chrome`。
- 非 REALITY 节点遇到 `unsafe` 或未知指纹时省略 `tls.utls`，按 mihomo
  的“关闭 uTLS”语义处理。
- REALITY 节点必须带 uTLS，`unsafe` / 未知值回退 `chrome`，避免
  `uTLS is required by reality client`。
- 新增单测覆盖：非 REALITY 的 `unsafe` 不写 uTLS、REALITY 的 `unsafe`
  回退 chrome、合法 `FireFox` 归一为 `firefox`。
- E2E 新增可选 `SUBHUB_TEST_SINGBOX_BIN`，把 `/sub?format=sing-box` 写盘后
  交给真实 `sing-box check`；同时保留真实 mihomo `-t`。

## 三、验证

- 真实 sing-box 取消测试：`1 passed; 0 failed`，1.26 秒内完成；测试后没有
  新增 sing-box 进程（机器上原有的 V2RayN 常驻进程未动）。
- 真实库 933 节点导出：`sing-box check` 退出码 0，`unsafe` 指纹 0 个，
  uTLS 块 138 个。
- 隔离 E2E：`ALL CHECKS PASSED`，同时输出
  `✅ real mihomo -t accepts the /sub config` 和
  `✅ real sing-box check accepts the /sub config`。
- 单元测试：core `182 passed / 1 ignored`，server `81 passed / 1 ignored`，
  0 失败；fmt、clippy、flake8 通过。
- CI `48484143233`：9 个 job 全部 success；覆盖率 core `93.04%`
  （6588/7081），server `55.79%`（3000/5377），合计 `76.96%`
  （9588/12458），高于 90% / 70% 下限。
- 修复版部署：`dist\subhub-app.exe`，34,137,239 字节，SHA256
  `C779439654482396044BA810F1885FB4A10DCBB5DC0217950A2D214A82BB731D`；
  桌面端 3005 健康检查 `{"status":"ok","test_mode":false}`。

## 四、结论

R12 的“没有可修项”结论只覆盖了当时实际跑过的 mihomo 矩阵。补上真实
sing-box 后，发现并修掉了一个会让整份订阅不可用的客户端兼容缺陷。现在
两个真实客户端都能吞下导出配置；后续导出改动必须同时跑这两条真实客户端
校验，不能只靠字符串断言。
