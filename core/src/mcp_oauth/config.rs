use crate::{
    auth::secure_tokens as tokens, extensions::oidc, governance::pooled, routes::accounts,
};
use serde::Deserialize;
use std::{collections::HashSet, env, sync::OnceLock};
use url::Url;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Client {
    pub client_id: String,
    #[serde(alias = "client_name")]
    pub name: String,
    pub redirect_uris: Vec<String>,
    pub scopes: Vec<String>,
    pub policy: String,
    pub client_secret_sha256: Option<String>,
    // The operator has verified and pinned the document's ID, name and
    // redirect URIs out of band. An HTTPS client ID alone is not evidence.
    #[serde(default)]
    pub metadata_document: bool,
    #[serde(default = "default_grant_hours")]
    pub grant_ttl_hours: i32,
    pub idle_timeout_hours: Option<i32>,
}

const MAX_GRANT_HOURS: i32 = 30 * 24;

fn default_grant_hours() -> i32 {
    MAX_GRANT_HOURS
}

pub(super) struct Config {
    pub origin: String,
    pub resource: String,
    pub clients: Vec<Client>,
    pub revision: String,
}

pub(super) fn config() -> Result<Option<&'static Config>, &'static str> {
    static CONFIG: OnceLock<Result<Option<Config>, &'static str>> = OnceLock::new();
    CONFIG
        .get_or_init(load)
        .as_ref()
        .map(Option::as_ref)
        .map_err(|e| *e)
}

fn load() -> Result<Option<Config>, &'static str> {
    let Some(raw) = env::var_os("GOVERUN_MCP_CLIENTS") else {
        return Ok(None);
    };
    if !pooled::ingress_enabled()
        || !(accounts::enabled() || oidc::managed_tenant())
        || env::var("ROOTCX_MCP_ALLOW_LEGACY_BEARER").as_deref() == Ok("true")
    {
        return Err(
            "MCP OAuth requires pooled ingress, native accounts or managed OIDC, and legacy bearer disabled",
        );
    }
    let origin = env::var("ROOTCX_PUBLIC_URL").unwrap_or_default();
    let origin = origin.strip_suffix('/').unwrap_or(&origin);
    if !valid_origin(origin)
        || (accounts::enabled() && env::var("GOVERUN_PASSKEY_ORIGIN").is_ok_and(|s| s != origin))
    {
        return Err(
            "MCP OAuth requires an HTTPS Core origin matching the passkey origin, or HTTP loopback with an explicit port for local testing",
        );
    }
    if oidc::managed_tenant() {
        let issuer = env::var("ROOTCX_OIDC_ISSUER").unwrap_or_default();
        let valid = Url::parse(&issuer).is_ok_and(|url| {
            let authority = url.origin().ascii_serialization();
            valid_origin(&authority)
                && (url.scheme() == "https" || origin.starts_with("http://"))
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        });
        if !valid
            || ["ROOTCX_OIDC_CLIENT_ID", "ROOTCX_OIDC_CLIENT_SECRET"]
                .iter()
                .any(|k| env::var_os(k).is_none_or(|v| v.is_empty()))
        {
            return Err("MCP OAuth requires a trusted OIDC issuer and a configured Core client");
        }
    }
    let raw = raw.to_str().ok_or("Invalid MCP client encoding")?;
    let clients = clients(raw).ok_or("Invalid GOVERUN_MCP_CLIENTS registration")?;
    if clients.iter().any(|c| {
        c.client_id == format!("{origin}/mcp")
            || env::var("ROOTCX_OIDC_ISSUER").is_ok_and(|s| s == c.client_id)
    }) {
        return Err("A client identifier must not be a trusted issuer or resource");
    }
    let settings = [
        origin,
        raw,
        &env::var("GOVERUN_MCP_OPERATIONS").unwrap_or_default(),
        &env::var("GOVERUN_MCP_AGENTS").unwrap_or_default(),
        &env::var("ROOTCX_OIDC_ISSUER").unwrap_or_default(),
        &env::var("ROOTCX_OIDC_CLIENT_ID").unwrap_or_default(),
    ]
    .join("\0");
    Ok(Some(Config {
        origin: origin.to_owned(),
        resource: format!("{origin}/mcp"),
        clients,
        revision: hex::encode(tokens::hash(&settings)),
    }))
}

