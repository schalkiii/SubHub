# 协议字段参考索引

> 目的：SubHub 的解析 / 导出字段不是凭印象命名，而是对照 mihomo（Clash.Meta）、sing-box 与 Xray
> 的公开文档/实现逐项映射。本文是“模型字段 ↔ 各客户端字段”的单一索引，新增协议字段时先在这里登记，再改代码与测试。
>
> 参考时间：2026-12-04。客户端版本字段可能继续演进；以对应文档当前版本为准。

## 1. 参考来源

- **mihomo TUIC**；用途：`congestion-controller` / `udp-relay-mode` /
  `reduce-rtt` / `udp-over-stream` / `heartbeat-interval` /
  `max-udp-relay-packet-size` / `max-open-streams` / `disable-sni` /
  `fast-open` 命名；链接：
  <https://wiki.metacubex.one/en/config/proxies/tuic/>
- **sing-box TUIC**；用途：`congestion_control` / `udp_relay_mode` /
  `udp_over_stream` / `zero_rtt_handshake` / `heartbeat` /
  `max_concurrent_streams` / `tls.alpn`；链接：<https://sing-box.sagernet.org/configuration/outbound/tuic/>
  与 <https://sing-box.sagernet.org/configuration/shared/quic/>
- **mihomo Hysteria2**；用途：`up` / `down` 字符串、`obfs` /
  `obfs-password`、`obfs-min-packet-size` / `obfs-max-packet-size`（Gecko）、
  `ports` / `hop-interval`、`alpn`；链接：<https://wiki.metacubex.one/en/config/proxies/hysteria2/>
- **sing-box Hysteria2**；用途：`up_mbps` / `down_mbps` 数字、`obfs.type` /
  `obfs.password`、`obfs.min_packet_size` / `max_packet_size`（1.14+，Gecko）、
  `tls.alpn`；链接：<https://sing-box.sagernet.org/configuration/outbound/hysteria2/>
- **sing-box Shadowsocks**；用途：`plugin`: `obfs-local` /
  `v2ray-plugin`；`plugin_opts`
  为分号分隔字符串；链接：<https://sing-box.sagernet.org/configuration/outbound/shadowsocks/>
- **Shadowsocks SIP002**；用途：`plugin=name;opts`
  的 URI 形态；链接：<https://shadowsocks.org/doc/sip002.html>
- **Xray VLESS / REALITY**；用途：VLESS 出站与 REALITY 字段（`publicKey` /
  `shortId` / `serverName` /
  `fingerprint`）；链接：<https://xtls.github.io/config/outbounds/vless.html>
- **Surge 策略类型表**；用途：`[Proxy]`
  关键字是**封闭集合**，决定 Surge
  导出支持/跳过哪些协议；链接：<https://manual.nssurge.com/policies/overview.html>
- **Surge Mac / iOS Release
  Notes**；用途：各协议最低版本与新键名（`salamander-password` /
  `gecko-password` / `port-hopping` / AnyTLS /
  `alpn`）；链接：<https://kb.nssurge.com/surge-knowledge-base/release-notes/surge-mac-legacy>
- **NodeDeck `protocol-mapping.md`**；用途：第三方项目维护的 mihomo ↔
  Surge 逐项对照，含 [CS]/[C]/[S]
  标注，用于交叉验证键名；链接：<https://github.com/MingSpace/NodeDeck/blob/main/docs/protocol-mapping.md>

辅助速查（含源码行号锚点，便于进一步核对）：

- TUIC / Hysteria2 /
  Shadowsocks 字段对照：<https://core-tutorial.argsment.com/zh/singbox/shadowsocks>
- mihomo
  Hysteria2 字段表：<https://core-tutorial.argsment.com/zh/mihomo/hysteria2>

## 2. 字段映射

### 2.1 通用 TLS / ALPN

- **`alpn: Option<Vec<String>>`**；mihomo
  (clash-meta)：`alpn: [h2, http/1.1]`；sing-box：`tls.alpn:
[...]`；v2ray/xray：`tlsSettings.alpn: [...]`；备注：vmess
  / vless / trojan / hysteria2 / tuic 共用；REALITY 导出不写 ALPN（xray
  REALITY 不使用该字段）

### 2.2 Shadowsocks 插件（SIP003）

