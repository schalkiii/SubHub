//! 节点视图相关 handler：节点列表（分页 / 排序 / 过滤）、仪表盘汇总、健康趋势，
//! 以及节点出口地区（geo）探测。
use super::{etag_matches, json_bytes_with_etag, not_modified};
use crate::*;
use crate::{
    apply_mode, engine_bin_of, flatten_dedup, flatten_dedup_refs, now_ms, parse_desc,
    sub_to_summary, LockExt,
};
use axum::{
    body::Bytes,
    extract::{Query, State},
    http::HeaderMap,
    response::{IntoResponse, Response},
    Json,
};
use std::collections::HashMap;
use subhub_core::Proxy;
/// BestSub-style outbound geo detection: route each proxy through the external
/// engine and ask the geo-IP channels for the exit country. Persists the code
/// back onto each proxy. No-op (empty result) when no engine is configured.
pub(crate) async fn geo_detect(
    State(state): State<AppState>,

    Json(req): Json<SpeedTestReq>,
) -> Result<Json<Vec<serde_json::Value>>, (StatusCode, String)> {
    // 与测速 / 解锁共用同一把锁：出口检测也会拉起引擎并写回节点，不能和
    // 全量测速同时跑，否则引擎进程配额被两边争抢、`last_tested_at` 也会乱。
    let _speedtest_guard = speedtest_lock().clone().lock_owned().await;
    let timeout_ms = clamp_speedtest_timeout(req.timeout_ms.unwrap_or(8000));

    let mut proxies: Vec<Proxy> = {
        let guard = state.store.lock_ok();

        flatten_dedup(&guard, None)
    };
    let mode = req.mode.clone().unwrap_or_default();
    if !mode.is_empty() {
        proxies = apply_mode(proxies, &mode);
    }

    let engine_bin = engine_bin_of(&state).filter(|bin| engine::engine_is_runnable(bin));
    let ran_engine = engine_bin.is_some();
    let countries: Vec<Option<String>> = if let Some(bin) = engine_bin {
        engine::detect_outbound_country(&proxies, &bin, timeout_ms, proxies.len()).await
    } else {
        vec![None; proxies.len()]
    };

    let now = now_ms();

    // Index results by fingerprint once (O(N)) instead of a linear `.find()`

    // per stored proxy (which was O(N²) across thousands of nodes × results).

    let cc_by_fp: std::collections::HashMap<String, Option<String>> = proxies
        .iter()
        .zip(countries.iter())
        .map(|(p, cc)| (p.fingerprint(), cc.clone()))
        .collect();

    if ran_engine {
        {
            let mut guard = state.store.lock_ok();

            for sub in guard.iter_mut() {
                for p in sub.proxies.iter_mut() {
                    if let Some(cc) = cc_by_fp.get(&p.fingerprint()) {
                        // Always refresh: a probe run that returned `None` (no

                        // country / detection failed) must clear the stale value

                        // rather than leaving last run's country behind.

                        p.outbound_country = cc.clone();

                        p.last_tested_at = Some(now);
                    }
                }
            }
        }

        persist_or_500(&state)?;
    }

    Ok(Json(
        proxies
            .iter()
            .zip(countries.iter())
            .map(|(p, cc)| {
                serde_json::json!({

                    "name": p.name,

                    "server": p.server,

                    "outbound_country": cc,

                })
            })
            .collect(),
    ))
}

/// Composite node score in [0, 100].
///
/// Thin wrapper over the single source of truth in `subhub_core::score_proxy`
/// so the score column shown by `list_proxies`, the Top-N selection in
/// `merge_export` / `sub_export` and the `sort.key == "score"` branch of
/// `ops::apply` can never disagree on ordering.
pub(crate) fn score_proxy(p: &Proxy) -> f64 {
    subhub_core::score_proxy(p)
}