fn valid_origin(origin: &str) -> bool {
    Url::parse(origin).is_ok_and(|url| {
        url.origin().ascii_serialization() == origin
            && (url.scheme() == "https"
                || (url.scheme() == "http"
                    && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
                    && url.port().is_some_and(|p| p > 0)))
    })
}

fn key(s: &str, max: usize) -> bool {
    (1..=max).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn clients(raw: &str) -> Option<Vec<Client>> {
    let clients: Vec<Client> = serde_json::from_str(raw).ok()?;
    let mut ids = HashSet::new();
    for client in &clients {
        let url_id = client.client_id.starts_with("https://")
            && valid_redirect(&client.client_id, false)
            && Url::parse(&client.client_id)
                .is_ok_and(|uri| uri.path() != "/" && uri.query().is_none());
        if (!key(&client.client_id, 128) && !url_id)
            || (client.metadata_document && (!url_id || client.client_secret_sha256.is_some()))
            || !(1..=MAX_GRANT_HOURS).contains(&client.grant_ttl_hours)
            || !(1..=client.grant_ttl_hours).contains(&client.idle_hours())
            || !ids.insert(&client.client_id)
            || crate::manifest::validate_new_ident(&client.policy, "policy").is_err()
            || client.name.trim().is_empty()
            || client.name.len() > 128
            || client.name.chars().any(char::is_control)
            || client.redirect_uris.is_empty()
            || client
                .client_secret_sha256
                .as_ref()
                .is_some_and(|s| s.len() != 64 || hex::decode(s).is_err())
            || !client.scopes.iter().any(|s| s == "mcp:read")
            || client
                .scopes
                .iter()
                .any(|s| !matches!(s.as_str(), "mcp:read" | "mcp:write"))
            || !client
                .redirect_uris
                .iter()
                .all(|s| valid_redirect(s, client.client_secret_sha256.is_none()))
        {
            return None;
        }
    }
    (!clients.is_empty()).then_some(clients)
}

fn valid_redirect(s: &str, public: bool) -> bool {
    Url::parse(s).is_ok_and(|uri| {
        uri.as_str() == s
            && s.len() <= 2048
            && !s.contains('*')
            && uri.username().is_empty()
            && uri.password().is_none()
            && uri.fragment().is_none()
            && !uri
                .query_pairs()
                .any(|(k, _)| matches!(&*k, "state" | "code" | "error" | "iss"))
            && (uri.scheme() == "https"
                || (public
                    && uri.scheme() == "http"
                    && uri.port() != Some(0)
                    && (matches!(uri.host_str(), Some("127.0.0.1" | "[::1]"))
                        || uri.host_str() == Some("localhost") && uri.port().is_some())))
    })
}

impl Client {
    pub fn idle_hours(&self) -> i32 {
        self.idle_timeout_hours
            .unwrap_or(self.grant_ttl_hours.min(24))
    }

    pub fn accepts_redirect(&self, uri: &str) -> bool {
        if self
            .redirect_uris
            .iter()
            .any(|registered| registered == uri)
        {
            return true;
        }
        // RFC 8252 §7.3 only permits varying the port on a loopback IP.
        let Ok(mut url) = Url::parse(uri) else {
            return false;
        };
        self.client_secret_sha256.is_none()
            && url.as_str() == uri
            && url.scheme() == "http"
            && matches!(url.host_str(), Some("127.0.0.1" | "[::1]"))
            && url.port().is_some_and(|p| p > 0)
            && url.set_port(None).is_ok()
            && self.redirect_uris.iter().any(|r| r == url.as_str())
    }

    pub fn permission(&self) -> String {
        format!("mcp:connect:{}", self.policy)
    }
}

impl Config {
    pub fn client(&self, id: &str) -> Option<&Client> {
        self.clients.iter().find(|c| c.client_id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn lifetime_limits_are_bounded_per_client() {
        let registration = json!({"client_id":"assistant","name":"Assistant","policy":"staff",
            "scopes":["mcp:read"],"redirect_uris":["https://client.test/return"]});
        let parse = |entry| clients(&json!([entry]).to_string()).map(|mut c| c.pop().unwrap());
        let defaults = parse(registration.clone()).unwrap();
        assert_eq!((defaults.grant_ttl_hours, defaults.idle_hours()), (720, 24));
        let mut shorter = registration.clone();
        shorter["grant_ttl_hours"] = json!(2);
        assert_eq!(parse(shorter.clone()).unwrap().idle_hours(), 2);
        shorter["idle_timeout_hours"] = json!(1);
        assert_eq!(parse(shorter.clone()).unwrap().idle_hours(), 1);
        for (field, invalid) in [
            ("grant_ttl_hours", json!(721)),
            ("grant_ttl_hours", json!(0)),
            ("grant_ttl_hours", json!(-1)),
            ("idle_timeout_hours", json!(0)),
            ("idle_timeout_hours", json!(3)),
            ("idle_timeout_hours", json!("1")),
        ] {
            let mut item = shorter.clone();
            item[field] = invalid;
            assert!(parse(item).is_none());
        }
    }

    #[test]
    fn exact_origin_or_explicit_loopback() {
        for origin in [
            "https://core.test",
            "https://core.test:8100",
            "http://127.0.0.1:8080",
            "http://localhost:8100",
        ] {
            assert!(valid_origin(origin));
        }
        for origin in [
            "http://core.test",
            "http://localhost",
            "https://a@core.test",
            "https://core.test/path",
            "http://127.1:8100",
            "http://localhost.test:8100",
            "https://core.test?x",
        ] {
            assert!(!valid_origin(origin));
        }
    }

    #[test]
    fn only_a_pinned_public_document_enables_cimd() {
        let mut entry = json!({"client_id":"https://client.test/metadata.json","client_name":"Client",
            "policy":"staff","scopes":["mcp:read"],"redirect_uris":["https://client.test/callback"]});
        assert!(!clients(&json!([entry]).to_string()).unwrap()[0].metadata_document);
        entry["metadata_document"] = json!(true);
        assert!(clients(&json!([entry]).to_string()).unwrap()[0].metadata_document);
        for (field, invalid) in [
            ("client_secret_sha256", json!("0".repeat(64))),
            ("client_id", json!("opaque")),
            ("client_id", json!("https://client.test")),
            ("client_name", json!(" ")),
            ("name", json!("other")),
            ("redirect_uris", json!([])),
            ("metadata_document", json!("yes")),
        ] {
            let mut item = entry.clone();
            item[field] = invalid;
            assert!(clients(&json!([item]).to_string()).is_none(), "{field}");
        }
    }

    #[test]
    fn registration_is_closed_and_redirects_match_literally_except_ip_port() {
        let registration = json!({"client_id":"https://client.test/metadata.json","name":"Client",
            "policy":"staff","scopes":["mcp:read"],"redirect_uris":[
                "https://client.test/callback","http://127.0.0.1/return","http://localhost:7123/callback"]});
        let c = clients(&json!([registration]).to_string())
            .unwrap()
            .pop()
            .unwrap();
        for uri in [
            "https://client.test/callback",
            "http://127.0.0.1:57012/return",
            "http://localhost:7123/callback",
        ] {
            assert!(c.accepts_redirect(uri));
        }
        for uri in [
            "https://client.test/other/../callback",
            "https://client.test/callback#",
            "https://client.test/callback?other=1",
            "https://CLIENT.test/callback",
            "https://client.test.attacker.test/callback",
            "http://127.0.0.2:57012/return",
            "http://127.0.0.1:57012/other",
            "http://127.1:57012/return",
            "http://localhost:7124/callback",
            "http://127.0.0.1:57012/other/../return",
        ] {
            assert!(!c.accepts_redirect(uri), "{uri}");
        }
        assert!(clients(&json!([registration, registration]).to_string()).is_none());
        for (k, v) in [
            ("policy", json!("*")),
            ("policy", json!("Staff")),
            ("policy", json!("staff-pilot")),
            ("policy", json!("staff.pilot")),
            ("client_id", json!("http://client.test/x")),
            ("unknown", json!(1)),
            ("redirect_uris", json!(["http://client.test/callback"])),
            (
                "redirect_uris",
                json!(["https://client.test/callback?code=1"]),
            ),
            ("redirect_uris", json!(["https://*.test/callback"])),
            ("client_secret_sha256", json!("0".repeat(64))),
            ("scopes", json!(["mcp:admin"])),
        ] {
            let mut item = registration.clone();
            item[k] = v;
            assert!(clients(&json!([item]).to_string()).is_none(), "{k}");
        }
    }
}