- **`plugin`**；SIP002 URI：`plugin=obfs-local;...`；mihomo：`plugin: obfs` 或
  `v2ray-plugin`；sing-box：`plugin: obfs-local` 或
  `v2ray-plugin`；Surge：仅 obfs（`obfs=`）；v2ray：不支持，导出时跳过
- **`plugin_opts`**；SIP002 URI：分号分隔 `k=v`；mihomo：`plugin-opts`
  映射：`obfs`→`mode`、`obfs-host`→`host`；v2ray-plugin 保留
  `mode/host/path/tls/mux`；sing-box：原样 `plugin_opts`（obfs 用 `obfs=` /
  `obfs-host=`）；Surge：`obfs-host`；v2ray：—

### 2.3 TUIC

- **`congestion_control`**；mihomo：`congestion-controller`；sing-box：`congestion_control`；备注：`cubic`
  / `new_reno` / `bbr`
- **`udp_relay_mode`**；mihomo：`udp-relay-mode`；sing-box：`udp_relay_mode`；备注：`native`
  / `quic`
- **`udp_over_stream`**；mihomo：`udp-over-stream`；sing-box：`udp_over_stream`；备注：与
  `udp_relay_mode=quic` 冲突，由服务端决定取舍
- **`zero_rtt_handshake`**；mihomo：`reduce-rtt`；sing-box：`zero_rtt_handshake`；备注：0-RTT；mihomo
  用 reduce-rtt 表达
- **`heartbeat_interval_ms`**；mihomo：`heartbeat-interval`（毫秒整数）；sing-box：`heartbeat`
  （带单位时长，如 `"10s"`）；备注：模型统一存毫秒，sing-box 非整秒写 `"1500ms"`
- **`max_udp_relay_packet_size`**；mihomo：`max-udp-relay-packet-size`（字节）；sing-box：—
  （没有对应出站字段，跳过该参数不丢节点）；Surge：—
- **`max_open_streams`**；mihomo：`max-open-streams`；sing-box：
  `max_concurrent_streams`（QUIC 共享字段）；备注：sing-box 没有 TUIC 专属键名
- **`disable_sni`**；mihomo：`disable-sni`；sing-box：—；备注：mihomo 会连带跳过证书校验，
  只按上游原样保留，不主动开启
- **`fast_open`**；mihomo：`fast-open`；sing-box：—；备注：mihomo 文档标注只在 TUIC v4 分支生效
- **`alpn`**；mihomo：`alpn`；sing-box：`tls.alpn`；备注：通常 `h3`

### 2.4 Hysteria2

- **`obfs`**；mihomo：`obfs`（`salamander` /
  `gecko`）；sing-box：`obfs.type`；备注：空 = 关闭
- **`obfs_password`**；mihomo：`obfs-password`；sing-box：`obfs.password`；备注：—
- **`obfs_min_packet_size` / `obfs_max_packet_size`（Gecko）**；mihomo：
  `obfs-min-packet-size` / `obfs-max-packet-size` 整数；sing-box 1.14+：
  `obfs.min_packet_size` / `obfs.max_packet_size` 整数；Surge：—（无对应键）；
  备注：只对 `obfs=gecko` 生效，默认 512 / 1200，最大值上限 2048；
  `max < min` 的整对丢弃，非法单值只丢该字段，不丢节点；URI query 用
  `obfs-min-packet-size` / `obfs-max-packet-size`，兼容下划线与
  `min_packet_size` / `max_packet_size` 写法；键名按 mihomo v1.19.29
  源码 `adapter/outbound/hysteria2.go` 核对
- **`up_mbps`**；mihomo：`up: "100 Mbps"`；sing-box：`up_mbps: 100`；备注：mihomo
  是带单位字符串，sing-box 是数字 Mbps
- **`down_mbps`**；mihomo：`down: "200 Mbps"`；sing-box：`down_mbps: 200`；备注：同上
- **`ports`（端口跳跃）**；mihomo：`ports` 字符串（`"443,8443"` /
  `"20000-50000"`）；sing-box：`server_ports` 数组；Surge：`port-hopping="443;8443-8500"`
  带分号并加引号；备注：mihomo/sing-box 设了 `ports` 后必须省略单端口
  `port` / `server_port`
