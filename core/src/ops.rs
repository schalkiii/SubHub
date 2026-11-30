use crate::model::{Proxy, Subscription};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// A declarative transform pipeline applied to a set of proxies before export
/// (or display). Mirrors sub-store's "operators" idea: filter -> sort ->
/// rename, applied in order. All fields are optional so the UI can send a
/// partial pipeline.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Transform {
    #[serde(default)]
    pub filters: Vec<FilterRule>,
    pub sort: Option<SortBy>,
    pub rename: Option<RenameRule>,
    /// 数值质量阈值（可选）：导出 / 订阅时排除「带宽低于下限」或「延迟高于上限」
    /// 的节点。单位：带宽**字节/秒**（与被比较的 `Proxy::download_speed_bps` 一致，
    /// 该字段名的 `_bps` 是历史遗留）、延迟 ms。未测速（无对应数据）以及值为
    /// 非有限数（NaN/Inf）的节点按「保留」处理，避免把还没测过、或引擎给了坏
    /// 数据的节点静默删掉。
    #[serde(default)]
    pub min_bandwidth_bps: Option<u64>,
    #[serde(default)]
    pub max_latency_ms: Option<u64>,
}

/// Keep or drop nodes by matching a field.
/// - field: name | type | region | server
/// - mode: include (keep matches) | exclude (drop matches)
/// - match_: contains | regex | exact
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FilterRule {
    pub field: String,
    pub mode: String,
    pub match_: String,
    pub value: String,
}

/// Sort the resulting list.
/// - key: name | latency | speed | type | score
/// - desc: reverse order (for `speed` and `score` the natural ordering is
///   "best first" when `desc == true`; for `latency` the default is
///   "lowest first")
///
/// Availability dominates every key: a node explicitly marked unavailable
/// (`available == Some(false)`) is always moved to the bottom regardless of
/// its column value, so a dead node that still carries a stale latency or
/// bandwidth from a previous good test can never outrank a usable one.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SortBy {
    pub key: String,
    pub desc: bool,
}

/// Regex-rename node names. `pattern` is a Rust regex; `replacement` may use
/// `$1`, `$2`, ... capture groups. Nodes whose name doesn't match are left
/// untouched (regex replace is a no-op on non-matching input).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenameRule {
    pub pattern: String,
    pub replacement: String,
}

fn field_val<'a>(p: &'a Proxy, field: &str) -> std::borrow::Cow<'a, str> {
    match field {
        "name" => std::borrow::Cow::Borrowed(&p.name),
        "type" => std::borrow::Cow::Borrowed(p.type_.as_str()),
        // 与节点列表「地区」列一致：优先实测出口地区，回退名字猜测
        "region" => std::borrow::Cow::Owned(p.effective_region()),
        "server" => std::borrow::Cow::Borrowed(&p.server),
        // 未知字段名退回按名字匹配（WebUI 的筛选下拉只有这四个）。
        _ => std::borrow::Cow::Borrowed(&p.name),
    }
}

/// 导出前地区名修正（**仅作用于传入的节点副本，绝不改动落库数据**）。
///
/// 对「名字未识别地区（`region()` 返回 `"OTHER"`）但实测出口地区
/// （`outbound_country`）已知」的节点，把出口国家码前置到名字前，使 Clash Verge
/// 等按名字匹配地区的客户端不再把它们归为「其他」。例如名字叫「其他」、出口实测为
/// HK 的节点会被重命名为「HK 其他」。
///
/// 重名处理直接复用 `export::ensure_unique_names`（首个保留原名，后续撞名逐个
/// 探测 ` #2` / ` #3` …直到真正未占用）。此处不能自己按计数追加后缀：输入
/// `["A #2", "A", "A"]` 时第三项算出的 `A #2` 会与首项重名，客户端仍以
/// `duplicate name` 拒绝整份配置。
/// `export_str` 内部的同一次调用仍会兜底，这里提前去重只是让重命名后的名字更干净可读。
pub fn region_fixup_for_export(proxies: &mut [Proxy]) {
    for p in proxies.iter_mut() {
        // 需要重命名的节点：region 判定为 OTHER 且已有实测出口地区
        if p.region() == "OTHER" {
            if let Some(code) = p
                .outbound_country
                .as_ref()
                .filter(|c| !c.is_empty())
                .cloned()
            {
                p.name = format!("{} {}", code, p.name);
            }
        }
    }
    crate::export::ensure_unique_names(proxies);
}

/// Compare two optional latency numbers for sorting.
///
/// `None`（未测/无数据）在**任何方向**都排在最后：`desc` 只反转两个都有值的
/// 节点之间的先后，不会把未测节点顶到前面。列表接口与导出算子共用本函数，
/// 保证「延迟 ↑/↓」都不会让一个从未测过的节点排在已测节点之前。
pub fn cmp_opt_u64_missing_last(a: Option<u64>, b: Option<u64>, desc: bool) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) => {
            if desc {
                y.cmp(&x)
            } else {
                x.cmp(&y)
            }
        }
    }
}

/// [`cmp_opt_u64_missing_last`] 的浮点版：非有限值（NaN/Inf）按「无数据」处理，
/// 同样恒沉底，避免坏数据参与排序后位置不确定。
pub fn cmp_opt_f64_missing_last(a: Option<f64>, b: Option<f64>, desc: bool) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let present = |v: Option<f64>| v.filter(|value| value.is_finite());
    match (present(a), present(b)) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) => {
            let ord = x.partial_cmp(&y).unwrap_or(Ordering::Equal);
            if desc {
                ord.reverse()
            } else {
                ord
            }
        }
    }
}

