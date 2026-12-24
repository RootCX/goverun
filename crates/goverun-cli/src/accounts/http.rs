use crate::api::{Core, uuid};
use anyhow::{Context, Result, bail};
use reqwest::{Method, blocking::Response};
use serde_json::Value;

// Do not print response bodies: they may contain credentials, account details
// or proposals. Only the authenticated workflow sees the parsed success value.
impl Core {
    pub fn account_response(
        &self,
        path: &str,
        method: Method,
        body: Option<Vec<u8>>,
    ) -> Result<Response> {
        let response = self.request(method, path, body, 20)?;
        if response.status().is_success() {
            return Ok(response);
        }
        let status = response.status().as_u16();
        let mut trace = String::new();
        let hint = if path.starts_with("mcp/") {
            if let Some(id) = response
                .headers()
                .get("x-rootcx-trace")
                .and_then(|s| s.to_str().ok())
                .filter(|s| uuid(s))
            {
                trace = format!(" Trace {id}");
            }
            let approval = path.starts_with("mcp/approvals");
            match status {
                400 if approval => "Supply the pending proposal JSON on standard input.",
                400 => "Check the connection ID, registered client or policy.",
                401 => "Sign in again with goverun login.",
                403 if approval => {
                    "Check reviewer permissions and the original proposal. The request, record version or connection may no longer be valid."
                }
                403 => "Use a signed-in human account with the required MCP permission.",
                404 => "Check the server and its managed MCP configuration.",
                409 => "The confirmation does not match the current selection. Preview it again.",
                _ => "Check Core status.",
            }
        } else {
            match status {
                409 if path == "auth/native/passkey/finish" => bail!(
                    "Some active accounts still need a passkey. Run goverun users to check their sign-in methods."
                ),
                401 if path == "auth/native/passkey/finish" => {
                    bail!("Passkey verification failed. Check the account and try again.")
                }
                400 if path.ends_with("/grants") => {
                    "Check the app policy. Deletion requires explicit permission on a private table."
                }
                400 => "Check the email, password length and supplied fields.",
                401 if self.has_token() => "Sign in again with goverun login.",
                401 => {
                    "Check your credentials and use a fresh authenticator code. After five failures wait five minutes."
                }
                403 => "Your account cannot perform this action.",
                404 => {
                    "Account, application or feature not found. Check the server and invitation status."
                }
                409 if path == "accounts/enable" => {
                    "Check whether the account has a passkey required by your policy."
                }
                409 if path.starts_with("roles/") => {
                    "Check that the email identifies a single account and the sign-in policy allows this change."
                }
                409 if path.ends_with("/grants") => {
                    "Check that the email identifies a single account, then check the data policy and other roles."
                }
                409 => "Check the organization, existing account or administrator role.",
                503 => "Core is busy or unavailable. Try again.",
                _ => "Check Core status.",
            }
        };
        bail!("HTTP {status} · {hint}{trace}")
    }

    pub fn get(&self, path: &str) -> Result<Value> {
        self.account_response(path, Method::GET, None)?
            .json()
            .context("Invalid reply from Core.")
    }
    pub fn post(&self, path: &str, data: &Value) -> Result<Value> {
        self.account_response(path, Method::POST, Some(serde_json::to_vec(data)?))?
            .json()
            .context("Invalid reply from Core.")
    }
}
