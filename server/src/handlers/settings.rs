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
    // `std::fs::canonicalize` on Windows returns a verbatim path
    // (`\\?\C:\...`). That path must round-trip through GET/POST settings and
    // config import, so accept the prefix again instead of rejecting it as UNC.
    #[cfg(windows)]
    let value = {
        if value.len() >= 8 && value[..8].eq_ignore_ascii_case(r"\\?\UNC\") {
            return Err("engine_bin 必须是本地可执行文件，不能是 UNC 路径".into());
        }
        value.strip_prefix(r"\\?\").unwrap_or(value)
    };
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
    let canonical = canonical.to_string_lossy();
    // Persist the user-facing path, not the verbatim `\\?\` form: it is what
    // the settings dialog shows and what the next round-trip validates.
    #[cfg(windows)]
    let canonical = canonical.strip_prefix(r"\\?\").unwrap_or(&canonical);
    Ok(Some(canonical.to_string()))
}

/// Validate the listening address. It must be an IP literal (IPv4 or IPv6)
/// **without** a port: the port comes from `SUBHUB_PORT` / the default 3005.
/// Empty input means "leave unchanged".
///
/// Rejecting `localhost` / `127.0.0.1:3005` here is deliberate: those used to
/// be persisted happily and then made `run_server` fall back to 0.0.0.0 at the
/// next restart — a silent privacy downgrade.
fn validate_bind_addr(value: &str) -> Result<Option<String>, String> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    if value.parse::<std::net::IpAddr>().is_err() {
        return Err(
            "bind_addr 必须是 IP 字面量（如 0.0.0.0 / 127.0.0.1 / ::1），不能带端口或协议前缀"
                .into(),
        );
    }
    Ok(Some(value.to_string()))
}