/// Build the JSON object for one node together with the subscription metadata
/// shared by `/api/proxies` and `/api/nodes/top`.
///
/// Keeping this in one place means the two endpoints can never drift on
/// `sub_id` / `sub_name` / `region` / `score` (they previously duplicated the
/// same 20-line block). `fingerprint` is attached only for endpoints that let
/// the client target a single node; Top-N keeps its historical shape.
pub(crate) fn proxy_json_item(
    p: &Proxy,
    sub_id: &str,
    sub_name: &str,
    region: &str,
    score: f64,
    with_fingerprint: bool,
) -> serde_json::Value {
    let mut v = serde_json::to_value(p).unwrap_or(serde_json::Value::Null);
    if let Some(obj) = v.as_object_mut() {
        obj.insert("sub_id".into(), serde_json::Value::String(sub_id.into()));
        obj.insert(
            "sub_name".into(),
            serde_json::Value::String(sub_name.into()),
        );
        if with_fingerprint {
            obj.insert(
                "fingerprint".into(),
                serde_json::Value::String(p.fingerprint()),
            );
        }
        obj.insert("region".into(), serde_json::Value::String(region.into()));
        obj.insert(
            "score".into(),
            serde_json::to_value(score).unwrap_or(serde_json::Value::Null),
        );
    }
    v
}

/// Clamp/normalize pagination and return the half-open slice bounds.
///
/// `page` is user input: anything below 1 is treated as 1, `page_size` is
/// clamped to 1..=500, and the offset uses saturating math so a hostile
/// `page=usize::MAX` yields an empty page instead of an overflow panic
/// (debug builds) or a wrapped offset (release builds).
pub(crate) fn page_bounds(total: usize, page: usize, page_size: usize) -> (usize, usize) {
    let page = page.max(1);
    let page_size = page_size.clamp(1, 500);
    let start = (page - 1).saturating_mul(page_size);
    let end = start.saturating_add(page_size).min(total);
    (start.min(total), end)
}

/// 列表 ETag：只要数据版本或查询参数变化就换标签。列表缓存和实时计算
/// 用同一个标签，避免“缓存命中返回一个 ETag、冷路径返回另一个”。
fn list_etag(version: u64, epoch: u64, q: &ListQuery) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    "proxies".hash(&mut hasher);
    epoch.hash(&mut hasher);
    version.hash(&mut hasher);
    q.hash(&mut hasher);
    format!("\"{:016x}\"", hasher.finish())
}

/// 仪表盘 ETag：汇总只依赖数据版本，不看查询参数。
fn dashboard_etag(version: u64, epoch: u64) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    "dashboard".hash(&mut hasher);
    epoch.hash(&mut hasher);
    version.hash(&mut hasher);
    format!("\"{:016x}\"", hasher.finish())
}

/// Rebuild the per-node search/region index once per `data_version`, then reuse
/// it across as many page/search/filter requests as the data stays unchanged.
/// Region detection and lowercasing were the dominant cost of the cold search
/// path: every request scanned and allocated for all ~6.5k nodes.
fn node_index_for(
    state: &AppState,
    version: u64,
    store: &[subhub_core::Subscription],
) -> std::sync::Arc<NodeIndex> {
    let mut cache = state.node_index.lock_ok();
    if let Some(index) = cache.as_ref() {
        if index.version == version {
            return std::sync::Arc::clone(index);
        }
    }
    let nodes = store
        .iter()
        .map(|sub| {
            sub.proxies
                .iter()
                .map(|p| {
                    let region = p.effective_region_code();
                    NodeMeta {
                        region_lower: region.to_lowercase(),
                        region: region.into_owned(),
                        name_lower: p.name.to_lowercase(),
                        server_lower: p.server.to_lowercase(),
                    }
                })
                .collect()
        })
        .collect();
    let index = std::sync::Arc::new(NodeIndex { version, nodes });
    *cache = Some(std::sync::Arc::clone(&index));
    index
}

