//! Stateless, client-executed function tools using the Responses wire format.
//! Rebuild history from validated calls; never follow a provider-supplied
//! continuation, URL, role, bearer token or executable tool definition.
use super::{Agent, DENIED};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::OnceLock;

const LIMIT: usize = 256 * 1024;

pub(super) enum Proposal {
    Read(String),
    Inspect(String),
    Child(String),
    Done(String),
}

pub(super) struct Conversation<'a> {
    agent: &'a Agent,
    input: Vec<Value>,
    tools: Vec<Value>,
    calls: Vec<String>,
}

fn function(name: &str, key: &str, choices: &[String]) -> Value {
    json!({"type":"function","name":name,"strict":true,
        "parameters":{"type":"object","properties":{(key):{"type":"string","enum":choices}},
            "required":[key],"additionalProperties":false}})
}

impl<'a> Conversation<'a> {
    pub fn new(agent: &'a Agent) -> Self {
        let mut tools = vec![];
        if !agent.operations.is_empty() {
            tools.push(function("list_own", "operation", &agent.operations));
        }
        if !agent.resources.is_empty() {
            let names = agent
                .resources
                .iter()
                .map(|r| r.name.clone())
                .collect::<Vec<_>>();
            tools.push(function("inspect_resource", "name", &names));
        }
        if !agent.children.is_empty() {
            tools.push(function("invoke_agent", "agent", &agent.children));
        }
        let input = vec![json!({"type":"message","role":"user","content":agent.instructions})];
        Self {
            agent,
            input,
            tools,
            calls: vec![],
        }
    }

    pub async fn next(&mut self, pool: &sqlx::PgPool) -> Result<Proposal, String> {
        static HTTP: OnceLock<Result<reqwest::Client, reqwest::Error>> = OnceLock::new();
        let http = HTTP
            .get_or_init(|| {
                reqwest::Client::builder()
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
            })
            .as_ref()
            .map_err(|_| DENIED)?;
        let mut request = match (&self.agent.endpoint, &self.agent.workload) {
            (Some(endpoint), None) => http.post(endpoint),
            (None, Some(workload)) => workload.request(pool).await?,
            _ => return Err(DENIED.into()),
        };
        if let Some(token) = self.agent.token.as_ref() {
            request = request.bearer_auth(token);
        }
        let instructions = format!(
            "Return exactly one of these outcomes when finished: {}.",
            self.agent.outcomes.join(", ")
        );
        let body = json!({"model":self.agent.model, "instructions":instructions, "input":self.input,
            "tools":self.tools,"store":false,"stream":false});
        let mut response = request.json(&body).send().await.map_err(|_| DENIED)?;
        if !response.status().is_success() {
            return Err(DENIED.into());
        }
        let mut buf = vec![];
        while let Some(bytes) = response.chunk().await.map_err(|_| DENIED)? {
            if buf.len() + bytes.len() > LIMIT {
                return Err(DENIED.into());
            }
            buf.extend_from_slice(&bytes);
        }
        self.parse(&serde_json::from_slice(&buf).map_err(|_| DENIED)?)
    }

    fn parse(&mut self, response: &Value) -> Result<Proposal, String> {
        if response["status"] != "completed" || !response["error"].is_null() {
            return Err(DENIED.into());
        }
        let items = response["output"].as_array().ok_or(DENIED)?;
        let [item] = items.as_slice() else {
            return Err(DENIED.into());
        };
        match item["type"].as_str() {
            Some("function_call") => {
                let call = item["call_id"]
                    .as_str()
                    .filter(|v| !v.is_empty() && v.len() <= 128)
                    .ok_or(DENIED)?;
                if self.calls.iter().any(|id| id == call) {
                    return Err(DENIED.into());
                }
                let args = item["arguments"]
                    .as_str()
                    .filter(|v| v.len() <= 512)
                    .ok_or(DENIED)?;
                // A model can select a configured edge, never supply a record,
                // identity or any other field accepted on the public MCP API.
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Read {
                    operation: String,
                }
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Child {
                    agent: String,
                }
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Inspect {
                    name: String,
                }
                let action = match item["name"].as_str() {
                    Some("inspect_resource") => Proposal::Inspect(
                        serde_json::from_str::<Inspect>(args)
                            .map_err(|_| DENIED)?
                            .name,
                    ),
                    Some("list_own") => Proposal::Read(
                        serde_json::from_str::<Read>(args)
                            .map_err(|_| DENIED)?
                            .operation,
                    ),
                    Some("invoke_agent") => Proposal::Child(
                        serde_json::from_str::<Child>(args)
                            .map_err(|_| DENIED)?
                            .agent,
                    ),
                    _ => return Err(DENIED.into()),
                };
                self.calls.push(call.into());
                self.input.push(json!({"type":"function_call","call_id":call,"name":item["name"],"arguments":args}));
                Ok(action)
            }
            Some("message") if item["role"] == "assistant" => {
                let [content] = item["content"].as_array().ok_or(DENIED)?.as_slice() else {
                    return Err(DENIED.into());
                };
                let text = content["text"].as_str().ok_or(DENIED)?.trim();
                if content["type"] != "output_text"
                    || !self.agent.outcomes.iter().any(|o| o == text)
                {
                    return Err(DENIED.into());
                }
                Ok(Proposal::Done(text.to_owned()))
            }
            _ => Err(DENIED.into()),
        }
    }

    pub fn resume(&mut self, result: Value) -> Result<(), String> {
        let id = self.calls.last().ok_or(DENIED)?;
        let output = serde_json::to_string(&result).map_err(|_| DENIED)?;
        if output.len() > LIMIT {
            return Err(DENIED.into());
        }
        self.input
            .push(json!({"type":"function_call_output","call_id":id,"output":output}));
        Ok(())
    }
}