/// Validate the "external host" used when building the shareable `/sub` URL.
/// Accepts `host`, `host:port`, or a bracketed IPv6 literal; rejects scheme,
/// path, query, userinfo and whitespace so the generated URL can't become
/// `http://http://host:3005:3005/sub`.
fn validate_external_host(value: &str) -> Result<Option<String>, String> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    if value.contains("://")
        || value.contains('/')
        || value.contains('?')
        || value.contains('#')
        || value.contains('@')
        || value.chars().any(char::is_whitespace)
    {
        return Err("external_host 只填主机名或 IP（可带端口），不要带 http://、路径或参数".into());
    }
    let parsed = reqwest::Url::parse(&format!("http://{value}"))
        .map_err(|_| "external_host 格式无效（示例：192.168.1.5 或 nas.example.com:3005）")?;
    if parsed.host().is_none() || parsed.path() != "/" {
        return Err("external_host 格式无效（示例：192.168.1.5 或 nas.example.com:3005）".into());
    }
    Ok(Some(value.to_string()))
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
    let validated_bind_addr = req
        .bind_addr
        .as_deref()
        .map(validate_bind_addr)
        .transpose()?;
    let validated_external_host = req
        .external_host
        .as_deref()
        .map(validate_external_host)
        .transpose()?;
    let mut entries = Vec::new();
    if let Some(value) = req.use_proxy {
        if *state.use_proxy.lock_ok() != value {
            entries.push(("use_proxy".into(), if value { "1" } else { "0" }.into()));
        }
    }
    if let Some(seconds) = req.auto_refresh_sec {
        let next = clamp_schedule(seconds);
        if *state.auto_refresh_sec.lock_ok() != next {
            entries.push(("auto_refresh_sec".into(), next.to_string()));
        }
    }
    if let Some(seconds) = req.node_health_check_sec {
        let next = clamp_schedule(seconds);
        if *state.node_health_check_sec.lock_ok() != next {
            entries.push(("node_health_check_sec".into(), next.to_string()));
        }
    }
    if let Some(proxy) = &req.default_fetch_proxy {
        let value = proxy.trim();
        let next = (!value.is_empty()).then(|| value.to_string());
        if state.default_fetch_proxy.lock_ok().as_deref() != next.as_deref() {
            entries.push(("default_fetch_proxy".into(), value.to_string()));
        }
    }
    if let Some(value) = req.top_n {
        let next = value.min(100_000);
        if *state.top_n.lock_ok() != next {
            entries.push(("top_n".into(), next.to_string()));
        }
    }
    if let Some(engine) = &validated_engine_bin {
        if state.engine_bin.lock_ok().as_deref() != engine.as_deref() {
            entries.push((
                "engine_bin".into(),
                engine.as_deref().unwrap_or_default().into(),
            ));
        }
    }
    if let Some(value) = req.remove_after_fails {
        let next = value.min(1000);
        if *state.remove_after_fails.lock_ok() != next {
            entries.push(("remove_after_fails".into(), next.to_string()));
        }
    }
    if let Some(value) = req.remove_sub_after_days {
        let next = value.min(3650);
        if *state.remove_sub_after_days.lock_ok() != next {
            entries.push(("remove_sub_after_days".into(), next.to_string()));
        }
    }
    if let Some(host) = &validated_external_host {
        if state.external_host.lock_ok().as_deref() != host.as_deref() {
            entries.push((
                "external_host".into(),
                host.as_deref().unwrap_or_default().into(),
            ));
        }
    }
    if let Some(Some(bind)) = &validated_bind_addr {
        if state.bind_addr.lock_ok().as_str() != bind.as_str() {
            entries.push(("bind_addr".into(), bind.clone()));
        }
    }
    if let Some(user) = &req.github_user {
        let value = user.trim();
        let next = (!value.is_empty()).then(|| value.to_string());
        if state.github_user.lock_ok().as_deref() != next.as_deref() {
            entries.push(("github_user".into(), value.to_string()));
        }
    }
    if let Some(credential) = &req.github_token {
        let value = credential.trim();
        let next = (!value.is_empty()).then(|| value.to_string());
        if state.github_token.lock_ok().as_deref() != next.as_deref() {
            entries.push(("github_token".into(), value.to_string()));
        }
    }
    if !entries.is_empty() {
        if let Some(db) = &state.db {
            db.meta_set_many(&entries)?;
        }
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
    if let Some(host) = &validated_external_host {
        *state.external_host.lock_ok() = host.clone();
    }
    if let Some(Some(bind)) = &validated_bind_addr {
        *state.bind_addr.lock_ok() = bind.clone();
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
    use super::{validate_bind_addr, validate_engine_bin, validate_external_host};

    #[test]
    fn engine_bin_rejects_unc_and_directories() {
        assert!(validate_engine_bin(r"\\server\share\engine.exe").is_err());
        assert!(validate_engine_bin(&std::env::temp_dir().to_string_lossy()).is_err());
    }

    #[test]
    fn engine_bin_accepts_current_executable() {
        let executable = std::env::current_exe().unwrap();
        let validated = validate_engine_bin(&executable.to_string_lossy())
            .unwrap()
            .unwrap();
        // The canonicalized path is persisted and shown in the settings dialog;
        // it must not keep the Windows verbatim prefix, otherwise the next
        // GET -> POST round-trip is rejected as a UNC path.
        assert!(!validated.starts_with(r"\\?\"));
        assert!(validate_engine_bin(&validated).unwrap().is_some());
    }

    #[test]
    fn bind_addr_accepts_ip_literals_only() {
        assert_eq!(
            validate_bind_addr(" 127.0.0.1 ").unwrap(),
            Some("127.0.0.1".into())
        );
        assert_eq!(validate_bind_addr("::1").unwrap(), Some("::1".into()));
        assert_eq!(
            validate_bind_addr("0.0.0.0").unwrap(),
            Some("0.0.0.0".into())
        );
        assert_eq!(validate_bind_addr("   ").unwrap(), None, "空 = 保持原值");
        assert!(validate_bind_addr("localhost").is_err());
        assert!(validate_bind_addr("127.0.0.1:3005").is_err());
        assert!(validate_bind_addr("http://127.0.0.1").is_err());
    }

    #[test]
    fn external_host_rejects_scheme_path_and_userinfo() {
        assert_eq!(
            validate_external_host("192.168.1.5").unwrap(),
            Some("192.168.1.5".into())
        );
        assert_eq!(
            validate_external_host("nas.example.com:3005").unwrap(),
            Some("nas.example.com:3005".into())
        );
        assert_eq!(validate_external_host("  ").unwrap(), None);
        assert!(validate_external_host("http://192.168.1.5").is_err());
        assert!(validate_external_host("192.168.1.5/sub").is_err());
        assert!(validate_external_host("user@host").is_err());
        assert!(validate_external_host("host name").is_err());
        assert!(validate_external_host("host:99999").is_err());
    }
}