/// Run the full pipeline on a copy of the input list.
///
/// Returns `Err` (with a human-readable message) when a regex used in a filter
/// or the rename rule fails to compile, so the caller can surface the mistake
/// to the user instead of silently producing an empty (include-mode) or
/// all-kept (exclude-mode) export.
pub fn apply(proxies: &[Proxy], t: &Transform) -> Result<Vec<Proxy>, String> {
    // Precompile every regex filter once (not per-node) so a large list with
    // several regex rules doesn't pay a Regex::new cost for every node. A bad
    // regex is reported immediately rather than silently dropping the export.
    // `needle` is the lower-cased `value` for the case-insensitive `contains`
    // branch — pre-computing it keeps a thousands-node list from allocating a
    // lowercase String per node per rule.
    let compiled: Vec<(FilterRule, Option<Regex>, String)> = t
        .filters
        .iter()
        .map(|rule| {
            let re = if rule.match_ == "regex" {
                Some(
                    Regex::new(&rule.value)
                        .map_err(|e| format!("正则过滤器「{}」无效: {}", rule.value, e))?,
                )
            } else {
                None
            };
            Ok((rule.clone(), re, rule.value.to_lowercase()))
        })
        .collect::<Result<Vec<_>, String>>()?;

    // 1) filters (combined as AND)
    let mut out: Vec<Proxy> = proxies
        .iter()
        .filter(|p| {
            compiled
                .iter()
                .all(|(rule, re, needle)| keep(p, rule, re.as_ref(), needle))
        })
        .cloned()
        .collect();

    // 1b) 数值质量阈值：按带宽下限 / 延迟上限过滤。未测速或带宽未实测的节点
    // 无法判断是否超标，按「保留」处理，避免把还没测过的节点误删。
    // `download_speed_bps` 与阈值同为**字节/秒**（字段名的 `_bps` 是历史遗留，
    // 见 model.rs 与 README）；非有限值（引擎返回的 NaN/Inf）按「无法判断」保留，
    // 否则 `NaN >= min` 恒为 false，一个坏数据会把节点静默删掉。
    if let Some(min_bw) = t.min_bandwidth_bps {
        let min = min_bw as f64;
        out.retain(|p| match p.download_speed_bps {
            Some(b) if p.bandwidth_measured && b.is_finite() => b >= min,
            _ => true,
        });
    }
    if let Some(max_lat) = t.max_latency_ms {
        out.retain(|p| match p.latency_ms {
            Some(l) => l <= max_lat,
            None => true,
        });
    }

    // 2) rename
    if let Some(r) = &t.rename {
        let re = Regex::new(&r.pattern)
            .map_err(|e| format!("重命名正则「{}」无效: {}", r.pattern, e))?;
        // `\$1` in the replacement emits a literal `$1` instead of a capture
        // group. Rust's regex uses `$$` for a literal dollar, so map `\$`→`$$`.
        let repl = r.replacement.replace("\\$", "$$");
        for p in out.iter_mut() {
            p.name = re.replace(&p.name, repl.as_str()).to_string();
        }
    }

    // 3) sort
    //
    // Availability dominates: a node explicitly marked unavailable
    // (`available == Some(false)`) ALWAYS sinks to the bottom regardless of the
    // chosen column. Without this, a node that used to work (and still carries a
    // stale `latency_ms` / `download_speed_bps` from that earlier good test)
    // would outrank a healthy node when sorting by latency or speed. Only
    // genuinely usable nodes (available == Some(true) or untested == None)
    // participate in the column ordering.
    if let Some(s) = &t.sort {
        let avail_rank = |p: &Proxy| -> u8 {
            if p.available == Some(false) {
                1
            } else {
                0
            }
        };
        match s.key.as_str() {
            "latency" => out.sort_by(|a, b| {
                avail_rank(a)
                    .cmp(&avail_rank(b))
                    .then_with(|| cmp_opt_u64_missing_last(a.latency_ms, b.latency_ms, s.desc))
            }),
            "tcplat" => out.sort_by(|a, b| {
                avail_rank(a).cmp(&avail_rank(b)).then_with(|| {
                    cmp_opt_u64_missing_last(a.tcp_latency_ms, b.tcp_latency_ms, s.desc)
                })
            }),
            "httplat" => out.sort_by(|a, b| {
                avail_rank(a).cmp(&avail_rank(b)).then_with(|| {
                    cmp_opt_u64_missing_last(a.http_latency_ms, b.http_latency_ms, s.desc)
                })
            }),
            "speed" => out.sort_by(|a, b| {
                // higher bandwidth is better -> `desc` (default) = fastest first；
                // 未测/非有限值恒沉底（与延迟键同一语义）。
                let finite =
                    |proxy: &Proxy| proxy.download_speed_bps.filter(|value| value.is_finite());
                avail_rank(a)
                    .cmp(&avail_rank(b))
                    .then_with(|| cmp_opt_f64_missing_last(finite(a), finite(b), s.desc))
            }),
            "type" => out.sort_by(|a, b| {
                // `desc` 反转键序，但绝不反转「死节点沉底」——可用性优先是
                // 所有排序键共用的前置条件。
                let key = a.type_.as_str().cmp(b.type_.as_str());
                avail_rank(a).cmp(&avail_rank(b)).then_with(|| {
                    if s.desc {
                        key.reverse()
                    } else {
                        key
                    }
                })
            }),
            "score" => {
                // Composite score (see crate::score::score_proxy); higher is
                // better, so the default/dense ordering is "best first" and
                // `desc == false` flips to worst first — mirroring the `speed`
                // key's convention. Availability still dominates (score_proxy
                // already returns 0 for dead nodes, but avail_rank keeps the
                // tie-break behaviour identical to every other key).
                //
                // 先做一次评分再排序：`score_proxy` 会遍历该节点的 unlock 服务
                // 映射，放在比较器里等于对 n 个节点算 ~n·log n 次。
                let mut keyed: Vec<(u8, f64, Proxy)> = out
                    .drain(..)
                    .map(|p| (avail_rank(&p), crate::score::score_proxy(&p), p))
                    .collect();
                keyed.sort_by(|a, b| {
                    a.0.cmp(&b.0).then_with(|| {
                        if s.desc {
                            b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal)
                        } else {
                            a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal)
                        }
                    })
                });
                out = keyed.into_iter().map(|(_, _, p)| p).collect();
            }
            _ => out.sort_by(|a, b| {
                // 默认按键名排序，同样要尊重 `desc`（WebUI 的「降序」勾选框
                // 对名称/类型键此前是静默失效的）。
                let key = a.name.cmp(&b.name);
                avail_rank(a).cmp(&avail_rank(b)).then_with(|| {
                    if s.desc {
                        key.reverse()
                    } else {
                        key
                    }
                })
            }),
        }
    }

    Ok(out)
}

/// Select up to `n` nodes with the highest composite score.
///
/// Only *usable* nodes (`is_usable`: exportable and not confirmed dead) take
/// part. Exporting filters those out afterwards anyway; picking Top-N from the
/// full list would let dead/unsupported entries consume slots and yield fewer
/// than N nodes in the final output.
pub fn top_n_by_score(proxies: &[Proxy], n: usize) -> Vec<Proxy> {
    // Score the *indices* and clone only the selected N: sorting a
    // `Vec<(f64, Proxy)>` deep-copied every candidate (each Proxy carries
    // ~15 optional strings), which for a 5000-node set costs far more than
    // the selection it is meant to avoid.
    let mut keyed: Vec<(f64, usize)> = proxies
        .iter()
        .enumerate()
        .filter(|(_, p)| p.is_usable())
        .map(|(i, p)| (crate::score::score_proxy(p), i))
        .collect();
    // Best first; the index tie-break keeps the ordering identical to the
    // previous stable sort (equal scores preserve input order).
    keyed.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.cmp(&b.1))
    });
    keyed
        .into_iter()
        .take(n)
        .map(|(_, i)| proxies[i].clone())
        .collect()
}

