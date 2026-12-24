use super::*;
use axum::http::HeaderMap;

#[test]
fn proxied_forms_keep_their_own_origin_and_private_pages_hide_referrers() {
    for (proxied, original, expected) in [
        (true, None, "same-origin"),
        (true, Some("no-referrer"), "no-referrer"),
        (true, Some("unsafe-url"), "no-referrer"),
        (false, None, "no-referrer"),
        (false, Some("same-origin"), "no-referrer"),
    ] {
        let mut headers = HeaderMap::new();
        if let Some(policy) = original {
            headers.insert("referrer-policy", HeaderValue::from_static(policy));
        }
        headers::response(&mut headers, Uuid::nil(), proxied);
        assert_eq!(headers["referrer-policy"], expected);
        assert_eq!(headers.get_all("referrer-policy").iter().count(), 1);
        assert_eq!(headers[header::CACHE_CONTROL], "private, no-store");
    }
}

#[test]
fn route_is_a_single_registered_label_under_the_configured_domain() {
    let c = Config {
        domain: "apps.test".into(),
        secure: true,
    };
    for host in [
        "apps.test",
        "app.other.test",
        "app.apps.test:8080",
        "a.b.apps.test",
        "1.apps.test",
        "a.apps.test.example",
    ] {
        let r = Request::builder()
            .header("host", host)
            .body(Body::empty())
            .unwrap();
        assert_eq!(c.app(&r), None);
    }
    let r = Request::builder()
        .header("host", "my-app.apps.test")
        .body(Body::empty())
        .unwrap();
    assert_eq!(c.app(&r).as_deref(), Some("my_app"));
    assert_eq!(c.origin("my_app"), "https://my-app.apps.test");
}

#[test]
fn identity_is_not_forwarded_from_the_client() {
    let mut h = HeaderMap::new();
    for key in [
        "x-goverun-user",
        "x-goverun-email",
        "authorization",
        "forwarded",
        "x-forwarded-host",
        "x-rootcx-ticket",
        "cookie",
        "x-secret",
    ] {
        h.insert(key, HeaderValue::from_static("value"));
    }
    h.insert(
        "connection",
        HeaderValue::from_static("x-secret, keep-alive"),
    );
    headers::clean(&mut h, true, false);
    assert!(h.is_empty());
}

#[test]
fn ambiguous_sessions_and_cross_origin_writes_are_denied() {
    let mut h = HeaderMap::new();
    for _ in 0..2 {
        h.append(
            "cookie",
            format!("__Host-goverun={}", secure_tokens::generate())
                .parse()
                .unwrap(),
        );
    }
    assert!(headers::cookies(&h, true).is_err());
    let origin = "https://a.apps.test";
    for candidate in [
        "null",
        "https://b.apps.test",
        "https://a.apps.test.attacker",
    ] {
        let r = Request::builder()
            .method("POST")
            .header("origin", candidate)
            .body(Body::empty())
            .unwrap();
        assert_eq!(headers::validate(&r, origin), Err(StatusCode::FORBIDDEN));
    }
}

#[test]
fn app_can_only_set_its_own_host_cookies() {
    let mut h = HeaderMap::new();
    for cookie in [
        "__Host-goverun=poison",
        "goverun=poison",
        "id=1; DoMaIn =apps.test",
        "theme=dark; Path=/",
    ] {
        h.append(header::SET_COOKIE, HeaderValue::from_static(cookie));
    }
    headers::clean(&mut h, false, false);
    assert_eq!(h.get_all(header::SET_COOKIE).iter().count(), 1);
    assert_eq!(h[header::SET_COOKIE], "theme=dark; Path=/");
}
