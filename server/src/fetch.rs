//! Remote subscription fetching and traffic-usage parsing.
//!
//! Pure move from `lib.rs` (R4-14 step 1); behaviour is unchanged.
// ---- subscription traffic usage ----
/// (upload, download, total, expire) — traffic usage parsed from a
/// subscription's info block and/or its `Subscription-Userinfo` response header.
pub(crate) type UsageTuple = (Option<u64>, Option<u64>, Option<u64>, Option<u64>);

/// Parse a `Subscription-Userinfo` response header of the form
/// `upload=0; download=0; total=0; expire=0` (bytes / epoch seconds) into the
/// four usage fields. The header (when present) is the authoritative source;
/// the clash info block from the body is the fallback.
pub(crate) fn parse_userinfo_header(h: &str) -> UsageTuple {
    let mut up = None;
    let mut dl = None;
    let mut tot = None;
    let mut exp = None;
    for kv in h.split(';') {
        if let Some((k, v)) = kv.trim().split_once('=') {
            let val = v.trim().parse::<u64>().ok();
            match k.trim().to_ascii_lowercase().as_str() {
                "upload" => up = val,
                "download" => dl = val,
                "total" => tot = val,
                "expire" => exp = val.map(subhub_core::normalize_epoch),
                _ => {}
            }
        }
    }
    (up, dl, tot, exp)
}

/// Combine the response header (authoritative) with the clash info block
/// parsed from the response body. Returns (upload, download, total, expire).
pub(crate) fn usage_from_sources(userinfo: &Option<String>, body: &str) -> UsageTuple {
    let mut u = subhub_core::extract_subscription_usage(body);
    if let Some(h) = userinfo {
        let (hu, hd, ht, he) = parse_userinfo_header(h);
        if hu.is_some() {
            u.upload = hu;
        }
        if hd.is_some() {
            u.download = hd;
        }
        if ht.is_some() {
            u.total = ht;
        }
        if he.is_some() {
            u.expire = he;
        }
    }
    (u.upload, u.download, u.total, u.expire)
}

/// fetch a remote subscription (supports `http` / `https` / `socks5`). Returns
/// an error string if the proxy URL is invalid so the caller can record it as
/// the subscription's `last_error`.
/// When no proxy is requested we call `.no_proxy()` so the request connects
/// directly and never silently falls back to a system `HTTP(S)_PROXY` env var.
/// This makes the global "use proxy" switch authoritative: off = truly direct.
pub(crate) fn client_with_proxy(proxy: Option<&str>) -> Result<reqwest::Client, String> {
    client_with_proxy_policy(proxy, reqwest::redirect::Policy::limited(5))
}

pub(crate) fn client_with_proxy_policy(
    proxy: Option<&str>,
    redirect: reqwest::redirect::Policy,
) -> Result<reqwest::Client, String> {
    let mut b = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .redirect(redirect)

        .user_agent(

            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36",

        );

    match proxy {
        Some(p) => {
            let p = p.trim();

            if p.is_empty() {
                b = b.no_proxy();
            } else {
                b = b.proxy(
                    reqwest::Proxy::all(p)
                        .map_err(|e| format!("代理地址无效 {}: {e}", redact_url(p)))?,
                );
            }
        }

        None => {
            b = b.no_proxy();
        }
    }

    b.build().map_err(|e| format!("创建请求客户端失败: {e}"))
}

/// Maximum bytes we'll buffer from a remote subscription response. A hostile or
/// misconfigured URL can return an enormous body; `DefaultBodyLimit` only caps
/// *request* bodies, so we must cap the *response* ourselves to avoid an
/// easy memory-exhaustion DoS.
const MAX_SUB_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;

/// Fetch a subscription URL and return `(body_text, subscription-userinfo
/// header)`, rejecting responses that exceed `MAX_SUB_RESPONSE_BYTES`.
/// Prefers a `Content-Length` pre-check, then falls back to a post-read
/// length guard for chunked bodies.
pub(crate) async fn fetch_subscription_text(
    client: &reqwest::Client,
    url: &str,
) -> Result<(String, Option<String>), String> {
    // Scheme allow-list: subscription sources must be plain http/https. A
    // `file://`, `ftp://` or other exotic scheme in a user-supplied URL is
    // either a typo or an SSRF/local-file-read attempt — reject it up front
    // with a clear message instead of letting reqwest produce an opaque
    // builder error (or, worse, a future reqwest feature actually fetch it).
    let lower = url.trim().to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(format!(
            "不支持的订阅 URL 协议（仅支持 http/https）: {}",
            redact_url(url)
        ));
    }
    let mut resp = client
        .get(url)
        .send()
        .await
        // reqwest's Display includes the full request URL (with subscription
        // token/query). Strip it before the error is stored in `last_error` and
        // rendered in the UI.
        .map_err(|e| format!("fetch failed: {}", e.without_url()))?;
    let userinfo = resp
        .headers()
        .get("subscription-userinfo")
        .or_else(|| resp.headers().get("Subscription-Userinfo"))
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    if let Some(cl) = resp.content_length() {
        if cl > MAX_SUB_RESPONSE_BYTES {
            return Err(format!(
                "订阅响应过大 ({}B > {}B)",
                cl, MAX_SUB_RESPONSE_BYTES
            ));
        }
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("read body failed: {}", e.without_url()))?
    {
        if bytes.len() as u64 + chunk.len() as u64 > MAX_SUB_RESPONSE_BYTES {
            return Err(format!("订阅响应过大 (超过 {}B)", MAX_SUB_RESPONSE_BYTES));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok((String::from_utf8_lossy(&bytes).into_owned(), userinfo))
}

/// Strip userinfo (`user:pass@`) and the query string (`?...`) from a URL so it
/// can be logged or shown without leaking subscription auth tokens.
pub(crate) fn redact_url(url: &str) -> String {
    let without_query = match url.split_once('?') {
        Some((head, _)) => head,
        None => url,
    };
    if without_query.contains('@') {
        if let Some(scheme_end) = without_query.find("://") {
            let (scheme, rest) = without_query.split_at(scheme_end + 3);
            // Keep everything after the first '@' *inside `rest`*. The old
            // code indexed `rest` with an offset computed on `without_query`
            // (`at + 1`), which is out of range whenever the scheme prefix is
            // longer than the userinfo — e.g. "https://a@b" → rest="a@b"
            // (len 3) but at=9 → `rest[10..]` panics, poisoning the store
            // mutex and killing every subsequent request. `split_once` is
            // offset-free and cannot panic.
            let host_and_path = match rest.split_once('@') {
                Some((_userinfo, host)) => host,
                None => rest, // '@' was in the scheme part only (malformed URL)
            };
            return format!("{}{}", scheme, host_and_path);
        }
    }
    without_query.to_string()
}
