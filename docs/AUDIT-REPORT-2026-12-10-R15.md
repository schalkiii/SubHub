# SubHub 当前可用节点复核（R15，2026-12-10）

## 结论

R14 之后真实库剩 40 个“可用”节点。本轮不是再全库扫，而是把这 40 个逐个
用两套独立客户端复核，确认它们是不是真的能过 HTTPS：

- **40 个节点全部至少有一套独立客户端返回 204**，当前“可用”集合没有发现
  假阳性。
- 40 个里 39 个在 mihomo 单节点下返回 204，1 个 HTTP 节点只在 sing-box
  下返回 204；该节点用 curl 走 mihomo 时是 Windows Schannel 握手失败，
  属于客户端 TLS 差异，不是节点完全不可用。
- 应用自身第一轮把 2 个 AnyTLS 标成不可用，独立 mihomo 和 sing-box
  都返回 204；随后单独复测 3 次全部通过，真实库已回到 40 个可用。
  这是一次**瞬时假阴性**，不是节点真的坏了。

## 复核对象

真实库 `/api/proxies` 当前 40 个唯一 `available=true` 节点，按协议：

| 协议 | 数量 | mihomo 单节点 204 | sing-box 单节点 204 |
| --- | ---: | ---: | ---: |
| anytls | 12 | 12 | 12 |
| ss | 11 | 11 | 11 |
| http | 11 | 10 | 11 |
| vless | 4 | 4 | 4 |
| vmess | 1 | 1 | 1 |
| socks5 | 1 | 1 | 1 |
| **合计** | **40** | **39** | **40** |

唯一 mihomo 失败的是一个 HTTP 节点：mihomo 的 mixed 入站能建立连接，但
curl 使用 Windows Schannel 做目标 TLS 时握手失败，返回 `000`；同一节点
在 sing-box 下正常返回 204。这个差异与 R14 记录的 AnyTLS 客户端差异同类，
不能直接判死。

## 双引擎复核方法

1. 从真实库按指纹去重取 40 个可用节点，保留完整字段到本地审计 JSON。
2. 导出当前 Clash 和 sing-box 配置，确认 40 个节点在两种导出里都按名称唯一匹配。
3. 每个节点分别启动一次 mihomo 单节点配置和一次 sing-box 单节点配置，
   都从 mixed 入站发真实 `https://www.gstatic.com/generate_204` 请求，
   只接受 `204`。
4. 每个测试使用动态空闲端口；不要用固定 `29700+worker`，否则会撞上
   本机其他进程或上一轮残留，出现“bind: Only one usage of each socket address”
   的假失败。
5. 应用自身结果只作为第三份参考；如果应用和独立结果不一致，单独复测，
   不直接用应用单次结果改数据库。

## 应用侧瞬时假阴性

第一轮用应用自身对 40 个节点重测，SSE 最终是：

```text
tested=40, reachable=38, with_http=38, removed=0
```

两个失败的节点都是 AnyTLS。随后：

- 独立 mihomo 单节点：两个都返回 204；
- 独立 sing-box 单节点：两个都返回 204；
- 应用单独复测：其中一个第一次仍 false，随后连续 3 次都返回 204；
- 真实库最终恢复 `available=40`。

为避免把这种瞬时结果当成节点死亡，审计时至少要遵守：

- 应用共享 `delay` 的单次 false 不能直接当最终结论；
- 对“原本可用、这轮突然 false”的节点，必须用单节点独立客户端再测一次；
- 共享批次刚启动时并发 40/64 个 `/delay`，mihomo 可能返回 503/504；
  这是引擎冷启动/排队，不是节点失败。

## 共享引擎的剩余风险和代码改动

本轮没有在 40 个节点里抓到“共享 delay 说可用、独立客户端打不开”的样本，
但代码审计仍有两个需要后续处理的问题：

1. 应用的 HTTP-only 测速走 `probe_all_shared` → `delay_via_api`。
   该函数只判断 mihomo 返回的 `delay` 是否大于 0，不读取目标 HTTP 状态码。
   如果某个节点让目标返回 400/403，mihomo 仍可能给出正延迟，面板就会
   把“能连但上不了网”的节点标绿。严格 204 目前只在单节点
   `latency_via` 和 UDP-only 的 `probe_udp_only_http` 路径里执行。
2. `delay_via_api` 把 `delay == 0` 直接当成“节点确凿不通”，不重试；
   503/504 原来是 3 次重试。冷启动或高并发时，前者可能把瞬时失败钉死，
   后者可能重试不够。应用第一轮的 2 个 AnyTLS false 就是这类现象，
   目前通过人工复测恢复，不是代码自动恢复。

已做的最小代码改动：`server/src/engine.rs` 把 503/504（响应里没有
`delay` 字段）的重试从 3 次提高到 5 次，成功路径和 `delay == 0` 的
快速失败语义不变。`cargo test -p subhub-server --lib` 结果为
83 passed、0 failed、1 ignored。新发布版已构建并替换桌面端 exe，
重启后 3005 健康检查为 `test_mode=false`，当前 40 个可用节点保持不变。

## 当前状态

- 真实库：`total=5921`、`available=40`、`unavailable=3938`、`untested=1943`。
- 40 个可用节点在真实库全部为 `available=true`。
- 新发布版 `D:\workspace\sub-aggregate\dist\subhub-app.exe` 已替换为
  34,218,932 字节、2026-12-10 23:11:23 构建的版本；新进程 PID 68432，
  工作目录 `D:\workspace\sub-aggregate\dist`，3005 健康检查
  `status=ok, test_mode=false`。
- 本轮改了共享 `delay` 的 503/504 重试次数，并记录独立复核方法；
  桌面端已重启，新代码已生效。
- 提交 `bb7e2ff` 已推送 `master`；CI 运行
  `https://github.com/schalkiii/SubHub/actions/runs/48578109985`，
  9 个 job 全部成功。

## 遗留

- 全库 1943 个 `untested` 仍未逐条复核；本轮只覆盖当前 40 个可用节点。
- 共享 `delay` 的非 204 假阳性和 `delay==0` 不重试，尚未代码修复。
- 应用自身测速的瞬时 false 仍可能出现；复核时必须独立复测，不能只看一次 SSE。
