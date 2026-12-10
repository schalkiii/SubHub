pub mod detect;
pub mod maintenance;
pub mod nodes;
pub mod settings;
pub mod speedtest;
pub mod subscription;

use axum::{
    body::Bytes,
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};

/// 条件 GET 的统一比较：接受精确标签、`W/` 弱标签和 `*`，并允许
/// `If-None-Match` 里用逗号并列多个候选。返回 304 时正文必须为空，
/// 只回传 ETag，让浏览器/客户端继续用自己的缓存。
pub(crate) fn etag_matches(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value.split(',').any(|part| {
                let part = part.trim();
                part == "*" || part.strip_prefix("W/").unwrap_or(part) == etag
            })
        })
}

pub(crate) fn not_modified(etag: &str) -> Response {
    (
        StatusCode::NOT_MODIFIED,
        [(header::ETAG, HeaderValue::from_str(etag).unwrap())],
    )
        .into_response()
}

pub(crate) fn json_bytes_with_etag(body: Bytes, etag: &str) -> Response {
    (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            ),
            (header::ETAG, HeaderValue::from_str(etag).unwrap()),
        ],
        body,
    )
        .into_response()
}