pub(crate) async fn list_proxies(
    State(state): State<AppState>,

    Query(q): Query<ListQuery>,

    headers: HeaderMap,
) -> Response {
    let version = state
        .data_version
        .load(std::sync::atomic::Ordering::Acquire);
    let etag = list_etag(version, state.etag_epoch, &q);
    if etag_matches(&headers, &etag) {
        return not_modified(&etag);
    }

    // 关键字的小写形态只算一次：旧写法在每个节点上重新 `to_lowercase` 一遍
    // 用户输入的关键词（几千节点即几千次多余分配）。
    let needle = q.q.as_ref().map(|s| {
        let truncated: String = s.chars().take(256).collect();
        truncated.to_lowercase()
    });

    // 行数据用「引用 + 每节点算一次的派生字段」表示。旧实现把**每一个**节点先
    // 序列化成 `serde_json::Value`（约 50 个键）再排序，最后只取一页 50 条，
    // 其余全部丢弃；而且排序键要靠 `map.get("score")` 这类字符串查表反复解引用。
    // 更要命的是整段过程持有 store 锁，前端轮询期间测速回写会被堵住。
    //
    // WebUI 轮询同一页时（数据版本没变、查询参数没变）直接复用上次结果，
    // 省掉整库扫描、地区计算和排序。
    if let Some(cached) = state.list_cache.lock_ok().as_ref() {
        if cached.version == version && cached.query == q {
            return json_bytes_with_etag(cached.body.clone(), &etag);
        }
    }

    struct Row<'a> {
        sub_id: &'a str,
        sub_name: &'a str,
        p: &'a Proxy,
        /// `effective_region()`：实测出口优先，回退名字推断。筛选、关键词搜索与
        /// 输出列共用同一份，每个节点只算一次。命中静态地区码时借用，不分配。
        ///
        /// 只有按地区筛选或关键词搜索时才需要给全部节点算地区；默认按名字
        /// 排序时只有当前页几十行会展示地区，先留空、输出前再补算。
        region: Option<std::borrow::Cow<'a, str>>,
        /// 评分只在需要时算：默认按名字排序时，6513 个节点的评分全算一遍，
        /// 最后却只输出第一页 50 条；按 score 排序才需要全量评分。
        score: Option<f64>,
    }

    // 地区筛选和关键词搜索都要拿每个节点比一遍；其余排序键（名字、延迟、
    // 带宽、评分）完全不碰地区。
    let need_all_regions = q.region.is_some() || needle.is_some();

    let guard = state.store.lock_ok();

    // 关键词/地区筛选需要每个节点的派生字段；按 data_version 缓存一份，
    // 同一批数据上翻页、改关键词都不再重复识别地区和小写化。
    let index = need_all_regions.then(|| node_index_for(&state, version, &guard));

    let mut rows: Vec<Row> = Vec::new();

    for (sub_idx, sub) in guard.iter().enumerate() {
        for (proxy_idx, p) in sub.proxies.iter().enumerate() {
            if let Some(t) = &q.r#type {
                if p.type_.as_str() != t {
                    continue;
                }
            }

            let meta = index.as_ref().map(|index| &index.nodes[sub_idx][proxy_idx]);
            let region = meta.map(|meta| std::borrow::Cow::Borrowed(meta.region.as_str()));

            if let Some(r) = &q.region {
                // 与节点列表「地区」列一致：优先实测出口地区，回退名字猜测
                match region.as_deref() {
                    Some(region) if region.eq_ignore_ascii_case(r) => {}
                    _ => continue,
                }
            }

            if let Some(s) = &needle {
                // Quick keyword search across the most useful node fields:
                // name, server/host, region, and type. Case-insensitive.
                let matched = meta.is_some_and(|meta| {
                    meta.name_lower.contains(s)
                        || meta.server_lower.contains(s)
                        || meta.region_lower.contains(s)
                }) || p.type_.as_str().contains(s);

                if !matched {
                    continue;
                }
            }

            rows.push(Row {
                sub_id: &sub.id,
                sub_name: &sub.name,
                p,
                score: None,
                region,
            });
        }
    }

    // Global sort applied BEFORE pagination so the first page always reflects
    // the chosen order across ALL nodes — not just the current page's 50.
    // Availability dominates: a dead node (available === false) always sinks to
    // the bottom regardless of the chosen column (mirrors the old client-side
    // rule, now done server-side on the full dataset). Missing values (untested
    // latency / unmeasured bandwidth) sink to the bottom in BOTH directions:
    // `desc` only reverses the relative order of two present values, so
    // "latency ↓" never lifts an untested node above a measured one.
    let sort_key = q.sort.clone().unwrap_or_else(|| "name".to_string());
    let sort_desc = parse_desc(&q.desc);
    if sort_key == "score" {
        for row in &mut rows {
            row.score = Some(score_proxy(row.p));
        }
    }
    rows.sort_by(|a, b| {
        let ad = a.p.available == Some(false);
        let bd = b.p.available == Some(false);
        if ad != bd {
            return if ad {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Less
            };
        }
        match sort_key.as_str() {
            "score" => subhub_core::ops::cmp_opt_f64_missing_last(a.score, b.score, sort_desc),
            "speed" => subhub_core::ops::cmp_opt_f64_missing_last(
                a.p.download_speed_bps,
                b.p.download_speed_bps,
                sort_desc,
            ),
            "latency" => subhub_core::ops::cmp_opt_u64_missing_last(
                a.p.latency_ms,
                b.p.latency_ms,
                sort_desc,
            ),
            "tcplat" => subhub_core::ops::cmp_opt_u64_missing_last(
                a.p.tcp_latency_ms,
                b.p.tcp_latency_ms,
                sort_desc,
            ),
            "httplat" => subhub_core::ops::cmp_opt_u64_missing_last(
                a.p.http_latency_ms,
                b.p.http_latency_ms,
                sort_desc,
            ),
            _ => {
                let ord = a.p.name.cmp(&b.p.name);
                if sort_desc {
                    ord.reverse()
                } else {
                    ord
                }
            }
        }
    });

    let total = rows.len();

    let page = q.page.unwrap_or(1).max(1);

    let page_size = q.page_size.unwrap_or(50).clamp(1, 500);

    let (start, end) = page_bounds(total, page, page_size);

    // 只序列化真正返回的那一页。
    let mut items: Vec<serde_json::Value> = Vec::new();
    if start < total {
        for r in &rows[start..end] {
            let score = r.score.unwrap_or_else(|| score_proxy(r.p));
            // 默认排序时前面没算地区；这里只补当前页，避免整库白算。
            let region = match r.region.as_ref() {
                Some(region) => region.clone(),
                None => r.p.effective_region_code(),
            };
            items.push(proxy_json_item(
                r.p,
                r.sub_id,
                r.sub_name,
                region.as_ref(),
                score,
                true,
            ));
        }
    }

    let resp = ProxiesResp {
        total,

        page,

        page_size,

        items,
    };

    // 页面数据已经物化完，先放掉 store 锁，别让缓存写入阻塞测速回写。
    drop(guard);

    let body = match serde_json::to_vec(&resp) {
        Ok(body) => Bytes::from(body),
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("节点列表序列化失败: {error}"),
            )
                .into_response();
        }
    };

    *state.list_cache.lock_ok() = Some(ListCacheEntry {
        version,
        query: q.clone(),
        body: body.clone(),
    });

    json_bytes_with_etag(body, &etag)
}