fn keep(p: &Proxy, rule: &FilterRule, re: Option<&Regex>, needle: &str) -> bool {
    let val = field_val(p, &rule.field);
    let matched = match rule.match_.as_str() {
        "regex" => re.map(|r| r.is_match(val.as_ref())).unwrap_or(false),
        "exact" => val == rule.value,
        // 大小写不敏感的子串匹配（`exact` / `regex` 保持敏感，是既有语义）。
        // 值本身没有大写字母时跳过 `to_lowercase` 的整串分配。
        _ => {
            let hay: std::borrow::Cow<str> = if val.chars().any(char::is_uppercase) {
                std::borrow::Cow::Owned(val.to_lowercase())
            } else {
                std::borrow::Cow::Borrowed(val.as_ref())
            };
            hay.contains(needle)
        }
    };
    match rule.mode.as_str() {
        "exclude" => !matched,
        _ => matched, // include (default)
    }
}

/// BestSub-style incremental update of a subscription's node list.
///
/// When a remote subscription is re-fetched, we don't want to throw away the
/// health / speed-test data we already measured for nodes that are still
/// present upstream. This function:
///   1. keeps every node that survives the refresh (matched by `fingerprint()`)
///      and **carries over** its previously measured latency columns
///      (`latency_ms` / `tcp_latency_ms` / `http_latency_ms`), `available`,
///      `download_speed_bps` / `bandwidth_measured`, `last_tested_at`,
///      `consecutive_failures`, `outbound_country` and `unlock`, so a refresh
///      neither blanks the latency columns nor resets the auto-remove counter;
///   2. appends **only the genuinely new** nodes (those whose fingerprint is
///      not in `old`) — these are the only ones that still need a speed test;
///   3. drops nodes that are no longer present in the freshly fetched `new`
///      list (the upstream removed them).
///
/// Returns `(merged, new_nodes)` where `merged` is the full updated node list
/// and `new_nodes` is the subset that should be speed-tested (the rest already
/// have valid, preserved results). Duplicates within `new` itself are also
/// de-duplicated (first occurrence wins) so a subscription never accumulates
/// intra-subscription duplicates.
pub fn incremental_update(old: &[Proxy], new: &[Proxy]) -> (Vec<Proxy>, Vec<Proxy>) {
    // 借用来建索引：这里只读旧节点的 10 个健康字段，克隆整个 old 列表
    // （5000 节点即 5000 次全结构深拷贝）是纯浪费。
    let old_map: HashMap<String, &Proxy> = old.iter().map(|p| (p.fingerprint(), p)).collect();
    let mut seen: HashSet<String> = HashSet::new();
    let mut merged: Vec<Proxy> = Vec::with_capacity(new.len());
    let mut new_nodes: Vec<Proxy> = Vec::new();

    for n in new {
        let fp = n.fingerprint();
        // de-dup within the freshly fetched list (keep first occurrence)
        if !seen.insert(fp.clone()) {
            continue;
        }
        if let Some(o) = old_map.get(&fp) {
            // surviving node: preserve its previously measured health fields
            // (the freshly parsed node has none yet right after a fetch).
            let mut merged_p = n.clone();
            merged_p.latency_ms = o.latency_ms;
            merged_p.tcp_latency_ms = o.tcp_latency_ms;
            merged_p.http_latency_ms = o.http_latency_ms;
            merged_p.available = o.available;
            merged_p.download_speed_bps = o.download_speed_bps;
            merged_p.bandwidth_measured = o.bandwidth_measured;
            merged_p.last_tested_at = o.last_tested_at;
            merged_p.consecutive_failures = o.consecutive_failures;
            merged_p.outbound_country = o.outbound_country.clone();
            merged_p.unlock = o.unlock.clone();
            merged.push(merged_p);
        } else {
            // genuinely new node: collect for (only) its speed test
            merged.push(n.clone());
            new_nodes.push(n.clone());
        }
    }

    (merged, new_nodes)
}

