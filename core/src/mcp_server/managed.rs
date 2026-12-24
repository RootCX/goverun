//! Personal connections have their own tool set. A connection issued by this
//! server cannot reach the workspace tools, even if the owner is an admin.
use super::{ToolOutput, mcp_config, mcp_resource_url, oauth_tool_meta};
use crate::{
    api_error::ApiError,
    governance::{audit, authority, request_audit::RequestAudit},
    mcp_agents::{self, InvokeInput},
    mcp_business::{self, CreateOwnInput, ListOwnInput},
    mcp_oauth::{self, Grant},
    routes::SharedRuntime,
};
use axum::{
    Router,
    extract::Request,
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use rmcp::{
    Json, ServerHandler,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{Implementation, ServerCapabilities, ServerConfig},
    service::{RequestContext, RoleServer},
    tool, tool_handler, tool_router,
    transport::{
        StreamableHttpService, streamable_http_server::session::local::LocalSessionManager,
    },
};
use serde_json::json;
use std::sync::{Arc, OnceLock};
use uuid::Uuid;

// The HTTP response is owned by the transport. Signal a scope challenge
// from the typed tool handler without parsing a second copy of JSON-RPC.
#[derive(Clone, Default)]
struct WriteChallenge(Arc<OnceLock<()>>);

pub(super) fn routes(runtime: SharedRuntime) -> Router<SharedRuntime> {
    let handler = Assistant {
        runtime: runtime.clone(),
        tool_router: Assistant::tool_router(),
    };
    // No application session is identified by the HTTP connection, MCP
    // session ID or replica. Re-authenticate every call, including discovery.
    let config = mcp_config()
        .with_legacy_session_mode(false)
        .with_json_response(true);
    let service = StreamableHttpService::<_, LocalSessionManager>::new(
        move || Ok(handler.clone()),
        Default::default(),
        config,
    );
    Router::new()
        .nest_service("/mcp", service)
        .route_layer(middleware::from_fn(move |request, next| {
            authorize(runtime.clone(), request, next)
        }))
}

async fn authorize(rt: SharedRuntime, request: Request, next: Next) -> Response {
    let (mut parts, body) = request.into_parts();
    let mut res = match mcp_oauth::authenticate(&parts, &rt).await {
        Ok(grant) => {
            let challenge = WriteChallenge::default();
            parts.extensions.insert(challenge.clone());
            parts.extensions.insert(grant);
            parts.headers.remove(header::AUTHORIZATION);
            parts.headers.remove(header::COOKIE);
            let response = next.run(Request::from_parts(parts, body)).await;
            if challenge.0.get().is_some() {
                let resource = mcp_resource_url();
                let origin = resource.trim_end_matches("/mcp");
                let value = format!(
                    r#"Bearer resource_metadata="{origin}/.well-known/oauth-protected-resource/mcp", error="insufficient_scope", scope="mcp:read mcp:write", error_description="Reconnect with write access and select the record again.""#
                );
                (StatusCode::FORBIDDEN, [(header::WWW_AUTHENTICATE, value)]).into_response()
            } else {
                response
            }
        }
        Err(error) => {
            let unauthorized = matches!(error, ApiError::Unauthorized(_));
            let mut response = error.into_response();
            if unauthorized {
                let resource = mcp_resource_url();
                let origin = resource.trim_end_matches("/mcp");
                let challenge = format!(
                    "Bearer resource_metadata=\"{origin}/.well-known/oauth-protected-resource/mcp\", scope=\"mcp:read\""
                );
                if let Ok(value) = HeaderValue::from_str(&challenge) {
                    response
                        .headers_mut()
                        .insert(header::WWW_AUTHENTICATE, value);
                }
            }
            response
        }
    };
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

#[derive(Clone)]
struct Assistant {
    runtime: SharedRuntime,
    tool_router: ToolRouter<Self>,
}

// rmcp can process a call in a separate task. Keep the original trace from
// the authenticated HTTP request when crossing this boundary.
fn connection(ctx: &RequestContext<RoleServer>) -> Result<(&Grant, Uuid), String> {
    let parts = ctx
        .extensions
        .get::<axum::http::request::Parts>()
        .ok_or("missing request")?;
    let grant = parts
        .extensions
        .get::<Grant>()
        .ok_or("missing authorization")?;
    let trace = parts
        .extensions
        .get::<RequestAudit>()
        .ok_or("missing audit trace")?
        .trace;
    Ok((grant, trace))
}

// A scope challenge is only useful when fresh consent could authorize
// this operation. Keep RBAC refusals and read-only clients as tool errors.
async fn request_write(
    rt: &SharedRuntime,
    ctx: &RequestContext<RoleServer>,
    grant: &Grant,
    field: &str,
    name: &str,
) {
    if !mcp_oauth::can_request_write(grant) {
        return;
    }
    let subject = grant.identity.user_id;
    let Ok((_, permissions)) = authority::resolve_permissions(rt.pool(), subject).await else {
        return;
    };
    let Ok(ops) =
        mcp_business::preview(rt.pool(), subject, &grant.policy, true, &permissions).await
    else {
        return;
    };
    if ops.iter().any(|op| {
        op[field] == name
            && (field == "submitVia" || op.get("submitVia").is_none())
            && op["createFields"].as_array().is_some_and(|v| !v.is_empty())
    }) && let Some(challenge) = ctx
        .extensions
        .get::<axum::http::request::Parts>()
        .and_then(|parts| parts.extensions.get::<WriteChallenge>())
    {
        let _ = challenge.0.set(());
    }
}

#[tool_router(router = tool_router)]
impl Assistant {
    /// List the operations and agents allowed for this personal connection.
    #[tool(name = "list_operations", annotations(read_only_hint = true, open_world_hint = false),
           meta = oauth_tool_meta(&["mcp:read"]))]
    async fn list_operations(
        &self,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<ToolOutput>, String> {
        let (grant, trace) = connection(&context)?;
        let (_, permissions) =
            authority::resolve_permissions(self.runtime.pool(), grant.identity.user_id)
                .await
                .map_err(|_| "connection unavailable")?;
        let operations = audit::in_request(
            trace,
            mcp_business::catalogue(self.runtime.pool(), grant, &permissions),
        )
        .await;
        let live = mcp_oauth::revalidate(self.runtime.pool(), grant.id)
            .await
            .map_err(|_| "connection unavailable")?;
        let tasks = mcp_agents::preview(&live.policy, &permissions, &operations);
        Ok(Json(ToolOutput {
            result: json!({
                "operations": operations,
                "agents": tasks.iter().map(|t|&t.agent).collect::<Vec<_>>(),
                "tasks": tasks
            }),
        }))
    }

    /// Read your own records for an operation from list_operations.
    #[tool(name = "list_own", annotations(read_only_hint = true, open_world_hint = false),
           meta = oauth_tool_meta(&["mcp:read"]))]
    async fn list_own(
        &self,
        Parameters(input): Parameters<ListOwnInput>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<ToolOutput>, String> {
        let (grant, trace) = connection(&context)?;
        let result = audit::in_request(
            trace,
            mcp_business::list_own(self.runtime.pool(), grant, input, None),
        )
        .await?;
        Ok(Json(ToolOutput { result }))
    }

    /// Request creation of your own record. For submitVia operations use invoke_agent instead.
    /// Use the same requestId UUID on retries. Pending means approval is still required.
    #[tool(name = "create_own", annotations(read_only_hint = false, destructive_hint = false,
           idempotent_hint = true, open_world_hint = false), meta = oauth_tool_meta(&["mcp:read","mcp:write"]))]
    async fn create_own(
        &self,
        Parameters(input): Parameters<CreateOwnInput>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<ToolOutput>, String> {
        let (grant, trace) = connection(&context)?;
        let operation = input.operation.clone();
        let reply = audit::in_request(
            trace,
            mcp_business::create_own(self.runtime.pool(), grant, input),
        )
        .await;
        if reply.is_err() {
            request_write(&self.runtime, &context, grant, "operation", &operation).await;
        }
        let result = reply?;
        Ok(Json(ToolOutput { result }))
    }

    /// Run a task from list_operations. For a submission pass the selected record and a fresh
    /// requestId UUID. Reuse it for retries. A pending proposal requires independent approval.
    #[tool(name = "invoke_agent", annotations(read_only_hint = false, destructive_hint = false,
           idempotent_hint = false, open_world_hint = true), meta = oauth_tool_meta(&["mcp:read"]))]
    async fn invoke_agent(
        &self,
        Parameters(input): Parameters<InvokeInput>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<ToolOutput>, String> {
        let (grant, trace) = connection(&context)?;
        let agent = input.submission_agent().map(str::to_owned);
        let reply = audit::in_request(
            trace,
            mcp_agents::invoke(self.runtime.pool(), grant, input, trace),
        )
        .await;
        if reply.is_err()
            && let Some(agent) = agent
        {
            request_write(&self.runtime, &context, grant, "submitVia", &agent).await;
        }
        let result = reply?;
        Ok(Json(ToolOutput { result }))
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Assistant {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("Goverun", env!("CARGO_PKG_VERSION")))
            .with_instructions("Call list_operations first. Do not invent an operation, user identity or approval.".to_string())
    }
}