/// Aggregated dashboard numbers for one snapshot of nodes.
#[derive(Default)]
pub(crate) struct DashboardStats {
    pub by_type: HashMap<String, usize>,
    pub by_region: HashMap<String, usize>,
    pub available: usize,
    pub unavailable: usize,
    pub untested: usize,
    pub avg_latency_ms: Option<u64>,
    pub best_latency_ms: Option<u64>,
    pub avg_bandwidth_bps: Option<f64>,
    pub best_bandwidth_bps: Option<f64>,
    pub avg_http_latency_ms: Option<u64>,
    pub best_http_latency_ms: Option<u64>,
}

/// Compute the dashboard aggregates.
///
/// Latency / HTTP-latency / bandwidth only consider nodes that are not known
/// dead (`available != Some(false)`), matching `SubscriptionHealth::recompute`.
/// Incremental refresh and backup import can leave a dead node carrying last
/// round's 10 ms; letting it participate makes "best latency" point at a node
/// the UI simultaneously shows as unavailable.
pub(crate) fn dashboard_stats(all: &[&Proxy]) -> DashboardStats {
    let mut s = DashboardStats::default();

    let mut lat_sum = 0u64;

    let mut lat_n = 0u64;

    let mut http_lat_sum = 0u64;

    let mut http_lat_n = 0u64;

    let mut bw_sum = 0f64;

    let mut bw_n = 0u64;

    for p in all {
        // HashMap<String, _> 可以按 &str 查找；只有首次遇到新键时才分配。
        let ty = p.type_.as_str();
        if let Some(n) = s.by_type.get_mut(ty) {
            *n += 1;
        } else {
            s.by_type.insert(ty.to_string(), 1);
        }

        // 与节点列表「地区」列保持一致：优先实测出口地区，回退名字猜测
        let region = p.effective_region_code();
        if let Some(n) = s.by_region.get_mut(region.as_ref()) {
            *n += 1;
        } else {
            s.by_region.insert(region.into_owned(), 1);
        }

        match p.available {
            Some(true) => s.available += 1,

            Some(false) => s.unavailable += 1,

            None => s.untested += 1,
        }

        if p.available == Some(false) {
            continue;
        }

        if let Some(ms) = p.latency_ms {
            lat_sum += ms;

            lat_n += 1;

            s.best_latency_ms = Some(s.best_latency_ms.map_or(ms, |b| b.min(ms)));
        }

        // HTTP 延迟统计：仅纳入经代理实测到 Google 204 的节点（http_latency_ms 有值）。
        if let Some(ms) = p.http_latency_ms {
            http_lat_sum += ms;

            http_lat_n += 1;

            s.best_http_latency_ms = Some(s.best_http_latency_ms.map_or(ms, |b| b.min(ms)));
        }

        // 带宽统计：仅纳入「已实测（真实引擎）或 TCP 估算」且有数值的节点。
        // NaN guard 避免个别脏数据污染聚合结果。
        if let Some(b) = p.download_speed_bps {
            if b.is_finite() && b > 0.0 {
                bw_sum += b;

                bw_n += 1;

                s.best_bandwidth_bps = Some(s.best_bandwidth_bps.map_or(b, |x| x.max(b)));
            }
        }
    }

    s.avg_latency_ms = lat_sum.checked_div(lat_n);

    // 除零时 checked_div 返回 None，等价于「无实测节点」。
    s.avg_http_latency_ms = http_lat_sum.checked_div(http_lat_n);

    s.avg_bandwidth_bps = if bw_n > 0 {
        Some(bw_sum / bw_n as f64)
    } else {
        None
    };

    s
}