- **`hop_interval`（跳跃间隔，秒）**；mihomo：`hop-interval` 字符串；sing-box：
  `hop_interval: "30s"`；Surge：`port-hopping-interval=30`；备注：最小 5 秒，
  上游更小的值按 5 秒钳制
- **`alpn`**；mihomo：`alpn`；sing-box：`tls.alpn`；备注：通常 `h3`

### 2.5 VLESS REALITY

- **`reality`**；mihomo：`reality-opts`
  是否存在；sing-box：`tls.reality.enabled`；v2ray/xray：`streamSettings.security =
"reality"`
- **`reality_public_key`**；mihomo：`reality-opts.public-key`；sing-box：`tls.reality.public_key`；v2ray/xray：`realitySettings.publicKey`
- **`reality_short_id`**；mihomo：`reality-opts.short-id`；sing-box：`tls.reality.short_id`；v2ray/xray：`realitySettings.shortId`
- **`fingerprint`**；mihomo：`client-fingerprint`；sing-box：`tls.utls.fingerprint`；v2ray/xray：`realitySettings.fingerprint`
- **`sni`（REALITY 握手域名）**；mihomo：`servername`（不能用 `sni`）；
  sing-box：`tls.server_name`；v2ray/xray：`realitySettings.serverName`

### 2.6 Surge `[Proxy]` 行

Surge 的类型关键字是**封闭集合**：`ss` / `snell` / `vmess` / `trojan` /
`tuic`（= `tuic-v5`）/ `hysteria2` / `anytls` / `socks5`(`socks5-tls`) /
`http`(`https`) / `wireguard` / `h2-connect` / `masque` / `trust-tunnel` / `ssh`
/ `external` 等，**没有 `vless`**，也没有 `flow=` / REALITY 参数页。

- **`sni`**；mihomo：`sni:` /
  `servername:`；Surge：`sni=`；备注：vmess/vless 在 mihomo 侧是
  `servername`，Surge 统一 `sni=`
- **`skip_cert_verify`**；mihomo：`skip-cert-verify:`；Surge：`skip-cert-verify=`；备注：同名
- **`fingerprint`（uTLS
  客户端指纹）**；mihomo：`client-fingerprint:`；Surge：`tls-fingerprint=`；备注：**键名不同**；`server-cert-fingerprint-sha256=`
  是服务器证书锁定，不是同一个东西
- **`alpn`**；mihomo：`alpn: [..]`；Surge：`alpn=`；备注：多值需逗号 + 引号且要求 iOS
  5.20+/Mac 6.7+，当前只输出单值
- **`tls`**；mihomo：`tls: true`；Surge：`tls=true`；备注：**只有 vmess 需要显式输出**（vmess
  默认明文）；trojan/anytls/hysteria2/tuic 由协议隐含，不输出该键
- **`network=ws` + `path` + `host`**；mihomo：`network: ws` +
  `ws-opts`；Surge：`ws=true, ws-path=, ws-headers=Host:x`；备注：Surge 拍平、无
  `network=` 键；grpc / h2 / httpupgrade 无对应 → 整节点跳过
- **SS `plugin_opts`**；mihomo：`plugin: obfs` + `plugin-opts`；Surge：`obfs=` /
  `obfs-host=` / `obfs-uri=`；备注：v2ray-plugin 不支持 → 跳过
- **`obfs` + `obfs_password`（HY2）**；mihomo：`obfs:` +
  `obfs-password:`；Surge：`salamander-password=` /
  `gecko-password=`；备注：**无 `obfs=`
  键**，混淆类型由密码键名隐含；其它类型跳过
- **`down_mbps` / `up_mbps`**；mihomo：`down:` / `up:`（带
  `Mbps`）；Surge：`download-bandwidth=`（纯数字）；备注：Surge 没有上行带宽键 → 丢字段
- **`congestion_control` / `udp_relay_mode`**；mihomo：`congestion-controller` /
  `udp-relay-mode`；Surge：—（无对应键）；备注：TUIC 导出只保留 `uuid` /
  `password` / `version=5`
- **`extra.user` + `password`（SOCKS/HTTP）**；mihomo：`username:` /
  `password:`；Surge：位置参数
  `socks5, host, port, user, pass`；备注：只有密码没有用户名时无法定位 → 丢凭据并打日志

