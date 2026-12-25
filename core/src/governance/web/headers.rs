use super::*;
use axum::http::{HeaderMap, HeaderName};

pub(super) fn clean(headers: &mut HeaderMap, request: bool, ws: bool) {
    let extra: Vec<HeaderName> = headers
        .get_all("connection")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|v| v.trim().parse().ok())
        .collect();
    for key in extra {
        headers.remove(key);
    }
    for key in [
        "connection",
        "keep-alive",
        "proxy-connection",
        "proxy-authorization",
        "proxy-authenticate",
        "upgrade",
        "te",
        "trailer",
        "transfer-encoding",
        "forwarded",
        "authorization",
        "x-real-ip",
        "x-original-url",
        "x-rewrite-url",
        "x-http-method-override",
        "x-accel-redirect",
        "x-accel-buffering",
        "clear-site-data",
        "alt-svc",
        "refresh",
        "service-worker-allowed",
        "x-middleware-subrequest",
    ] {
        headers.remove(key);
    }
    let reserved: Vec<_> = headers
        .keys()
        .filter(|name| {
            ["x-forwarded-", "x-rootcx-", "x-goverun-"]
                .iter()
                .any(|prefix| name.as_str().starts_with(prefix))
        })
        .cloned()
        .collect();
    for name in reserved {
        headers.remove(name);
    }
    if ws {
        headers.insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
        headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
    }
    if request {
        headers.remove(header::COOKIE);
        headers.remove(header::SET_COOKIE);
    } else {
        let cookies = headers
            .get_all(header::SET_COOKIE)
            .iter()
            .filter(|val| {
                val.to_str().is_ok_and(|s| {
                    let mut pieces = s.split(';');
                    let name = pieces
                        .next()
                        .unwrap_or("")
                        .split('=')
                        .next()
                        .unwrap_or("")
                        .trim();
                    !reserved_cookie(name)
                        && !pieces.any(|v| {
                            v.split('=')
                                .next()
                                .unwrap_or("")
                                .trim()
                                .eq_ignore_ascii_case("domain")
                        })
                })
            })
            .cloned()
            .collect::<Vec<_>>();
        headers.remove(header::SET_COOKIE);
        for c in cookies {
            headers.append(header::SET_COOKIE, c);
        }
    }
}

fn reserved_cookie(name: &str) -> bool {
    name.eq_ignore_ascii_case("__Host-goverun") || name.eq_ignore_ascii_case("goverun")
}

pub(super) fn cookies(
    headers: &HeaderMap,
    secure: bool,
) -> Result<([u8; 32], Option<HeaderValue>), StatusCode> {
    let mut secret = None;
    let mut app = Vec::new();
    for h in headers.get_all(header::COOKIE) {
        for piece in h.to_str().map_err(|_| StatusCode::BAD_REQUEST)?.split(';') {
            let Some((name, value)) = piece.trim().split_once('=') else {
                continue;
            };
            if reserved_cookie(name.trim()) {
                if name == if secure { "__Host-goverun" } else { "goverun" } {
                    if secret.is_some() || !secure_tokens::is_well_formed(value) {
                        return Err(StatusCode::UNAUTHORIZED);
                    }
                    secret = Some(secure_tokens::hash(value));
                }
            } else {
                app.push(piece.trim());
            }
        }
    }
    let cookie = if app.is_empty() {
        None
    } else {
        Some(HeaderValue::from_str(&app.join("; ")).map_err(|_| StatusCode::BAD_REQUEST)?)
    };
    Ok((secret.ok_or(StatusCode::UNAUTHORIZED)?, cookie))
}

pub(super) fn validate(req: &Request, origin: &str) -> Result<bool, StatusCode> {
    let h = req.headers();
    let ws = h.get(header::UPGRADE).is_some();
    let same = h.get(header::ORIGIN).is_some_and(|v| v == origin);
    if h.get_all(header::ORIGIN).iter().count() > 1
        || (h.contains_key(header::ORIGIN) || ws || !req.method().is_safe()) && !same
    {
        return Err(StatusCode::FORBIDDEN);
    }
    if h.get("sec-fetch-site")
        .is_some_and(|v| v != "none" && v != "same-origin")
        && h.get("sec-fetch-mode").is_none_or(|v| v != "navigate")
    {
        return Err(StatusCode::FORBIDDEN);
    }
    if !matches!(
        *req.method(),
        Method::GET
            | Method::HEAD
            | Method::POST
            | Method::PUT
            | Method::DELETE
            | Method::PATCH
            | Method::OPTIONS
    ) {
        return Err(StatusCode::METHOD_NOT_ALLOWED);
    }
    if ws
        && (req.method() != Method::GET
            || !h[header::UPGRADE]
                .as_bytes()
                .eq_ignore_ascii_case(b"websocket")
            || h.get("sec-websocket-version").is_none_or(|v| v != "13")
            || !h.contains_key("sec-websocket-key")
            || !h
                .get_all(header::CONNECTION)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .flat_map(|v| v.split(','))
                .any(|v| v.trim().eq_ignore_ascii_case("upgrade")))
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(ws)
}

pub(super) fn response(headers: &mut HeaderMap, trace: Uuid, proxied: bool) {
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    // With no-referrer browsers send Origin: null on native form POSTs.
    // Keep the origin check intact and never send a referrer to another site.
    let referrer = if proxied && !headers.contains_key("referrer-policy") {
        "same-origin"
    } else {
        "no-referrer"
    };
    headers.insert("referrer-policy", HeaderValue::from_static(referrer));
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        "x-goverun-trace",
        HeaderValue::from_str(&trace.to_string()).unwrap(),
    );
    headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
    headers.append(
        "content-security-policy",
        HeaderValue::from_static("frame-ancestors 'none'"),
    );
}