pub(crate) fn record_trend(state: &AppState, resp: &DashboardResp) {
    let now = now_ms();

    let mut h = state.history.lock_ok();

    let recent = h.back().is_some_and(|p| now.saturating_sub(p.t) < 60_000);

    if !recent {
        h.push_back(TrendPoint {
            t: now,

            total: resp.total,

            available: resp.available,

            unavailable: resp.unavailable,

            untested: resp.untested,

            avg_latency_ms: resp.avg_latency_ms,

            best_latency_ms: resp.best_latency_ms,
        });

        while h.len() > 240 {
            h.pop_front();
        }
    }
}

pub(crate) async fn dashboard(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let version = state
        .data_version
        .load(std::sync::atomic::Ordering::Acquire);
    let etag = dashboard_etag(version, state.etag_epoch);

    // 仪表盘是 WebUI 轮询最频繁的接口。数据版本没变时直接复用上次汇总，
    // 避免对几千个节点重复去重、算地区分布和健康统计。
    let cached = state
        .dashboard_cache
        .lock_ok()
        .as_ref()
        .filter(|(cached_version, _)| *cached_version == version)
        .map(|(_, resp)| resp.clone());
    if etag_matches(&headers, &etag) {
        // 304 也要采样趋势；趋势是时间序列，不是响应体的副作用。
        if let Some(resp) = cached.as_ref() {
            record_trend(&state, resp);
        }
        return not_modified(&etag);
    }
    if let Some(resp) = cached {
        record_trend(&state, &resp);
        let body = match serde_json::to_vec(&resp) {
            Ok(body) => Bytes::from(body),
            Err(error) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("仪表盘序列化失败: {error}"),
                )
                    .into_response();
            }
        };
        return json_bytes_with_etag(body, &etag);
    }

    let guard = state.store.lock_ok();

    // 只读汇总走借用版，避免每次轮询深拷贝整库节点。
    let all = flatten_dedup_refs(&guard, None);
    let stats = dashboard_stats(&all);

    let per_sub = guard.iter().map(sub_to_summary).collect();

    let resp = DashboardResp {
        total: all.len(),

        by_type: stats.by_type,

        by_region: stats.by_region,

        subscriptions: guard.len(),

        available: stats.available,

        unavailable: stats.unavailable,

        untested: stats.untested,

        avg_latency_ms: stats.avg_latency_ms,

        best_latency_ms: stats.best_latency_ms,

        avg_bandwidth_bps: stats.avg_bandwidth_bps,

        best_bandwidth_bps: stats.best_bandwidth_bps,

        avg_http_latency_ms: stats.avg_http_latency_ms,

        best_http_latency_ms: stats.best_http_latency_ms,

        per_sub,
    };

    // 汇总结果已经拿到，先放掉 store 锁，别再让趋势记录阻塞测速回写。
    drop(guard);

    // record a rolling trend point — but throttle to at most once per 60s so
    // high-frequency dashboard polling doesn't pollute the trend timeline.
    // (Trend sampling is an event, not a per-render side effect.)
    record_trend(&state, &resp);

    *state.dashboard_cache.lock_ok() = Some((version, resp.clone()));

    let body = match serde_json::to_vec(&resp) {
        Ok(body) => Bytes::from(body),
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("仪表盘序列化失败: {error}"),
            )
                .into_response();
        }
    };
    json_bytes_with_etag(body, &etag)
}