## 3. 解析/导出的特殊约定

- **SS 加密方法归一**：URI 存 `method`，clash YAML 存
  `cipher`；所有导出器与**节点指纹**统一走 `Proxy::ss_method_value()`（`method`
  → `cipher`）。若只有导出器归一、指纹仍读
  `method`，同一节点的 YAML 形态与 base64 形态会得到两个指纹：`merge`
  不去重（导出里出现 `A` /
  `A #2`），订阅换形态时增量刷新把全部 SS 节点判为新节点、丢掉已测延迟。
- **指纹的字段边界**：`type|server|port|name|cred`，其中 `name` / `server`
  与凭据字段一样把 `|` 转义成 `#`。真实节点名常含
  `|`（「🇺🇸美国-电信|5倍」），不转义就能让两个不同节点拼出同一串指纹而被静默去重。
- **SS 插件名归一**：clash 侧统一写 `obfs` / `v2ray-plugin`；sing-box 侧统一写
  `obfs-local` / `v2ray-plugin`。未知插件名原样透传，选项按 `k=v` 保留。
- **Hysteria2 / TUIC**：模型统一 `up_mbps/down_mbps`
  数字；导入 mihomo 的带单位字符串时按单位换算（见下条），导出 mihomo 时补
  `Mbps` 单位。
- **ALPN**：URI `alpn=h2,http/1.1`
  按逗号拆分；clash 既接受序列也接受逗号字符串；sing-box/xray 均为数组。
- **REALITY 缺公钥**：`is_exportable() == false`，引擎与导出都会跳过，避免生成必然握手失败的普通 TLS 节点。
- **带宽单位换算**：mihomo 的 `up` / `down` 允许 `Gbps` / `Mbps` / `kbps` /
  `bps`，`parse_mbps()` 按单位换算成 Mbps 数字（`1 Gbps` → `1000`，`500 kbps` →
  `1`），不再只取数字前缀。
- **Surge 名称**：导出前 `surge_safe()` 清洗换行 / 逗号 /
  `=`，防止配置行注入；清洗后仍撞名的追加 `#2` /
  `#3`。去重发生在**行构造之后**，被跳过的节点不会占掉后缀序号。
- **Surge 不支持的协议 / 传输**：`vless`（Surge 无此协议）、`wireguard`（需独立
  `[WireGuard]` 段）、vmess/trojan 的 `grpc` / `h2` /
  `httpupgrade`、SS 的 v2ray-plugin、Hysteria2 的非 salamander/gecko
  混淆一律整节点跳过并打日志，而不是写出一行 Surge 解析不了或必然握手失败的配置。
- **TUIC UDP 承载互斥**：`udp-over-stream` 开启时不再输出
  `udp-relay-mode`（clash）/
  `udp_relay_mode`（sing-box）—— 两者是同一件事的两种实现，同时给出时内核只会认其中一个。
- **TUIC 身份**：密码与 UUID 都是连接凭据，均必须进入指纹；只靠 UUID 会把
  同地址、不同密码的节点合并并串用测速结果。
- **Xray 多目标展开**：`settings.vnext[]` / `settings.servers[]` 的每个目标都要
  与 `users[]` 的每个用户组合；单个 outbound 可以导出多个节点，多项时名称前置
  一个空格并追加 `#N` 区分。
- **Surge 凭据**：含逗号、等号、引号或空格的值加双引号并转义反斜杠/引号；
  含控制字符的凭据跳过整节点，避免换行注入额外代理行。

## 4. 已知未覆盖字段（明确记录，避免误以为“已支持全部”）

- **SS**；未覆盖字段：外部插件（`shadow-tls` /
  `kcptun`）；原因 / 后续：sing-box 需要外部二进制，SubHub 不负责安装；当前仅内置 obfs-local
  / v2ray-plugin
- **VLESS**；未覆盖字段：`packet-encoding` / `encryption` /
  ECH；原因 / 后续：现有导出使用 xray 默认值；待有明确需求再补
- **VLESS（Surge）**；未覆盖字段：整协议；原因 / 后续：Surge 类型表里没有
  `vless`，也没有 `flow=` / REALITY 参数；导出整节点跳过并提示改用 clash-meta /
  sing-box