/// Merge incoming subscriptions into an existing store, keyed by `source`.
///
/// This is the single source of truth for `POST /api/subscriptions`（按 URL 添加
/// / 重复添加）的 "re-add == refresh" 语义：
///
/// * An incoming subscription whose `source` already exists is updated **in
///   place** (never duplicated) via [`incremental_update`], which preserves
///   the previously measured health of surviving nodes.
/// * A failed re-fetch (`health.last_error` set) keeps the *old* node list —
///   only the health / error bookkeeping is refreshed — exactly like a normal
///   `refresh`, so a transient network blip can't wipe a working node set.
/// * A subscription whose `source` is new is appended.
///
/// 另外两个入口**故意不走这里**，不要「顺手统一」：
/// - `POST /api/import`（本地粘贴）每次都新增一条订阅，`Subscription::new` 把
///   本地来源固定写成 `"pasted"`（model.rs），若按 `source` 合并，所有粘贴订阅
///   会被并成同一条并互相覆盖。
/// - `POST /api/subscriptions/import`（备份恢复）以备份内容为权威，按远程 URL
///   或备份 `uid` 匹配后整体替换（含健康/用量元数据），语义是恢复而非刷新。
///
/// Returns `(created, added_proxies, new_nodes)` where `created` is the number
/// of *newly created* subscriptions (not merged ones), `added_proxies` is the
/// total node count of those newly created subscriptions, and `new_nodes` is
/// the subset that genuinely has never been measured before (all nodes of a
/// created subscription, plus only the fresh nodes of a merged one). Callers
/// use `new_nodes` for the post-add speed test so re-adding an existing URL
/// refreshes the subscription instead of re-testing every node it contains.
pub fn merge_subscriptions_by_source(
    existing: &mut Vec<Subscription>,
    incoming: Vec<Subscription>,
) -> (usize, usize, Vec<Proxy>) {
    let mut created = 0usize;
    let mut added_proxies = 0usize;
    let mut new_nodes: Vec<Proxy> = Vec::new();
    for sub in incoming {
        if let Some(e) = existing.iter_mut().find(|s| s.source == sub.source) {
            let (merged, fresh) = incremental_update(&e.proxies, &sub.proxies);
            // On a failed re-fetch keep the old node list (merged would be
            // empty / stale) — same as subscription refresh.
            if sub.health.last_error.is_none() {
                e.proxies = merged;
                e.health.recompute(&e.proxies);
                e.health.last_updated_at = sub.health.last_updated_at;
                e.health.upload = sub.health.upload;
                e.health.download = sub.health.download;
                e.health.total = sub.health.total;
                e.health.expire = sub.health.expire;
                new_nodes.extend(fresh);
            }
            e.health.last_checked_at = sub.health.last_checked_at;
            e.health.last_error = sub.health.last_error.clone();
            if sub.fetch_proxy.is_some() {
                e.fetch_proxy = sub.fetch_proxy.clone();
            }
        } else {
            added_proxies += sub.proxies.len();
            new_nodes.extend(sub.proxies.iter().cloned());
            existing.push(sub);
            created += 1;
        }
    }
    (created, added_proxies, new_nodes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Proxy, ProxyType};

    fn node(name: &str, server: &str, port: u16) -> Proxy {
        Proxy::new(name.to_string(), ProxyType::Ss, server.to_string(), port)
    }

    #[test]
    fn incremental_update_keeps_surviving_health_drops_removed_adds_new() {
        // old store: A (tested, alive), B (tested, dead)
        let mut a = node("A", "10.0.0.1", 1);
        a.latency_ms = Some(120);
        a.available = Some(true);
        a.last_tested_at = Some(1000);
        let mut b = node("B", "10.0.0.2", 2);
        b.latency_ms = Some(900);
        b.available = Some(false);
        b.last_tested_at = Some(1000);
        let old = vec![a, b];

        // new fetch: B survives, C is genuinely new, A was removed upstream
        let new_b = node("B", "10.0.0.2", 2); // freshly parsed, no health yet
        let c = node("C", "10.0.0.3", 3);
        let new = vec![new_b, c];

        let (merged, new_nodes) = incremental_update(&old, &new);

        // A dropped, B kept, C added
        assert_eq!(merged.len(), 2, "A removed, B+C remain");
        let merged_b = merged.iter().find(|p| p.name == "B").unwrap();
        // B's previously measured health must be preserved (not re-tested)
        assert_eq!(merged_b.latency_ms, Some(900));
        assert_eq!(merged_b.available, Some(false));
        assert_eq!(merged_b.last_tested_at, Some(1000));
        // only C is new and needs a speed test
        assert_eq!(new_nodes.len(), 1);
        assert_eq!(new_nodes[0].name, "C");
        assert!(merged.iter().all(|p| p.name != "A"));
    }

    #[test]
    fn incremental_update_dedups_within_new() {
        let old: Vec<Proxy> = vec![];
        let x1 = node("X", "10.0.0.9", 9);
        let x2 = node("X", "10.0.0.9", 9); // duplicate fingerprint
        let (merged, new_nodes) = incremental_update(&old, &[x1, x2]);
        assert_eq!(merged.len(), 1, "intra-list duplicates collapsed");
        assert_eq!(new_nodes.len(), 1);
    }

    #[test]
    fn incremental_update_preserves_bandwidth_measured() {
        // Q2: a surviving engine-tested node must keep `bandwidth_measured`
        // across a refresh, otherwise score_proxy() drops its real bandwidth
        // signal and Top-N ranking silently changes.
        let mut a = node("A", "10.0.0.1", 1);
        a.download_speed_bps = Some(25_000_000.0);
        a.bandwidth_measured = true;
        a.latency_ms = Some(80);
        a.available = Some(true);
        let old = vec![a];

        // freshly parsed node has no health yet
        let new_a = node("A", "10.0.0.1", 1);
        let (merged, _new_nodes) = incremental_update(&old, &[new_a]);

        let merged_a = merged.iter().find(|p| p.name == "A").unwrap();
        assert!(
            merged_a.bandwidth_measured,
            "bandwidth_measured must survive refresh"
        );
        assert_eq!(merged_a.download_speed_bps, Some(25_000_000.0));
    }

    #[test]
    fn incremental_update_preserves_latency_columns_and_failure_streak() {
        // 回归：tcp_latency_ms / http_latency_ms / consecutive_failures 是在
        // 双延迟模型与自动移除上线后新增的字段；旧实现只复制 latency_ms，
        // 每次刷新都会把 TCP/HTTP 两列清空、并把连续失败计数归零。
        let mut old_node = node("A", "10.0.0.1", 1);
        old_node.latency_ms = Some(120);
        old_node.tcp_latency_ms = Some(30);
        old_node.http_latency_ms = Some(120);
        old_node.available = Some(true);
        old_node.consecutive_failures = 2;

        let (merged, _) = incremental_update(&[old_node], &[node("A", "10.0.0.1", 1)]);
        let m = &merged[0];
        assert_eq!(m.latency_ms, Some(120));
        assert_eq!(m.tcp_latency_ms, Some(30), "TCP 延迟必须跨刷新保留");
        assert_eq!(m.http_latency_ms, Some(120), "HTTP 延迟必须跨刷新保留");
        assert_eq!(m.consecutive_failures, 2, "连续失败计数必须保留");
    }

    #[test]
    fn rename_emits_literal_dollar_via_escaped_placeholder() {
        // `\$1` in the replacement must yield a literal `$1` (not a capture
        // group reference). Regression guard for the `\$` -> `$$` escaping fix
        // in apply()'s rename step.
        let p = node("US-Test", "10.0.0.5", 5);
        let t = Transform {
            filters: vec![],
            sort: None,
            rename: Some(RenameRule {
                pattern: "US-(.*)".to_string(),
                replacement: "\\$1-OK".to_string(),
            }),
            min_bandwidth_bps: None,
            max_latency_ms: None,
        };
        let out = apply(std::slice::from_ref(&p), &t).unwrap();
        assert_eq!(
            out[0].name, "$1-OK",
            "escaped \\$ must yield a literal dollar"
        );

        // an unescaped `$1` still behaves as a capture-group reference
        let t2 = Transform {
            filters: vec![],
            sort: None,
            rename: Some(RenameRule {
                pattern: "US-(.*)".to_string(),
                replacement: "$1".to_string(),
            }),
            min_bandwidth_bps: None,
            max_latency_ms: None,
        };
        let out2 = apply(&[p], &t2).unwrap();
        assert_eq!(out2[0].name, "Test", "unescaped $1 stays a capture group");
    }

    #[test]
    fn bad_regex_in_filter_returns_err_not_silent_empty() {
        // A malformed regex must surface as Err so the UI can show the error
        // instead of silently exporting nothing (include mode) or everything
        // (exclude mode). Regression guard for the T71 regex-compile fix.
        let p = node("US-Test", "10.0.0.5", 5);
        let t = Transform {
            filters: vec![FilterRule {
                field: "name".to_string(),
                mode: "include".to_string(),
                match_: "regex".to_string(),
                value: "[unclosed".to_string(),
            }],
            sort: None,
            rename: None,
            min_bandwidth_bps: None,
            max_latency_ms: None,
        };
        let res = apply(&[p], &t);
        assert!(res.is_err(), "invalid regex must return Err, got Ok");
        assert!(
            res.unwrap_err().contains("无效"),
            "error message must name the bad regex"
        );
    }

    #[test]
    fn bad_regex_in_rename_returns_err() {
        let p = node("US-Test", "10.0.0.5", 5);
        let t = Transform {
            filters: vec![],
            sort: None,
            rename: Some(RenameRule {
                pattern: "*badclass".to_string(),
                replacement: "x".to_string(),
            }),
            min_bandwidth_bps: None,
            max_latency_ms: None,
        };
        let res = apply(&[p], &t);
        assert!(res.is_err(), "invalid rename regex must return Err");
        assert!(
            res.unwrap_err().contains("重命名正则"),
            "error must name the rename rule"
        );
    }

    #[test]
    fn sort_latency_keeps_unavailable_at_bottom() {
        // Regression for "按延迟排序时大量不可用节点排在前排". A node
        // that used to work keeps a *stale* low latency after it dies; a
        // healthy node may have a higher latency. Availability must dominate:
        // the unavailable node (low latency) must sink below the available
        // one (high latency).
        let mut dead = node("Dead", "10.0.0.1", 1);
        dead.latency_ms = Some(10); // stale good value
        dead.available = Some(false);
        let mut alive = node("Alive", "10.0.0.2", 2);
        alive.latency_ms = Some(500);
        alive.available = Some(true);

        let t_asc = Transform {
            filters: vec![],
            sort: Some(SortBy {
                key: "latency".to_string(),
                desc: false,
            }),
            rename: None,
            min_bandwidth_bps: None,
            max_latency_ms: None,
        };
        let out = apply(&[dead.clone(), alive.clone()], &t_asc).unwrap();
        assert_eq!(
            out[0].name, "Alive",
            "available must outrank unavailable even with higher latency"
        );
        assert_eq!(out[1].name, "Dead");

        // descending must also keep the unavailable node last
        let t_desc = Transform {
            filters: vec![],
            sort: Some(SortBy {
                key: "latency".to_string(),
                desc: true,
            }),
            rename: None,
            min_bandwidth_bps: None,
            max_latency_ms: None,
        };
        let out2 = apply(&[dead, alive], &t_desc).unwrap();
        assert_eq!(
            out2[0].name, "Alive",
            "descending: available still before unavailable"
        );
        assert_eq!(out2[1].name, "Dead");
    }

    #[test]
    fn sort_score_orders_best_first_and_sinks_dead() {
        // Q/B6: `sort.key == "score"` must use the shared score_proxy —
        // best composite score first when desc == true, dead nodes always last
        // (they score 0 AND avail_rank sinks them).
        let mut fast = node("Fast", "10.0.0.1", 1);
        fast.available = Some(true);
        fast.latency_ms = Some(50);
        let mut slow = node("Slow", "10.0.0.2", 2);
        slow.available = Some(true);
        slow.latency_ms = Some(1500);
        let mut dead = node("Dead", "10.0.0.3", 3);
        dead.available = Some(false);
        dead.latency_ms = Some(1); // stale perfect latency must not matter

        let t = Transform {
            filters: vec![],
            sort: Some(SortBy {
                key: "score".to_string(),
                desc: true,
            }),
            rename: None,
            min_bandwidth_bps: None,
            max_latency_ms: None,
        };
        let out = apply(&[dead.clone(), slow.clone(), fast.clone()], &t).unwrap();
        assert_eq!(out[0].name, "Fast", "best score first");
        assert_eq!(out[1].name, "Slow");
        assert_eq!(out[2].name, "Dead", "dead node must sink to the bottom");

        // ascending flips the usable nodes but the dead one still sinks
        let t_asc = Transform {
            filters: vec![],
            sort: Some(SortBy {
                key: "score".to_string(),
                desc: false,
            }),
            rename: None,
            min_bandwidth_bps: None,
            max_latency_ms: None,
        };
        let out2 = apply(&[fast, dead, slow], &t_asc).unwrap();
        assert_eq!(out2[0].name, "Slow", "ascending: worst usable score first");
        assert_eq!(out2[1].name, "Fast");
        assert_eq!(
            out2[2].name, "Dead",
            "avail_rank keeps dead last even ascending"
        );
    }

    #[test]
    fn sort_speed_keeps_unavailable_at_bottom() {
        // Same dominance guarantee when sorting by bandwidth: a dead node
        // carrying a stale high `download_speed_bps` must not outrank a
        // live one.
        let mut dead = node("Dead", "10.0.0.1", 1);
        dead.download_speed_bps = Some(80_000_000.0); // stale, 80 MB/s
        dead.available = Some(false);
        let mut alive = node("Alive", "10.0.0.2", 2);
        alive.download_speed_bps = Some(5_000_000.0); // 5 MB/s
        alive.available = Some(true);

        let t = Transform {
            filters: vec![],
            sort: Some(SortBy {
                key: "speed".to_string(),
                desc: true,
            }),
            rename: None,
            min_bandwidth_bps: None,
            max_latency_ms: None,
        };
        let out = apply(&[dead, alive], &t).unwrap();
        assert_eq!(
            out[0].name, "Alive",
            "available must outrank dead even with lower speed"
        );
        assert_eq!(out[1].name, "Dead");
    }

    #[test]
    fn sort_speed_puts_non_finite_values_last_in_both_directions() {
        let mut nodes = Vec::new();
        for (name, value) in [
            ("nan", Some(f64::NAN)),
            ("fast", Some(100.0)),
            ("slow", Some(10.0)),
            ("inf", Some(f64::INFINITY)),
            ("missing", None),
        ] {
            let mut proxy = node(name, "10.0.0.1", 1);
            proxy.available = Some(true);
            proxy.download_speed_bps = value;
            nodes.push(proxy);
        }
        for desc in [true, false] {
            let transform = Transform {
                filters: vec![],
                sort: Some(SortBy {
                    key: "speed".into(),
                    desc,
                }),
                rename: None,
                min_bandwidth_bps: None,
                max_latency_ms: None,
            };
            let output = apply(&nodes, &transform).unwrap();
            let finite: Vec<_> = output
                .iter()
                .filter(|proxy| proxy.download_speed_bps.is_some_and(f64::is_finite))
                .map(|proxy| proxy.name.as_str())
                .collect();
            assert_eq!(
                finite,
                if desc {
                    vec!["fast", "slow"]
                } else {
                    vec!["slow", "fast"]
                }
            );
            let names: Vec<_> = output.iter().map(|proxy| proxy.name.as_str()).collect();
            assert_eq!(names[0], if desc { "fast" } else { "slow" }, "{names:?}");
            assert!(
                output[2..]
                    .iter()
                    .all(|proxy| !proxy.download_speed_bps.is_some_and(f64::is_finite)),
                "{names:?}"
            );
        }
    }

    #[test]
    fn top_n_selects_only_usable_nodes() {
        // 死节点虽然可能带着旧的超低延迟，也不能占用 Top-N 名额；Other 类型
        // 同样会在导出前被过滤，不应参与选取。
        let mut dead = node("Dead", "10.0.0.1", 1);
        dead.password = Some("pw".into());
        dead.method = Some("aes-256-gcm".into());
        dead.available = Some(false);
        dead.latency_ms = Some(1);
        let mut alive_fast = node("AliveFast", "10.0.0.2", 2);
        alive_fast.password = Some("pw".into());
        alive_fast.method = Some("aes-256-gcm".into());
        alive_fast.available = Some(true);
        alive_fast.latency_ms = Some(50);
        let mut alive_slow = node("AliveSlow", "10.0.0.3", 3);
        alive_slow.password = Some("pw".into());
        alive_slow.method = Some("aes-256-gcm".into());
        alive_slow.available = Some(true);
        alive_slow.latency_ms = Some(500);
        let mut other = node("Other", "10.0.0.4", 4);
        other.type_ = ProxyType::Other;

        let picked = top_n_by_score(&[dead, other, alive_slow, alive_fast], 2);
        assert_eq!(picked.len(), 2, "应取到 2 个可用节点");
        assert_eq!(picked[0].name, "AliveFast", "评分高的排前");
        assert_eq!(picked[1].name, "AliveSlow");

        // n 大于可用节点数时返回全部可用节点，不报错。
        let mut single = node("a", "1.1.1.1", 1);
        single.password = Some("pw".into());
        single.method = Some("aes-256-gcm".into());
        let all = top_n_by_score(&[single], 10);
        assert_eq!(all.len(), 1);
    }

    #[test]
    fn numeric_thresholds_drop_slow_high_latency_keep_untested() {
        // 排除带宽低于下限、延迟高于上限的节点；未测速（无数据）节点保留。
        let mut fast = node("Fast", "10.0.0.1", 1);
        fast.available = Some(true);
        fast.latency_ms = Some(50);
        fast.download_speed_bps = Some(50_000_000.0);
        fast.bandwidth_measured = true;
        let mut slow = node("Slow", "10.0.0.2", 2);
        slow.available = Some(true);
        slow.latency_ms = Some(1500);
        slow.download_speed_bps = Some(40_000_000.0);
        slow.bandwidth_measured = true;
        let mut weak = node("Weak", "10.0.0.3", 3);
        weak.available = Some(true);
        weak.latency_ms = Some(80);
        weak.download_speed_bps = Some(1_000_000.0); // 1 MB/s
        weak.bandwidth_measured = true;
        // 未测速：无延迟 / 带宽数据
        let untested = node("Untested", "10.0.0.4", 4);

        let t = Transform {
            filters: vec![],
            sort: None,
            rename: None,
            min_bandwidth_bps: Some(5_000_000), // 5 MB/s 下限
            max_latency_ms: Some(500),
        };
        let out = apply(
            &[fast.clone(), slow.clone(), weak.clone(), untested.clone()],
            &t,
        )
        .unwrap();
        let names: Vec<&str> = out.iter().map(|p| p.name.as_str()).collect();
        assert!(names.contains(&"Fast"), "快且低延迟应保留");
        assert!(!names.contains(&"Slow"), "高延迟应排除");
        assert!(!names.contains(&"Weak"), "低带宽应排除");
        assert!(
            names.contains(&"Untested"),
            "未测速（无数据）应保留，不误删"
        );
    }

    #[test]
    fn merge_creates_new_and_counts_only_added_proxies() {
        // Two brand-new subscriptions are both created; `added` reflects the
        // node count of the genuinely new subs (not any merged ones).
        let mut store: Vec<Subscription> = vec![];
        let a = Subscription::new(
            "A".into(),
            "https://a.example/sub".into(),
            vec![node("n1", "1.1.1.1", 1)],
        );
        let b = Subscription::new(
            "B".into(),
            "https://b.example/sub".into(),
            vec![node("n2", "2.2.2.2", 2), node("n3", "3.3.3.3", 3)],
        );

        let (created, added, fresh) = merge_subscriptions_by_source(&mut store, vec![a, b]);
        assert_eq!(created, 2, "both subscriptions are new");
        assert_eq!(added, 3, "three nodes across the two new subs");
        assert_eq!(fresh.len(), 3, "all nodes of new subs need a first test");
        assert_eq!(store.len(), 2);
    }

    #[test]
    fn merge_does_not_duplicate_on_re_add() {
        // Re-adding an existing source URL must update in place, not create a
        // second entry (the bug Round Q's e2e test caught: duplicate URLs).
        let mut store: Vec<Subscription> = vec![];
        let first = Subscription::new(
            "A".into(),
            "https://a.example/sub".into(),
            vec![node("n1", "1.1.1.1", 1)],
        );
        merge_subscriptions_by_source(&mut store, vec![first]);
        assert_eq!(store.len(), 1);

        // re-add the same source with a different node set
        let again = Subscription::new(
            "A".into(),
            "https://a.example/sub".into(),
            vec![node("n2", "2.2.2.2", 2)],
        );
        let (created, added, fresh) = merge_subscriptions_by_source(&mut store, vec![again]);
        assert_eq!(created, 0, "no new subscription created on re-add");
        assert_eq!(added, 0, "re-add is a refresh, not an addition");
        assert_eq!(
            store.len(),
            1,
            "still a single subscription, not a duplicate"
        );
        assert_eq!(store[0].proxies.len(), 1);
        assert_eq!(
            store[0].proxies[0].name, "n2",
            "node list replaced by refresh"
        );
        assert_eq!(fresh.len(), 1, "only the genuinely new node is re-tested");
        assert_eq!(fresh[0].name, "n2");
    }

    #[test]
    fn merge_recomputes_health_when_only_removing_nodes() {
        let mut store = vec![Subscription::new(
            "A".into(),
            "https://a.example/sub".into(),
            vec![node("n1", "1.1.1.1", 1), node("n2", "2.2.2.2", 2)],
        )];
        let proxies = store[0].proxies.clone();
        store[0].health.recompute(&proxies);
        assert_eq!(store[0].health.node_count, 2);

        let incoming = Subscription::new(
            "A".into(),
            "https://a.example/sub".into(),
            vec![node("n1", "1.1.1.1", 1)],
        );
        let (_, _, fresh) = merge_subscriptions_by_source(&mut store, vec![incoming]);
        assert!(fresh.is_empty(), "没有新增节点就不需要重测");
        assert_eq!(store[0].proxies.len(), 1);
        assert_eq!(store[0].health.node_count, 1);
    }

    #[test]
    fn merge_keeps_old_nodes_on_failed_refetch() {
        // A failed re-fetch (last_error set) must preserve the existing node
        // list and only record the error — never wipe working nodes.
        let mut store: Vec<Subscription> = vec![];
        let mut good = Subscription::new(
            "A".into(),
            "https://a.example/sub".into(),
            vec![node("n1", "1.1.1.1", 1), node("n2", "2.2.2.2", 2)],
        );
        good.health.last_error = None;
        merge_subscriptions_by_source(&mut store, vec![good]);

        let mut failed = Subscription::new("A".into(), "https://a.example/sub".into(), vec![]);
        failed.health.last_error = Some("connection refused".to_string());
        failed.health.last_checked_at = Some(999);
        let (created, added, fresh) = merge_subscriptions_by_source(&mut store, vec![failed]);

        assert_eq!(created, 0);
        assert_eq!(added, 0);
        assert!(fresh.is_empty(), "failed re-fetch has nothing to test");
        assert_eq!(store.len(), 1);
        assert_eq!(
            store[0].proxies.len(),
            2,
            "old nodes preserved on failed refetch"
        );
        assert_eq!(
            store[0].health.last_error.as_deref(),
            Some("connection refused")
        );
        assert_eq!(store[0].health.last_checked_at, Some(999));
    }

    #[test]
    fn merge_refresh_preserves_surviving_health() {
        // A successful refresh of an existing subscription must keep measured
        // health for surviving nodes (via incremental_update) and report the
        // merged total, not create a duplicate.
        let mut store: Vec<Subscription> = vec![];
        let mut existing = Subscription::new("A".into(), "https://a.example/sub".into(), vec![]);
        // pre-existing measured node
        let mut measured = node("keep", "1.1.1.1", 1);
        measured.latency_ms = Some(42);
        measured.available = Some(true);
        measured.last_tested_at = Some(100);
        existing.proxies = vec![measured];
        merge_subscriptions_by_source(&mut store, vec![existing]);

        // refresh returns the same node plus one genuinely new node
        let refresher = Subscription::new(
            "A".into(),
            "https://a.example/sub".into(),
            vec![node("keep", "1.1.1.1", 1), node("brandnew", "9.9.9.9", 9)],
        );
        let (created, added, fresh) = merge_subscriptions_by_source(&mut store, vec![refresher]);

        assert_eq!(created, 0);
        assert_eq!(
            added, 0,
            "re-add is a refresh; the new node is not 'added' by count"
        );
        assert_eq!(fresh.len(), 1, "only brandnew needs a test");
        assert_eq!(fresh[0].name, "brandnew");
        assert_eq!(store.len(), 1);
        assert_eq!(store[0].proxies.len(), 2, "surviving + new node present");
        let kept = store[0].proxies.iter().find(|p| p.name == "keep").unwrap();
        assert_eq!(
            kept.latency_ms,
            Some(42),
            "measured latency preserved across refresh"
        );
        assert!(store[0].proxies.iter().any(|p| p.name == "brandnew"));
    }

    #[test]
    fn region_fixup_renames_other_with_outbound_and_dedups() {
        // 名字无地区（region==OTHER）但实测出口地区已知 → 前置国家码重命名，
        // 让 Clash Verge 按名字匹配不再归为「其他」。
        let mut a = node("其他", "1.1.1.1", 1);
        a.region(); // 确保 region 判定为 OTHER（名字不含地区信号）
        a.outbound_country = Some("HK".into());
        let mut b = node("其他", "2.2.2.2", 2); // 同名、同出口，需去重
        b.outbound_country = Some("HK".into());
        let mut c = node("香港节点", "3.3.3.3", 3); // 名字已有地区 → 不改
        c.outbound_country = Some("JP".into());
        let d = node("未实测节点", "4.4.4.4", 4); // 无出口地区 → 不改
                                                  // region() 应为 OTHER（名字无地区信号）以验证「不改」分支
        assert_eq!(d.region(), "OTHER");

        let mut all = vec![a, b, c, d];
        region_fixup_for_export(&mut all);

        let by_name = |n: &str| all.iter().find(|p| p.server == n).unwrap();
        assert_eq!(by_name("1.1.1.1").name, "HK 其他");
        assert_eq!(by_name("2.2.2.2").name, "HK 其他 #2", "同名同出口需去重");
        assert_eq!(by_name("3.3.3.3").name, "香港节点", "名字已含地区不改");
        assert_eq!(by_name("4.4.4.4").name, "未实测节点", "无出口地区不改");
    }

    #[test]
    fn region_fixup_does_not_emit_a_name_that_is_already_taken() {
        // 计数式后缀会撞名：输入顺序 ["A #2", "A", "A"] 时第三项算出的 "A #2"
        // 与首项重名，客户端以 `duplicate name` 拒绝整份配置。
        let mut n1 = node("A #2", "1.1.1.1", 1);
        n1.outbound_country = Some("HK".into());
        let mut n2 = node("A", "2.2.2.2", 2);
        n2.outbound_country = Some("HK".into());
        let mut n3 = node("A", "3.3.3.3", 3);
        n3.outbound_country = Some("HK".into());
        let mut all = vec![n1, n2, n3];
        region_fixup_for_export(&mut all);
        let names: Vec<&str> = all.iter().map(|p| p.name.as_str()).collect();
        let uniq: std::collections::HashSet<&str> = names.iter().copied().collect();
        assert_eq!(
            uniq.len(),
            names.len(),
            "重命名后名字必须互不重复: {names:?}"
        );
    }

    #[test]
    fn sort_desc_applies_to_name_and_type_keys() {
        // 「降序」勾选框此前只对 latency/speed/score 生效，name/type 静默按升序。
        let mk = |name: &str, ty: ProxyType| {
            let mut p = node(name, "1.1.1.1", 1);
            p.type_ = ty;
            p
        };
        let list = vec![
            mk("A-ss", ProxyType::Ss),
            mk("B-vmess", ProxyType::Vmess),
            mk("C-trojan", ProxyType::Trojan),
        ];

        let asc = apply(
            &list,
            &Transform {
                sort: Some(SortBy {
                    key: "name".into(),
                    desc: false,
                }),
                ..Default::default()
            },
        )
        .unwrap();
        let desc = apply(
            &list,
            &Transform {
                sort: Some(SortBy {
                    key: "name".into(),
                    desc: true,
                }),
                ..Default::default()
            },
        )
        .unwrap();
        let asc_names: Vec<&str> = asc.iter().map(|p| p.name.as_str()).collect();
        let desc_names: Vec<&str> = desc.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(asc_names, vec!["A-ss", "B-vmess", "C-trojan"]);
        assert_eq!(
            desc_names,
            vec!["C-trojan", "B-vmess", "A-ss"],
            "名称降序未生效"
        );

        let tdesc = apply(
            &list,
            &Transform {
                sort: Some(SortBy {
                    key: "type".into(),
                    desc: true,
                }),
                ..Default::default()
            },
        )
        .unwrap();
        let types: Vec<&str> = tdesc.iter().map(|p| p.type_.as_str()).collect();
        assert_eq!(types, vec!["vmess", "trojan", "ss"], "类型降序未生效");
    }

    #[test]
    fn sort_desc_still_sinks_unavailable_nodes() {
        // 反转键序不得连带反转「死节点沉底」这一前置条件。
        let mut dead = node("A-dead", "1.1.1.1", 1);
        dead.available = Some(false);
        let live = node("Z-live", "2.2.2.2", 2);
        let out = apply(
            &[live.clone(), dead.clone()],
            &Transform {
                sort: Some(SortBy {
                    key: "name".into(),
                    desc: true,
                }),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(out[0].name, "Z-live", "降序时可用节点仍应在前");
        assert_eq!(out[1].name, "A-dead", "判死节点仍应沉底");
    }

    #[test]
    fn bandwidth_threshold_ignores_non_finite_measurement() {
        // 引擎异常给出的 NaN 不应让 `NaN >= min` 恒 false 而静默删掉节点。
        let mut nan = node("NAN-node", "1.1.1.1", 1);
        nan.available = Some(true);
        nan.download_speed_bps = Some(f64::NAN);
        let mut slow = node("Slow-node", "2.2.2.2", 2);
        slow.available = Some(true);
        slow.download_speed_bps = Some(1.0);
        slow.bandwidth_measured = true;
        let out = apply(
            &[nan, slow],
            &Transform {
                min_bandwidth_bps: Some(1_000_000),
                ..Default::default()
            },
        )
        .unwrap();
        let names: Vec<&str> = out.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["NAN-node"],
            "坏数据应按「无法判断」保留: {names:?}"
        );
    }

    #[test]
    fn unmeasured_bandwidth_does_not_satisfy_minimum() {
        let mut tcp_estimate = node("TCP-estimate", "1.1.1.1", 1);
        tcp_estimate.available = Some(true);
        tcp_estimate.download_speed_bps = Some(1.0);
        tcp_estimate.bandwidth_measured = false;

        let out = apply(
            std::slice::from_ref(&tcp_estimate),
            &Transform {
                min_bandwidth_bps: Some(1_000_000),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(out.len(), 1, "未实测带宽应按无法判断保留");
    }

    #[test]
    fn contains_filter_matches_case_insensitively_on_both_sides() {
        // 预编译 needle 后，值大小写与字段大小写仍要双向不敏感。
        let list = vec![
            node("HK-Alpha", "1.1.1.1", 1),
            node("JP-beta", "2.2.2.2", 2),
        ];
        let out = apply(
            &list,
            &Transform {
                filters: vec![FilterRule {
                    field: "name".into(),
                    mode: "include".into(),
                    match_: "contains".into(),
                    value: "alpha".into(),
                }],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].name, "HK-Alpha");
    }

    #[test]
    fn missing_latency_sinks_last_in_both_sort_directions() {
        use super::cmp_opt_u64_missing_last;
        use std::cmp::Ordering;
        assert_eq!(
            cmp_opt_u64_missing_last(None, Some(10), false),
            Ordering::Greater,
            "升序：未测沉底"
        );
        assert_eq!(
            cmp_opt_u64_missing_last(None, Some(10), true),
            Ordering::Greater,
            "降序：未测仍沉底（不得被 reverse 翻到前面）"
        );
        assert_eq!(
            cmp_opt_u64_missing_last(Some(200), Some(10), true),
            Ordering::Less,
            "降序：200 排在 10 前"
        );
        assert_eq!(cmp_opt_u64_missing_last(None, None, true), Ordering::Equal);
    }

    #[test]
    fn missing_bandwidth_and_nan_sink_last_in_both_directions() {
        use super::cmp_opt_f64_missing_last;
        use std::cmp::Ordering;
        assert_eq!(
            cmp_opt_f64_missing_last(None, Some(1.0), true),
            Ordering::Greater
        );
        assert_eq!(
            cmp_opt_f64_missing_last(Some(f64::NAN), Some(1.0), true),
            Ordering::Greater,
            "NaN 按无数据处理"
        );
        assert_eq!(
            cmp_opt_f64_missing_last(Some(f64::INFINITY), Some(1.0), true),
            Ordering::Greater,
            "Inf 也按无数据处理"
        );
        assert_eq!(
            cmp_opt_f64_missing_last(Some(1.0), Some(2.0), false),
            Ordering::Less
        );
    }

    #[test]
    fn export_sort_keeps_untested_nodes_last_when_descending() {
        let mut slow = node("slow", "1.1.1.1", 1);
        slow.latency_ms = Some(300);
        let mut fast = node("fast", "2.2.2.2", 2);
        fast.latency_ms = Some(50);
        let untested = node("untested", "3.3.3.3", 3);
        let out = apply(
            &[slow, fast, untested],
            &Transform {
                sort: Some(SortBy {
                    key: "latency".into(),
                    desc: true,
                }),
                ..Default::default()
            },
        )
        .unwrap();
        let names: Vec<&str> = out.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["slow", "fast", "untested"]);
    }

    #[test]
    fn export_sort_keeps_unmeasured_bandwidth_last_when_ascending() {
        let mut slow = node("slow", "1.1.1.1", 1);
        slow.download_speed_bps = Some(1.0);
        slow.bandwidth_measured = true;
        let mut fast = node("fast", "2.2.2.2", 2);
        fast.download_speed_bps = Some(9.0);
        fast.bandwidth_measured = true;
        let untested = node("untested", "3.3.3.3", 3);
        let out = apply(
            &[fast, slow, untested],
            &Transform {
                sort: Some(SortBy {
                    key: "speed".into(),
                    desc: false,
                }),
                ..Default::default()
            },
        )
        .unwrap();
        let names: Vec<&str> = out.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["slow", "fast", "untested"]);
    }
}