/// Trend history (rolling window of dashboard snapshots).
pub(crate) async fn trends(State(state): State<AppState>) -> Json<Vec<TrendPoint>> {
    let h = state.history.lock_ok();

    Json(h.iter().cloned().collect())
}

#[cfg(test)]
mod tests {
    use super::{dashboard, dashboard_stats, list_proxies, page_bounds};
    use crate::api::ListQuery;
    use crate::{test_state, LockExt};
    use axum::extract::{Query, State};
    use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
    use subhub_core::{ProxyType, Subscription};

    async fn response_json(resp: axum::response::Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn node(name: &str, server: &str) -> subhub_core::Proxy {
        let mut p = subhub_core::Proxy::new(name.into(), ProxyType::Ss, server.into(), 8388);
        p.password = Some("pw".into());
        p.method = Some("aes-256-gcm".into());
        p
    }

    #[test]
    fn page_bounds_handles_zero_and_overflowing_page() {
        assert_eq!(page_bounds(10, 0, 3), (0, 3), "page=0 按第 1 页");
        assert_eq!(page_bounds(10, 4, 3), (9, 10), "最后一页夹到 total");
        assert_eq!(
            page_bounds(10, usize::MAX, 50),
            (10, 10),
            "超大 page 返回空页"
        );
        assert_eq!(page_bounds(10, 1, 0), (0, 1), "page_size 下限 1");
        assert_eq!(page_bounds(10, 1, 9999), (0, 10), "page_size 上限 500");
    }

    #[test]
    fn dashboard_stats_ignore_dead_nodes_for_latency_and_bandwidth() {
        let mut dead = node("dead", "1.1.1.1");
        dead.available = Some(false);
        dead.latency_ms = Some(10);
        dead.http_latency_ms = Some(10);
        dead.download_speed_bps = Some(999.0);
        dead.bandwidth_measured = true;

        let mut alive = node("alive", "2.2.2.2");
        alive.available = Some(true);
        alive.latency_ms = Some(120);
        alive.http_latency_ms = Some(200);
        alive.download_speed_bps = Some(5.0);
        alive.bandwidth_measured = true;

        let untested = node("untested", "3.3.3.3");

        let all = vec![&dead, &alive, &untested];
        let stats = dashboard_stats(&all);

        assert_eq!(stats.available, 1);
        assert_eq!(stats.unavailable, 1);
        assert_eq!(stats.untested, 1);
        assert_eq!(stats.best_latency_ms, Some(120), "死节点延迟不得参与最佳值");
        assert_eq!(stats.avg_latency_ms, Some(120));
        assert_eq!(stats.best_http_latency_ms, Some(200));
        assert_eq!(stats.best_bandwidth_bps, Some(5.0));
        assert_eq!(stats.avg_bandwidth_bps, Some(5.0));
    }

    #[tokio::test]
    async fn list_proxies_returns_scores_for_name_sort_and_score_sort() {
        let state = test_state();
        let mut fast = node("z-fast", "1.1.1.1");
        fast.available = Some(true);
        fast.latency_ms = Some(10);
        let mut slow = node("a-slow", "2.2.2.2");
        slow.available = Some(true);
        slow.latency_ms = Some(1000);
        let expected_fast = subhub_core::score_proxy(&fast);
        let expected_slow = subhub_core::score_proxy(&slow);
        {
            let mut store = state.store.lock_ok();
            store[0] = Subscription::new("s".into(), "pasted".into(), vec![fast, slow]);
        }
        let query = |sort: &str, desc: Option<&str>| ListQuery {
            r#type: None,
            region: None,
            q: None,
            page: Some(1),
            page_size: Some(50),
            sort: Some(sort.into()),
            desc: desc.map(str::to_string),
        };

        let by_name = response_json(
            list_proxies(
                State(state.clone()),
                Query(query("name", None)),
                HeaderMap::new(),
            )
            .await,
        )
        .await;
        assert_eq!(by_name["total"], 2);
        assert_eq!(by_name["items"][0]["name"], "a-slow");
        assert_eq!(by_name["items"][0]["score"].as_f64(), Some(expected_slow));
        assert_eq!(by_name["items"][1]["name"], "z-fast");
        assert_eq!(by_name["items"][1]["score"].as_f64(), Some(expected_fast));

        let by_score = response_json(
            list_proxies(
                State(state),
                Query(query("score", Some("1"))),
                HeaderMap::new(),
            )
            .await,
        )
        .await;
        assert_eq!(by_score["items"][0]["name"], "z-fast");
        assert_eq!(by_score["items"][0]["score"].as_f64(), Some(expected_fast));
        assert_eq!(by_score["items"][1]["name"], "a-slow");
        assert_eq!(by_score["items"][1]["score"].as_f64(), Some(expected_slow));
    }

    #[tokio::test]
    async fn list_proxies_fills_region_for_page_and_region_filter() {
        let state = test_state();
        {
            let mut store = state.store.lock_ok();
            store[0] = Subscription::new(
                "s".into(),
                "pasted".into(),
                vec![node("香港-01", "1.1.1.1"), node("美国-01", "2.2.2.2")],
            );
        }
        let query = |region: Option<&str>| ListQuery {
            r#type: None,
            region: region.map(str::to_string),
            q: None,
            page: Some(1),
            page_size: Some(50),
            sort: None,
            desc: None,
        };

        // 默认按名字排序：地区留到输出当前页时才补算，但结果必须完整。
        let all = response_json(
            list_proxies(State(state.clone()), Query(query(None)), HeaderMap::new()).await,
        )
        .await;
        assert_eq!(all["total"], 2);
        assert_eq!(all["items"][0]["name"], "美国-01");
        assert_eq!(all["items"][0]["region"], "US");
        assert_eq!(all["items"][1]["name"], "香港-01");
        assert_eq!(all["items"][1]["region"], "HK");

        // 地区筛选仍必须对全部节点生效。
        let hk = response_json(
            list_proxies(State(state), Query(query(Some("hk"))), HeaderMap::new()).await,
        )
        .await;
        assert_eq!(hk["total"], 1);
        assert_eq!(hk["items"][0]["name"], "香港-01");
        assert_eq!(hk["items"][0]["region"], "HK");
    }

    #[tokio::test]
    async fn node_index_rebuilds_after_data_version_bump() {
        let state = test_state();
        state.store.lock_ok()[0] =
            Subscription::new("s".into(), "pasted".into(), vec![node("alpha", "1.1.1.1")]);
        let query = || ListQuery {
            r#type: None,
            region: None,
            q: Some("beta".into()),
            page: Some(1),
            page_size: Some(50),
            sort: None,
            desc: None,
        };

        // First search builds the index at the initial data version.
        let before = response_json(
            list_proxies(State(state.clone()), Query(query()), HeaderMap::new()).await,
        )
        .await;
        assert_eq!(before["total"], 0);

        // Mutating the store without bumping the version would legitimately
        // serve the old snapshot; every write path calls persist_all, which
        // bumps it. The next search must then rebuild rather than stay empty.
        state.store.lock_ok()[0]
            .proxies
            .push(node("beta", "2.2.2.2"));
        crate::persist_all(&state).unwrap();

        let after =
            response_json(list_proxies(State(state), Query(query()), HeaderMap::new()).await).await;
        assert_eq!(after["total"], 1);
        assert_eq!(after["items"][0]["name"], "beta");
    }

    #[tokio::test]
    async fn list_and_dashboard_return_304_for_matching_etags() {
        let state = test_state();
        state.store.lock_ok()[0] =
            Subscription::new("s".into(), "pasted".into(), vec![node("etag", "1.1.1.1")]);
        let list_query = ListQuery {
            r#type: None,
            region: None,
            q: None,
            page: Some(1),
            page_size: Some(50),
            sort: None,
            desc: None,
        };

        let first = list_proxies(
            State(state.clone()),
            Query(list_query.clone()),
            HeaderMap::new(),
        )
        .await;
        assert_eq!(first.status(), StatusCode::OK);
        let list_etag = first
            .headers()
            .get(header::ETAG)
            .expect("list 200 must carry ETag")
            .to_str()
            .unwrap()
            .to_string();

        let mut conditional = HeaderMap::new();
        conditional.insert(
            header::IF_NONE_MATCH,
            HeaderValue::from_str(&format!("W/{list_etag}")).unwrap(),
        );
        let second = list_proxies(State(state.clone()), Query(list_query), conditional).await;
        assert_eq!(second.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(
            axum::body::to_bytes(second.into_body(), usize::MAX)
                .await
                .unwrap()
                .len(),
            0,
            "304 must not carry a body"
        );

        let first_dash = dashboard(State(state.clone()), HeaderMap::new()).await;
        assert_eq!(first_dash.status(), StatusCode::OK);
        let dash_etag = first_dash
            .headers()
            .get(header::ETAG)
            .expect("dashboard 200 must carry ETag")
            .to_str()
            .unwrap()
            .to_string();
        let mut conditional = HeaderMap::new();
        conditional.insert(
            header::IF_NONE_MATCH,
            HeaderValue::from_str(&dash_etag).unwrap(),
        );
        let second_dash = dashboard(State(state.clone()), conditional).await;
        assert_eq!(second_dash.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(
            axum::body::to_bytes(second_dash.into_body(), usize::MAX)
                .await
                .unwrap()
                .len(),
            0,
            "304 must not carry a body"
        );

        // 数据版本变化后旧 ETag 必须失效，不能继续返回 304。
        state.store.lock_ok()[0]
            .proxies
            .push(node("etag-2", "2.2.2.2"));
        crate::persist_all(&state).unwrap();
        let mut stale = HeaderMap::new();
        stale.insert(
            header::IF_NONE_MATCH,
            HeaderValue::from_str(&dash_etag).unwrap(),
        );
        let changed = dashboard(State(state.clone()), stale).await;
        assert_eq!(changed.status(), StatusCode::OK);
        let changed_etag = changed
            .headers()
            .get(header::ETAG)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert_ne!(changed_etag, dash_etag);

        // 模拟进程重启：数据版本还是同一个 0/1，但 ETag 盐必须换，
        // 否则客户端拿旧标签会收到没有正文的 304。
        let mut restarted = state;
        restarted.etag_epoch = restarted.etag_epoch.wrapping_add(1);
        let mut stale_after_restart = HeaderMap::new();
        stale_after_restart.insert(
            header::IF_NONE_MATCH,
            HeaderValue::from_str(&changed_etag).unwrap(),
        );
        let after_restart = dashboard(State(restarted), stale_after_restart).await;
        assert_eq!(after_restart.status(), StatusCode::OK);
        assert_ne!(
            after_restart
                .headers()
                .get(header::ETAG)
                .unwrap()
                .to_str()
                .unwrap(),
            changed_etag
        );
    }
}
