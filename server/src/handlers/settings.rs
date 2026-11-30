//! 应用设置的读取与写入（含导入 / 导出）。
//!
//! 设置分散存放在 `AppState` 的各独立锁中，关键项再由 `db::Db` 的 meta 表持久化。
use crate::LockExt;
use crate::*;
use axum::{
    extract::State,
    http::{header, HeaderValue, StatusCode},
    response::IntoResponse,
    Json,
};
fn validate_engine_bin(value: &str) -> Result<Option<String>, String> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    if value.starts_with(r"\\") || value.starts_with("//") {
        return Err("engine_bin 必须是本地可执行文件，不能是 UNC 路径".into());
    }
    let canonical = std::fs::canonicalize(value)
        .map_err(|_| "engine_bin 指向的文件不存在或不可访问".to_string())?;
    if canonical.to_string_lossy().starts_with(r"\\?\UNC\") {
        return Err("engine_bin 必须是本地可执行文件，不能是 UNC 路径".into());
    }
    let metadata =
        std::fs::metadata(&canonical).map_err(|_| "engine_bin 指向的文件不可访问".to_string())?;
    if !metadata.is_file() {
        return Err("engine_bin 必须是普通文件".into());
    }
    #[cfg(windows)]
    if !canonical
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
    {
        return Err("Windows 上 engine_bin 必须是 .exe 文件".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return Err("engine_bin 文件必须具有可执行权限".into());
        }
    }
    Ok(Some(canonical.to_string_lossy().to_string()))
}

/// Read global runtime settings.
/// 构造当前全局设置的响应。供 GET /api/settings、配置导出等复用。
pub(crate) fn build_settings_resp(state: &AppState) -> SettingsResp {
    SettingsResp {
        use_proxy: *state.use_proxy.lock_ok(),
        auto_refresh_sec: *state.auto_refresh_sec.lock_ok(),
        node_health_check_sec: *state.node_health_check_sec.lock_ok(),
        default_fetch_proxy: state.default_fetch_proxy.lock_ok().clone(),
        top_n: *state.top_n.lock_ok(),
        engine_bin: state.engine_bin.lock_ok().clone(),
        remove_after_fails: *state.remove_after_fails.lock_ok(),
        remove_sub_after_days: *state.remove_sub_after_days.lock_ok(),
        bind_addr: state.bind_addr.lock_ok().clone(),
        external_host: state.external_host.lock_ok().clone(),
        github_user: state.github_user.lock_ok().clone(),
        has_github_token: state
            .github_token
            .lock_ok()
            .as_ref()
            .map(|t| !t.trim().is_empty())
            .unwrap_or(false),
        lan_ip: state.lan_ip.clone(),
    }
}

pub(crate) async fn get_settings(State(state): State<AppState>) -> Json<SettingsResp> {
    Json(build_settings_resp(&state))
}