- **Hysteria2（Surge）**；未覆盖字段：`up`（上行带宽）；原因 / 后续：Surge 只有
  `download-bandwidth=`，端口跳跃 `port-hopping=` / `port-hopping-interval=`
  已覆盖；Gecko 包大小没有对应键，只丢参数不丢节点
- **TUIC（Surge）**；未覆盖字段：`congestion-controller`、`udp-relay-mode`、`udp-over-stream`、`reduce-rtt`、心跳间隔、最大并发流；原因
  / 后续：Surge 的 TUIC 行只暴露
  `uuid` / `password` / `version`，其余 QUIC 调参无对应键
- **通用（Surge）**；未覆盖字段：`alpn` 多值；原因 / 后续：Surge 的 `alpn=`
  多值要加引号且要求 iOS 5.20+/Mac 6.7+，当前只在单值时输出
- **WireGuard（Surge）**；未覆盖字段：整协议；原因 / 后续：需要独立
  `[WireGuard]` 段（`private-key` / `peer = (...)`），与 `[Proxy]`
  单行模型不同，暂未实现

## 5. 对应测试

- **SS 插件解析**；测试：`parse::tests::ss_plugin_parsed_from_uri_clash_and_singbox`
- **SS
  插件导出**；测试：`export::tests::ss_plugin_exported_to_clash_singbox_and_surge_obfs`
  / `ss_v2ray_plugin_is_skipped_in_surge`
- **Hysteria2 obfs / up/down /
  ALPN**；测试：`parse::tests::hysteria2_obfs_parsed_from_uri_and_singbox` /
  `hysteria2_up_down_alpn_parsed`；`export::tests::hysteria2_obfs_exported_to_clash_and_singbox`
  / `hysteria2_up_down_and_alpn_exported`
- **Hysteria2 Gecko 包大小**；测试：
  `parse::tests::hysteria2_gecko_packet_sizes_parsed_from_uri_clash_and_singbox`
  / `hysteria2_gecko_packet_sizes_drop_invalid_pairs_without_dropping_node`；
  `export::tests::hysteria2_gecko_packet_sizes_exported_to_clash_and_singbox` /
  `hysteria2_gecko_packet_sizes_are_ignored_for_salamander_and_invalid_pairs`；
  指纹：`model::tests::fingerprint_includes_hysteria2_gecko_packet_sizes`；
  范围校验：`model::tests::gecko_packet_sizes_keep_only_valid_pairs`
- **Hysteria2 端口跳跃**；测试：`parse::tests::hysteria2_port_hopping_parsed_from_uri_clash_and_singbox`
  / `hysteria2_port_hopping_rejects_invalid_values`；`export::tests::hysteria2_port_hopping_exported_to_clash_singbox_and_surge`
  / `hysteria2_invalid_port_hopping_degrades_to_single_port`；指纹：
  `model::tests::fingerprint_includes_hysteria2_port_hopping`；可选字段容错：
  `model::tests::hysteria2_invalid_port_hopping_does_not_drop_the_node`
- **带宽单位换算（Gbps/kbps）**；测试：`parse::tests::hysteria2_up_down_alpn_parsed`（`1
Gbps`
  → 1000、`500 kbps` → 1）
- **TUIC
  高级参数**；测试：
  `parse::tests::tuic_advanced_fields_parsed_from_uri_clash_and_singbox` /
  `tuic_heartbeat_and_limits_reject_invalid_values`；`export::tests::tuic_advanced_fields_exported`；
  指纹：`model::tests::fingerprint_distinguishes_tuic_password`
- **TUIC
  UDP 承载互斥**；测试：`export::tests::tuic_udp_over_stream_supersedes_relay_mode`
- **通用 ALPN**；测试：`export::tests::vless_alpn_exported_to_clash_v2ray_and_singbox`
- **Trojan
  ws/grpc/h2
  传输**；测试：`export::tests::trojan_websocket_transport_exported_to_clash_and_singbox`
- **REALITY**；测试：`parse::tests::vless_reality_uri_is_parsed` /
  `clash_reality_and_fingerprint_are_parsed`；`export::tests::reality_exported_to_clash_singbox_v2ray`
- **Surge
  类型与传输边界**；测试：`export::tests::surge_skips_vless_and_unsupported_transports`
  / `surge_websocket_params_are_flat_and_tls_key_is_vmess_only` /
  `surge_hysteria2_unknown_obfs_is_skipped`；端到端 `docs/test_subhub.py`
  的「Surge type/transport boundaries」
