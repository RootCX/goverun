use super::*;
use axum::response::Html;

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn page(nonce: &str, content: &str) -> Response {
    let csp = format!(
        "default-src 'none'; script-src 'nonce-{nonce}'; style-src 'nonce-{nonce}'; base-uri 'none'; frame-ancestors 'none'"
    );
    (
        [
            (header::CONTENT_SECURITY_POLICY, csp),
            (header::REFERRER_POLICY, "strict-origin".into()),
            (header::CACHE_CONTROL, "no-store".into()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".into()),
            (header::X_FRAME_OPTIONS, "DENY".into()),
            (
                header::HeaderName::from_static("permissions-policy"),
                "publickey-credentials-get=(self)".into(),
            ),
        ],
        Html(
            include_str!("page.html")
                .replace("__NONCE__", nonce)
                .replace("__CONTENT__", content),
        ),
    )
        .into_response()
}

fn csrf(value: &str) -> String {
    format!(r#"<input type="hidden" name="csrf" value="{value}">"#)
}

pub(super) fn login(
    client: &Client,
    token: &str,
    options: Option<&serde_json::Value>,
    totp: bool,
    oidc: bool,
) -> Response {
    let nonce = tokens::generate();
    let hidden = csrf(token);
    let mut html = format!(
        "<h1>Sign in to Goverun</h1><p>Continue to review the access requested by <strong>{}</strong>.</p>",
        escape(&client.name)
    );
    if let Some(options) = options {
        html.push_str(&format!(
            r#"<form id="passkey" method="post" action="/oauth/login" data-options="{}">
          {hidden}<input type="hidden" name="credential">
          <button>Sign in with a passkey</button><p role="status"></p></form>
          <script nonce="{nonce}">{}</script>"#,
            escape(&options.to_string()),
            include_str!("passkey.js")
        ));
    }
    if totp {
        html.push_str(&format!(r#"<form method="post" action="/oauth/login">{hidden}
          <label>Email<input type="email" name="email" required autocomplete="username"></label>
          <label>Password<input type="password" name="password" required autocomplete="current-password"></label>
          <label>Authenticator code<input name="code" inputmode="numeric" pattern="[0-9]{{6}}" required autocomplete="one-time-code"></label>
          <button>Sign in</button></form>"#));
    }
    if oidc {
        html.push_str(&format!(r#"<form method="post" action="/oauth/login">{hidden}<button>Sign in with SSO</button></form>"#));
    }
    html.push_str("<footer>Continue only if you started this connection. You can decline access after signing in.</footer>");
    page(&nonce, &html)
}

pub(super) fn login_failed() -> Response {
    let html = "<h1>Sign-in failed</h1><p>Restart the connection from your client and try signing in again. No access was granted.</p>";
    (StatusCode::FORBIDDEN, page(&tokens::generate(), html)).into_response()
}

pub(super) struct Access {
    connect: bool,
    write: bool,
    operations: Vec<serde_json::Value>,
    agents: Vec<String>,
}

impl Access {
    pub async fn load(
        pool: &PgPool,
        subject: Uuid,
        client: &Client,
        scope: &str,
    ) -> Result<Self, Error> {
        use crate::governance::authority;
        let (_, rights) = authority::resolve_permissions(pool, subject)
            .await
            .map_err(|_| INTERNAL)?;
        let connect = authority::has_permission(&rights, &client.permission());
        let write = scope.split(' ').any(|s| s == "mcp:write");
        let (operations, agents) = if connect {
            let operations =
                crate::mcp_business::preview(pool, subject, &client.policy, write, &rights)
                    .await
                    .map_err(|_| INTERNAL)?;
            let agents = crate::mcp_agents::preview(&client.policy, &rights, &operations)
                .into_iter()
                .map(|a| a.label())
                .collect();
            (operations, agents)
        } else {
            (vec![], vec![])
        };
        Ok(Self {
            connect,
            write,
            operations,
            agents,
        })
    }

    fn details(&self) -> String {
        if !self.connect {
            return "<p>Your organization has not enabled this connection for your account.</p>"
                .into();
        }
        let mut html = if self.write {
            "<p>This client requests permission to read and create records on your behalf.</p>"
        } else {
            "<p>This client requests read-only access on your behalf.</p>"
        }
        .to_owned();
        if self.operations.is_empty() && self.agents.is_empty() {
            html.push_str("<p>No business tools or agents are currently available.</p>");
        }
        if !self.operations.is_empty() {
            html.push_str("<p><strong>Current tools and fields</strong></p><ul>");
            for op in &self.operations {
                let name = escape(op["operation"].as_str().unwrap_or_default());
                for (key, verb) in [("fields", "Read"), ("createFields", "Create")] {
                    let Some(fields) = op[key].as_array().filter(|v| !v.is_empty()) else {
                        continue;
                    };
                    let names = fields
                        .iter()
                        .filter_map(|f| f.as_str())
                        .map(escape)
                        .collect::<Vec<_>>()
                        .join(", ");
                    let mut restriction = match key {
                        "createFields" if op["approvalRequired"] == true => {
                            " · separate approval required".to_owned()
                        }
                        "fields" => match op["maxRows"].as_u64() {
                            Some(1) => " · blocked if more than one record matches".to_owned(),
                            Some(n) => format!(" · blocked if more than {n} records match"),
                            None => String::new(),
                        },
                        _ => String::new(),
                    };
                    if key == "fields" {
                        if op["mapped"] == true {
                            restriction.push_str(" · your linked customer account only");
                        }
                        if op["recordSelection"] == true {
                            restriction
                                .push_str(" · includes versions for selecting individual records");
                        }
                    } else if let Some(source) = op["sourceOperation"].as_str() {
                        if let Some(agent) = op["submitVia"].as_str() {
                            restriction.push_str(&format!(" · only through {}", escape(agent)));
                        }
                        restriction.push_str(&format!(" · tied to one version of {}. Authorized reviewers can see the selected fields.", escape(source)));
                    }
                    html.push_str(&format!(
                        "<li>{verb} <strong>{name}</strong> ({names}){restriction}</li>"
                    ));
                }
            }
            html.push_str("</ul>");
        }
        if !self.agents.is_empty() {
            let agents = self
                .agents
                .iter()
                .map(|s| escape(s))
                .collect::<Vec<_>>()
                .join(", ");
            html.push_str(&format!(
                "<p><strong>Agents this client can start</strong><br>{agents}</p>
                 <p>These tasks may send permitted fields to the agents, their approved child agents and their model providers. Each agent can return only a predefined outcome.</p>"));
        }
        html.push_str("<p>Available tools depend on your current roles. The client may retain data it receives.</p>");
        html
    }
}

pub(super) fn consent(
    client: &Client,
    access: &Access,
    token: &str,
    email: &str,
    redirect: &str,
) -> Response {
    let public = if client.client_secret_sha256.is_none() {
        "<p>This is a public client. Goverun cannot verify which installation started the connection.</p>"
    } else {
        ""
    };
    let hours = |n| match n {
        1 => "1 hour".to_string(),
        n if n % 24 == 0 && n > 24 => format!("{} days", n / 24),
        n => format!("{n} hours"),
    };
    let lifetime = hours(client.grant_ttl_hours);
    let idle = hours(client.idle_hours());
    let bound = if crate::routes::accounts::enabled() {
        "This connection can outlast your sign-in session."
    } else {
        "Access ends sooner if your organization session expires."
    };
    let allow = if access.connect {
        format!(
            r#"<p>Access lasts up to {lifetime} and expires after {idle} without a token renewal. {bound} You can revoke access at any time.</p>
            <button name="decision" value="allow">Allow access</button>"#
        )
    } else {
        String::new()
    };
    page(
        &tokens::generate(),
        &format!(
            r#"<h1>Connect {}?</h1>
        <p>Signed in as <strong>{}</strong><br>Organization policy &nbsp;{}</p>
        {}{public}
        <form method="post" action="/oauth/consent">{}{allow}
          <button class="secondary" name="decision" value="deny">Decline</button>
        </form><footer>Client ID &nbsp;{}<br>Return address &nbsp;{}</footer>"#,
            escape(&client.name),
            escape(email),
            escape(&client.policy),
            access.details(),
            csrf(token),
            escape(&client.client_id),
            escape(redirect)
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consent_names_fields_approvals_and_agent_transfers() {
        let mut access = Access {
            connect: true,
            write: true,
            operations: vec![
                json!({"operation":"claims","mapped":true,"recordSelection":true,"sourceOperation":"<items>","fields":["amount"],"maxRows":1,"createFields":["price"],"approvalRequired":true}),
            ],
            agents: vec!["<agent>".into()],
        };
        let details = access.details();
        for word in [
            "claims",
            "linked customer account",
            "includes versions",
            "one version of &lt;items&gt;",
            "amount",
            "price",
            "blocked if more than one record matches",
            "separate approval",
            "&lt;agent&gt;",
            "model providers",
            "predefined outcome",
        ] {
            assert!(details.contains(word));
        }
        assert!(!details.contains("<agent>"));
        access.connect = false;
        assert!(!access.details().contains("claims"));
    }
}
