//! 流媒体解锁检测：逐个节点拉起引擎，探测各流媒体服务的解锁状态与解锁地区。
use crate::*;
use crate::{apply_mode, engine_bin_of, flatten_dedup, now_ms, LockExt};
use axum::{extract::State, http::StatusCode, Json};
use subhub_core::{Proxy, ProxyUnlock};
pub(crate) async fn unlock_detect(
    State(state): State<AppState>,

    Json(req): Json<SpeedTestReq>,
) -> Result<Json<Vec<serde_json::Value>>, (StatusCode, String)> {
    // 解锁检测同样拉起引擎并写回节点；与手动/定时测速共用一把锁，避免两轮
    // 引擎探测互相抢占进程配额，也避免 `last_tested_at` 被并发覆盖。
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
    let unlocks: Vec<ProxyUnlock> = if let Some(bin) = engine_bin {
        engine::detect_unlock(&proxies, &bin, timeout_ms, proxies.len()).await
    } else {
        vec![ProxyUnlock::default(); proxies.len()]
    };

    let now = now_ms();

    // Index results by fingerprint once (O(N)) instead of a linear `.find()`

    // per stored proxy (was O(N²)).

    let unlock_by_fp: std::collections::HashMap<String, ProxyUnlock> = proxies
        .iter()
        .zip(unlocks.iter())
        .map(|(p, u)| (p.fingerprint(), u.clone()))
        .collect();

    if ran_engine {
        let mut updated_any = false;
        {
            let mut guard = state.store.lock_ok();

            for sub in guard.iter_mut() {
                for p in sub.proxies.iter_mut() {
                    if let Some(u) = unlock_by_fp.get(&p.fingerprint()) {
                        // 空的 services 只代表「这一轮没探测出结果」（引擎启动失败 /
                        // 整批取消），不是「所有服务都不可用」。此时保留旧结论，
                        // 避免一次瞬时故障把用户之前测好的解锁矩阵清成「—」。
                        if has_unlock_results(u) {
                            p.unlock = Some(u.clone());
                            p.last_tested_at = Some(now);
                            updated_any = true;
                        }
                    }
                }
            }
        }

        if updated_any {
            persist_or_500(&state)?;
        }
    }

    Ok(Json(
        proxies
            .iter()
            .zip(unlocks.iter())
            .map(|(p, u)| {
                // 响应与落库口径保持一致：本轮没结果时回显旧值，而不是「—」。
                let effective = picked_unlock(p.unlock.as_ref(), u);
                serde_json::json!({

                    "name": p.name,

                    "server": p.server,

                    "unlock": effective.summary(),

                })
            })
            .collect(),
    ))
}

/// 这一轮是否真的产出了解锁结果。空的 `services` 只代表引擎没跑成，
/// 不能覆盖用户之前测好的矩阵。
fn has_unlock_results(u: &ProxyUnlock) -> bool {
    !u.services.is_empty()
}

/// 本轮有结果用本轮，否则回退到旧值（同样没旧值时返回空默认）。
fn picked_unlock<'a>(previous: Option<&'a ProxyUnlock>, fresh: &'a ProxyUnlock) -> &'a ProxyUnlock {
    if has_unlock_results(fresh) {
        fresh
    } else {
        previous.unwrap_or(fresh)
    }
}

#[cfg(test)]
mod tests {
    use super::{has_unlock_results, picked_unlock};
    use subhub_core::model::UnlockResult;
    use subhub_core::ProxyUnlock;

    fn blocked() -> ProxyUnlock {
        let mut u = ProxyUnlock::default();
        u.services.insert(
            "netflix".into(),
            UnlockResult {
                status: "blocked".into(),
                region: None,
            },
        );
        u
    }

    #[test]
    fn empty_unlock_keeps_previous_matrix() {
        let previous = blocked();
        let empty = ProxyUnlock::default();
        assert!(!has_unlock_results(&empty));
        assert!(std::ptr::eq(
            picked_unlock(Some(&previous), &empty),
            &previous
        ));
        assert!(std::ptr::eq(picked_unlock(None, &empty), &empty));
    }

    #[test]
    fn fresh_unlock_wins_when_it_has_results() {
        let previous = ProxyUnlock::default();
        let fresh = blocked();
        assert!(has_unlock_results(&fresh));
        assert!(std::ptr::eq(picked_unlock(Some(&previous), &fresh), &fresh));
    }
}