- **Surge
  多协议行**；测试：`export::tests::surge_exports_hysteria2_tuic_anytls_socks_and_http`
  / `surge_dedupes_names_that_collide_after_sanitizing`
- **导入同批重复远程 URL**；测试：端到端 `docs/test_subhub.py` 的「same remote
  URL twice inside ONE import batch」
- **指纹覆盖**；测试：`model::tests::fingerprint_includes_ss_plugin_and_hysteria2_obfs`
  / `fingerprint_includes_reality_keys` /
  `fingerprint_escapes_pipe_hash_and_backslash`

新增解析回归：

- Clash AnyTLS
  YAML：`parse::tests::clash_anytls_yaml_is_parsed_and_exportable`。
- VLESS 缺省安全层：`parse::tests::vless_uri_without_security_defaults_to_plaintext`。
- Trojan
  gRPC 服务名：`parse::tests::trojan_grpc_service_name_survives_v2ray_export`。
- sing-box HTTP 往返：`parse::tests::singbox_http_outbound_round_trips`。
- Trojan
  gRPC 指纹：`model::tests::fingerprint_distinguishes_trojan_grpc_service_name`。
- ALPN 列表边界：`model::tests::fingerprint_distinguishes_alpn_list_boundaries`。

第二轮解析、测量与导出回归：

- sing-box AnyTLS 往返：`parse::tests::singbox_anytls_round_trips`。
- URI userinfo 拆分顺序：`parse::tests::percent_encoded_colon_stays_in_proxy_password`。
- DNS 缓存端点隔离：`speedtest::tests::dns_cache_separates_ports`。
- Trojan flow 指纹：`model::tests::fingerprint_distinguishes_trojan_flow`。
- 未实测带宽下限：`ops::tests::unmeasured_bandwidth_does_not_satisfy_minimum`。
- Surge TUIC TLS 参数：`export::tests::surge_tuic_keeps_tls_options`。
- 重复订阅合并后的健康计数：`ops::tests::merge_recomputes_health_when_only_removing_nodes`。
- 畸形节点 ids：`handlers::speedtest::tests::invalid_ids_are_rejected`。
- 跳过节点的 SSE 进度：`handlers::speedtest::tests::skipped_nodes_complete_progress`。
- 并发端点单次探测：`speedtest::tests::tcp_ping_all_shares_the_endpoint_cache`。
- SQLite 启动读取失败：`db::tests::try_load_all_reports_schema_read_failure`；
  无法恢复的损坏记录：`db::tests::try_load_all_rejects_fully_corrupt_subscription`。
- 引擎路径校验：`handlers::settings::tests::engine_bin_rejects_unc_and_directories`。
- E2E 安全门禁：`docs/test_subhub.py`（缺少显式 opt-in、本机地址、测试服务
  标记或空库时拒绝运行）。

第三轮解析、测量与安全回归：

- Xray 多目标/多用户：`parse::tests::v2ray_json_expands_all_targets_and_users`。
- TUIC 密码指纹：`model::tests::fingerprint_distinguishes_tuic_password`。
- 普通 TLS uTLS：`export::tests::ordinary_tls_v2ray_export_keeps_utls_fingerprint`。
- Surge 凭据转义：`export::tests::surge_quotes_credentials_and_rejects_control_characters`。
- DNS 多地址回退：`speedtest::tests::connect_tries_the_next_address_after_failure`。
- 取消在途结果：`speedtest::tests::tcp_ping_all_stops_when_progress_callback_says_no`。
- 非有限带宽排序：`ops::tests::sort_speed_puts_non_finite_values_last_in_both_directions`。
- 旧库空摘要：`db::tests::save_rows_rewrites_legacy_null_summaries`。
- 设置写失败：`db::tests::meta_set_reports_write_failure`。
- 引擎类型/可执行文件：`engine::tests::engine_kind_matches_binary_name` /
  `engine_is_runnable_requires_an_existing_file`。
- 远端管理鉴权：`tests::remote_admin_requires_token_but_public_routes_stay_open`。
- 备份国家码：`handlers::subscription::tests::backup_outbound_country_is_normalized_or_cleared`。
