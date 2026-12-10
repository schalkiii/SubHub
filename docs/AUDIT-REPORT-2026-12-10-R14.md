# SubHub 节点可用性复核（R14，2026-12-10）

## 结论

上一轮把「Hysteria2 全是假阴性」写进结论是错的。真正的问题方向相反：**面板大量「可用」是假阳性**。
根因不是 TCP 兜底，而是可用性探测本身：

1. 探测目标用的是 `http://www.gstatic.com/generate_204`，不是 HTTPS。
2. mihomo 的 `/proxies/{name}/delay` 只要拿到 HTTP 响应就返回 `delay`，
   即使节点出口返回的是 **400**；旧代码直接把这个 `delay` 当成可用。
3. 单节点 `latency_via` 又把 **2xx/3xx** 都算通过，进一步放大了假阳性。

实测样本：`台湾_38` 在面板显示可用、HTTP 延迟 545ms；同一节点用 mihomo
单节点 + HTTPS 真实请求返回 503/000，curl 连 TLS 都握不上。只改
`ALIVE_TARGET` 为 HTTPS 并严格只认 204 后，该节点立即变红。

## 数据

- 调试库复测前 74 个「可用」节点，严格 HTTPS 204 后只剩 **27** 个；
  47 个降为不可用。
- 真实库复测前 58 个「可用」节点，严格后只剩 **22** 个；36 个降为不可用。
- 174 个 Hysteria2 全部用真实 sing-box 单节点 + 正确 `curl --noproxy ''`
  复测：**0 个 204**。之前「100 个 Hysteria2 全是假阴性」的结论作废。
- 200 个 `available=false` 的 TCP 节点抽样复测：**2 个翻为可用，197 个仍不可用**
  （另 1 个未测）。
- 之后扩大到**全部 3842 个去重后的不可用 TCP 节点**：
  - 首轮共享引擎筛出 **21 个翻为可用**；
  - 21 个逐个用 mihomo 单节点复核：**18 个 204，3 个失败**；
  - 真实库再对 21 个复测：**18 个最终可用**，3 个失败；
  - 18 个与 mihomo 单节点结果完全一致；sing-box 对其中 16 个通过，
    `>🇭🇰HK|Ms...`、`香港_1` 两个 anytls 节点是客户端差异。
- 全部 114 个不可用 UDP-only 节点：113 个已在 174 个 Hysteria2 全量中
  返回 0 个 204；`hk01.kfc-520.com` 单测 HTTP 阶段 false。合计 **0 个可用**。
- 真实库最终：`total=5921`、`available=40`、`unavailable=3938`、
  `untested=1943`；`remove_after_fails=8`，桌面端 3005 健康。
- 27 个严格后仍可用的节点，用 mihomo 单节点独立复测 24/27 通过；
  `台湾_3`、`台湾_6` 在 sing-box 下通过，属于客户端差异；
  `德国_159` 复测时 HTTP 阶段变红，是节点本身抖动，不是稳定可用。

## 代码改动

- `core/src/resources.rs`：`ALIVE_TARGET` 改为 HTTPS；新增 HTTPS/204 断言。
- `server/src/engine.rs`：
  - `latency_via` 只认 `ALIVE_EXPECT_CODE`（204）。
  - `probe_all_shared` 共享批次启动失败时对半拆分，避免一个坏节点毒死整批。
  - UDP-only 节点从共享 `delay` 批次移出，改单引擎 + mixed 入站真实 HTTP 探测。
  - UDP-only 引擎增加 1.5s 暖机。
- `server/src/lib.rs`：TCP-only 健康检查跳过 Hysteria2/TUIC/WireGuard；
  TCP 失败时清掉残留 `http_latency_ms`。
- `server/src/handlers/speedtest.rs`：`/api/proxy-test` 的 `ok` 只认 2xx。
- `core/src/export.rs`：Clash YAML 保留起始字符、冒号空格、井号空格的 scalar 加引号。
- 新增测试：UDP-only 过滤与持久化、YAML `@` 引号、HTTPS/204 常量。

## 验证

- core 184 passed / 1 ignored；server 83 passed / 1 ignored。
- `cargo clippy -p subhub-core -p subhub-server --all-targets -- -D warnings`：0。
- 隔离 E2E：`ALL CHECKS PASSED`，同时通过真实 `mihomo -t` 与
  `sing-box check`。
- 发布 exe：`dist\subhub-app.exe`，34,199,129 字节，SHA256
  `EA1220DFC6A3966E7E308EE533D0C09D86C5505770B3B666CACFE01BACE981E6`。
- 真实库 `remove_after_fails` 已恢复为 8；桌面端 3005 健康。
- CI run `48507884941`：9/9 job success；覆盖率 core 93.02%、server 54.78%、
  合计 76.38%，门禁通过。

## 方法学

完整复核步骤、命令行要点和已踩坑见 `docs/AUDIT-METHOD-2026-12-10.md`。
关键三条：

- 只认 HTTPS 目标真实返回 204；TCP 能连、HTTP 400、3xx、mihomo delay>0 都不算。
- 共享引擎的 delay 只做初筛；翻转节点必须用 mihomo/sing-box 单节点复核。
- 测试事件里 TCP 阶段也可能带 `available=true`，审计脚本只能统计 HTTP 阶段最终结果。

## 遗留

- `available=null` 的 1943 个节点本来就没有结论，未纳入真假判定。
- AnyTLS 的 `>🇭🇰HK|Ms...`、`香港_1` 在 sing-box 下失败、mihomo 下通过；
  当前按客户端差异记录，不当作稳定全客户端可用。
- 共享 `delay` 仍是 TCP 节点的快速预筛；18 个翻转节点已用 mihomo 单节点确认，
  但全库其余可用节点尚未全部逐条做单节点复核。