/// Patch global runtime settings atomically in SQLite before updating memory.
pub(crate) fn apply_settings(state: &AppState, req: SettingsReq) -> Result<SettingsResp, String> {
    let _persist_guard = state.persist_lock.lock_ok();
    let validated_engine_bin = req
        .engine_bin
        .as_deref()
        .map(validate_engine_bin)
        .transpose()?;
    let mut entries = Vec::new();
    if let Some(value) = req.use_proxy {
        entries.push(("use_proxy".into(), if value { "1" } else { "0" }.into()));
    }
    if let Some(seconds) = req.auto_refresh_sec {
        entries.push((
            "auto_refresh_sec".into(),
            clamp_schedule(seconds).to_string(),
        ));
    }
    if let Some(seconds) = req.node_health_check_sec {
        entries.push((
            "node_health_check_sec".into(),
            clamp_schedule(seconds).to_string(),
        ));
    }
    if let Some(proxy) = &req.default_fetch_proxy {
        entries.push(("default_fetch_proxy".into(), proxy.trim().to_string()));
    }
    if let Some(value) = req.top_n {
        entries.push(("top_n".into(), value.min(100_000).to_string()));
    }
    if let Some(engine) = &validated_engine_bin {
        entries.push((
            "engine_bin".into(),
            engine.as_deref().unwrap_or_default().into(),
        ));
    }
    if let Some(value) = req.remove_after_fails {
        entries.push(("remove_after_fails".into(), value.min(1000).to_string()));
    }
    if let Some(value) = req.remove_sub_after_days {
        entries.push(("remove_sub_after_days".into(), value.min(3650).to_string()));
    }
    if let Some(host) = &req.external_host {
        entries.push(("external_host".into(), host.trim().to_string()));
    }
    if let Some(bind) = &req.bind_addr {
        let bind = bind.trim();
        if !bind.is_empty() {
            entries.push(("bind_addr".into(), bind.to_string()));
        }
    }
    if let Some(user) = &req.github_user {
        entries.push(("github_user".into(), user.trim().to_string()));
    }
    if let Some(credential) = &req.github_token {
        entries.push(("github_token".into(), credential.trim().to_string()));
    }
    if let Some(db) = &state.db {
        db.meta_set_many(&entries)?;
    }

    if let Some(value) = req.use_proxy {
        *state.use_proxy.lock_ok() = value;
    }
    if let Some(seconds) = req.auto_refresh_sec {
        *state.auto_refresh_sec.lock_ok() = clamp_schedule(seconds);
    }
    if let Some(seconds) = req.node_health_check_sec {
        *state.node_health_check_sec.lock_ok() = clamp_schedule(seconds);
    }
    if let Some(proxy) = &req.default_fetch_proxy {
        let value = proxy.trim();
        *state.default_fetch_proxy.lock_ok() = (!value.is_empty()).then(|| value.to_string());
    }
    if let Some(value) = req.top_n {
        *state.top_n.lock_ok() = value.min(100_000);
    }
    if let Some(engine) = validated_engine_bin {
        *state.engine_bin.lock_ok() = engine;
    }
    if let Some(value) = req.remove_after_fails {
        *state.remove_after_fails.lock_ok() = value.min(1000);
    }
    if let Some(value) = req.remove_sub_after_days {
        *state.remove_sub_after_days.lock_ok() = value.min(3650);
    }
    if let Some(host) = &req.external_host {
        let value = host.trim();
        *state.external_host.lock_ok() = (!value.is_empty()).then(|| value.to_string());
    }
    if let Some(bind) = &req.bind_addr {
        let value = bind.trim();
        if !value.is_empty() {
            *state.bind_addr.lock_ok() = value.to_string();
        }
    }
    if let Some(user) = &req.github_user {
        let value = user.trim();
        *state.github_user.lock_ok() = (!value.is_empty()).then(|| value.to_string());
    }
    if let Some(credential) = &req.github_token {
        let value = credential.trim();
        *state.github_token.lock_ok() = (!value.is_empty()).then(|| value.to_string());
    }
    Ok(build_settings_resp(state))
}

/// Patch global runtime settings (persisted to the SQLite `meta` table).
pub(crate) async fn set_settings(
    State(state): State<AppState>,
    Json(req): Json<SettingsReq>,
) -> Result<Json<SettingsResp>, (StatusCode, String)> {
    apply_settings(&state, req)
        .map(Json)
        .map_err(|error| (StatusCode::BAD_REQUEST, error))
}

/// GET /api/settings/export — 导出完整配置为 JSON 文件（供备份 / 迁移到另一台机器）。
/// 出于安全，响应不包含 GitHub token 明文（与 get_settings 一致，只回传「是否已配置」）。
pub(crate) async fn export_settings(State(state): State<AppState>) -> impl IntoResponse {
    let resp = build_settings_resp(&state);
    let body = serde_json::to_string_pretty(&resp).unwrap_or_default();
    (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            ),
            (
                header::CONTENT_DISPOSITION,
                HeaderValue::from_static("attachment; filename=\"subhub-settings.json\""),
            ),
        ],
        body,
    )
}

/// POST /api/settings/import — 从导出文件恢复配置（部分更新：只应用提供的字段，
/// 未提供的字段保持原值）。接受与 set_settings 相同的请求体。安全提示：导入文件里
/// 若含 github_token 会被写入；请仅供可信环境使用。
pub(crate) async fn import_settings(
    State(state): State<AppState>,
    Json(req): Json<SettingsReq>,
) -> Result<Json<SettingsResp>, (StatusCode, String)> {
    apply_settings(&state, req)
        .map(Json)
        .map_err(|error| (StatusCode::BAD_REQUEST, error))
}

#[cfg(test)]
mod tests {
    use super::validate_engine_bin;

    #[test]
    fn engine_bin_rejects_unc_and_directories() {
        assert!(validate_engine_bin(r"\\server\share\engine.exe").is_err());
        assert!(validate_engine_bin(&std::env::temp_dir().to_string_lossy()).is_err());
    }

    #[test]
    fn engine_bin_accepts_current_executable() {
        let executable = std::env::current_exe().unwrap();
        let validated = validate_engine_bin(&executable.to_string_lossy()).unwrap();
        assert!(validated.is_some());
    }
}
