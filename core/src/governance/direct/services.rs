use super::*;
use crate::{
    extensions::storage,
    governance::execution::{AgentSource, ExecutionOrigin},
    ipc::{AgentInvokePayload, LlmModelRef},
    routes::llm_models::fetch_default_llm,
    tools::{self, ToolContext},
    worker::AgentEvent,
};
use axum::Json;
use serde_json::json;

static TRANSFERS: Semaphore = Semaphore::const_new(4);
static AGENTS: Semaphore = Semaphore::const_new(8);
const MAX_FILE: usize = 8 * 1024 * 1024;

pub(super) async fn run(
    rt: &SharedRuntime,
    call: &Arc<Call>,
    route: &str,
    target: &str,
    body: Bytes,
    perms: Vec<String>,
    trace: Uuid,
) -> Result<Response, ApiError> {
    let grant = &call.grant;
    let rule = &grant.rule;
    match route {
        "/v1/files/{target}" if rule.files => {
            let file = target.parse::<Uuid>().map_err(|_| denied())?;
            if call.file != Some(file) {
                return Err(denied());
            }
            let _slot = TRANSFERS.try_acquire().map_err(|_| busy())?;
            let owner = storage::authority::FileAccess::delegated(grant.subject, perms)
                .scope(rt.pool(), &grant.app, "read")
                .await?;
            let object = storage::open_file(rt.pool(), file, &grant.app, owner).await?;
            if object.size > MAX_FILE as i64 {
                return Ok(StatusCode::PAYLOAD_TOO_LARGE.into_response());
            }
            // Release the large-object transaction before waiting on a slow client.
            let bytes = axum::body::to_bytes(object.body, MAX_FILE)
                .await
                .map_err(|_| busy())?;
            let live = grant.live(rt.pool()).await?;
            let now = storage::authority::FileAccess::delegated(grant.subject, live)
                .scope(rt.pool(), &grant.app, "read")
                .await?;
            if owner.is_none() && now.is_some() {
                return Err(denied());
            }
            Ok(bytes.into_response())
        }
        "/v1/tools/{target}"
            if rule.tools.iter().any(|name| name == target)
                && matches!(target, "describe_app" | "list_actions") =>
        {
            let tool = rt.tool_registry().get(target).ok_or_else(denied)?;
            let ctx = ToolContext {
                authority: None,
                pool: rt.pool().clone(),
                core_bound_app_id: Some(grant.app.clone()),
                app_id: grant.app.clone(),
                user_id: grant.subject,
                invoker_user_id: None,
                task_scope: Some(grant.ceiling.clone()),
                permissions: perms,
                args: json!({"app":grant.app}),
                agent_dispatch: None,
                integration_caller: None,
                action_caller: None,
                stream_tx: None,
                idempotency_key: None,
            };
            let value = tools::dispatch(target, tool, &ctx)
                .await
                .value
                .map_err(|_| denied())?;
            Ok(Json(value).into_response())
        }
        "/v1/agents/{target}"
            if rule.agents.iter().any(|name| name == target)
                && has_permission(&perms, &format!("app:{target}:invoke")) =>
        {
            let _slot = AGENTS.try_acquire().map_err(|_| busy())?;
            if call.agent_used.swap(true, Ordering::AcqRel) {
                return Err(denied());
            }
            agent(rt, call, target, body, perms, trace).await
        }
        "/v1/workflows/{target}" => {
            let id = target.parse::<Uuid>().map_err(|_| denied())?;
            if call.workflow != Some(id) || !rule.workflows.contains(&id) {
                return Err(denied());
            }
            let key = call.request_id.ok_or_else(denied)?;
            let exec = workflow::enqueue(rt, grant, id, key, trace).await?;
            Ok((StatusCode::ACCEPTED, Json(json!({"executionId":exec}))).into_response())
        }
        _ => Err(denied()),
    }
}

#[derive(Debug)]
struct Origin {
    call: Arc<Call>,
    agent: String,
}
#[async_trait::async_trait]
impl ExecutionOrigin for Origin {
    fn key(&self) -> String {
        format!(
            "direct:{}:{}",
            self.call.grant.installation, self.call.grant.revision
        )
    }
    async fn validate(&self, pool: &PgPool, human: Uuid, agent: &str) -> Result<(), String> {
        let grant = &self.call.grant;
        if self.call.cancelled.is_cancelled()
            || Instant::now() >= self.call.deadline
            || grant.subject != human
            || self.agent != agent
            || (crate::replica::enabled() && !shared::valid(pool, grant.parent).await)
            || grant.live(pool).await.is_err()
        {
            return Err("expired application delegation".into());
        }
        Ok(())
    }
}

async fn agent(
    rt: &SharedRuntime,
    call: &Arc<Call>,
    target: &str,
    body: Bytes,
    mut perms: Vec<String>,
    trace: Uuid,
) -> Result<Response, ApiError> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        message: String,
    }
    let input: Input = serde_json::from_slice(&body)
        .map_err(|_| ApiError::BadRequest("message required".into()))?;
    // Only read tools may be delegated. Confirmations and privileged actions
    // require a separate, human-facing Core request.
    perms.retain(|p| {
        matches!(
            p.as_str(),
            "tool:describe_app" | "tool:query_data" | "tool:list_actions"
        ) || (p.starts_with("app:") && (p.ends_with(".read") || p.ends_with(".read.own")))
    });
    let llm = fetch_default_llm(rt.pool())
        .await
        .map_err(|_| busy())?
        .map(|(provider, model)| LlmModelRef { provider, model });
    let payload = AgentInvokePayload {
        invoke_id: trace.to_string(),
        session_id: Uuid::new_v4().to_string(),
        message: input.message,
        history: vec![],
        is_sub_invoke: false,
        llm,
        invoker_user_id: Some(call.grant.subject),
        attachments: None,
        task_scope: Some(perms),
    };
    let source = AgentSource::Origin(Arc::new(Origin {
        call: call.clone(),
        agent: target.into(),
    }));
    let mut stream = rt
        .worker_manager()
        .agent_invoke(target, payload, source)
        .await
        .map_err(|_| denied())?;
    while let Some(event) = stream.recv().await {
        match event {
            AgentEvent::Done { response, .. } => {
                let live = call.grant.live(rt.pool()).await?;
                if !has_permission(&live, &format!("app:{target}:invoke")) {
                    return Err(denied());
                }
                return Ok(Json(json!({"response":response})).into_response());
            }
            AgentEvent::ApprovalRequired { .. } => return Err(denied()),
            AgentEvent::Error { .. } => return Err(busy()),
            _ => {}
        }
    }
    Err(busy())
}
