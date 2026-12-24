use super::{display, mcp::review_text};
use crate::{
    api::{Core, hash, uuid},
    args::Args,
    platform::sha256,
};
use anyhow::{Context, Result, bail, ensure};
use indexmap::IndexMap;
use reqwest::Method;
use serde::Serialize;
use serde_json::{Value, json, value::RawValue};
use std::io::{self, IsTerminal, Read};

// Match JSON.stringify with raw numeric tokens. Preserve keys in insertion
// order except for ECMAScript array indices, which are enumerated first.
#[derive(Serialize)]
#[serde(untagged)]
enum Exact {
    Object(Object),
    Array(Vec<Exact>),
    Text(String),
    Raw(Box<RawValue>),
}
type Object = IndexMap<String, Exact>;

impl Exact {
    fn read(value: &RawValue, depth: u8) -> Result<Self> {
        ensure!(depth < 128, "Invalid approval reply from Core.");
        let s = value.get();
        Ok(match s.as_bytes()[0] {
            b'{' => {
                let mut fields: IndexMap<String, &RawValue> = serde_json::from_str(s)?;
                fields.sort_by_cached_key(|key, _| {
                    key.parse::<u32>()
                        .ok()
                        .filter(|n| n.to_string() == *key)
                        .unwrap_or(u32::MAX)
                });
                Self::Object(
                    fields
                        .into_iter()
                        .map(|(k, v)| Ok((k, Self::read(v, depth + 1)?)))
                        .collect::<Result<_>>()?,
                )
            }
            b'[' => Self::Array(
                serde_json::from_str::<Vec<&RawValue>>(s)?
                    .into_iter()
                    .map(|v| Self::read(v, depth + 1))
                    .collect::<Result<_>>()?,
            ),
            b'"' => Self::Text(serde_json::from_str(s)?),
            _ => Self::Raw(value.to_owned()),
        })
    }

    fn from_value(v: &Value) -> Result<Self> {
        Self::read(&serde_json::value::to_raw_value(v)?, 0)
    }
}

fn text<'a>(object: &'a Object, key: &str) -> &'a str {
    if let Some(Exact::Text(s)) = object.get(key) {
        s
    } else {
        ""
    }
}

fn record(object: &Object) -> (&str, &str) {
    if let Some(Exact::Object(r)) = object.get("record") {
        (text(r, "id"), text(r, "version"))
    } else {
        ("", "")
    }
}

fn post(api: &Core, path: &str, data: Vec<u8>) -> Result<(Object, Value)> {
    let response = api.account_response(path, Method::POST, Some(data))?;
    let trace = json!(
        response
            .headers()
            .get("x-rootcx-trace")
            .and_then(|v| v.to_str().ok())
    );
    let invalid = "Invalid approval reply from Core.";
    let body = response.bytes().context(invalid)?;
    let raw: &RawValue = serde_json::from_slice(&body).context(invalid)?;
    let Exact::Object(mut object) = Exact::read(raw, 0).context(invalid)? else {
        bail!("{invalid}")
    };
    object.shift_remove("trace");
    Ok((object, trace))
}

#[derive(Serialize)]
struct Review<'a> {
    server: &'a str,
    reviewer: &'a Value,
    review: &'a Object,
    #[serde(skip_serializing_if = "Option::is_none")]
    trace: Option<&'a Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    plan: Option<&'a str>,
}

pub fn command(server: &str, action: &str, args: &Args) -> Result<()> {
    ensure!(
        !io::stdin().is_terminal(),
        "Supply the pending proposal privately on standard input, e.g. < proposal.json."
    );
    let mut bytes = vec![];
    io::stdin().lock().take(32769).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 32768, "A proposal cannot exceed 32 KiB.");
    ensure!(!bytes.is_empty(), "Missing proposal on standard input.");
    let api = Core::authenticated(server, args)?;
    let me = api.get("auth/me")?;
    let id = me["id"].as_str().unwrap_or_default();
    let reviewer = json!({"id":id,"email":me["email"]});
    let (review, trace) = post(&api, "mcp/approvals/review", bytes)?;
    let mandate = text(&review, "mandateId");
    let request = text(&review, "requestId");
    let requester = text(&review, "requesterId");
    let (row, version) = record(&review);
    ensure!(
        text(&review, "status") == "pending"
            && [id, mandate, request, requester].into_iter().all(uuid)
            && id != requester
            && !text(&review, "operation").is_empty()
            && matches!(review.get("values"), Some(Exact::Object(_)))
            && !row.is_empty()
            && hash(version),
        "Invalid review from Core. No decision submitted."
    );
    let context = Review {
        server,
        reviewer: &reviewer,
        review: &review,
        trace: None,
        plan: None,
    };
    let plan = sha256(serde_json::to_vec(&context)?);
    let email = display(&me["email"]);
    if action == "review" {
        if args.has("json") {
            println!(
                "{}",
                review_text(&Review {
                    trace: Some(&trace),
                    plan: Some(&plan),
                    ..context
                })?
            );
        } else {
            println!(
                "Pending MCP request · {email} on {server}\n{}\nReview SHA-256   {plan}",
                review_text(&review)?
            );
            println!(
                "To decide, run goverun approvals approve or reject with --confirm and this SHA-256, using the same proposal on standard input."
            );
        }
        return Ok(());
    }
    ensure!(
        args.get("confirm") == Some(plan.as_str()),
        "Server, reviewer or proposal differs from the review. Review it again. No decision submitted."
    );
    let approve = action == "approve";
    let decision = Exact::from_value(&json!(approve))?;
    let mut body = IndexMap::new();
    for field in ["mandateId", "requestId", "operation", "values", "record"] {
        body.insert(field, &review[field]);
    }
    body.insert("approve", &decision);
    let (mut receipt, trace) = post(&api, "mcp/approvals", serde_json::to_vec(&body)?)?;
    ensure!(
        text(&receipt, "mandateId") == mandate
            && text(&receipt, "requestId") == request
            && record(&receipt) == (row, version)
            && text(&receipt, "status") == if approve { "created" } else { "rejected" },
        "Unexpected decision receipt. Check the audit trail before retrying."
    );
    if args.has("json") {
        receipt.insert("trace".into(), Exact::from_value(&trace)?);
        receipt.insert("reviewer".into(), Exact::from_value(&reviewer)?);
        receipt.insert("server".into(), Exact::Text(server.into()));
        println!("{}", review_text(&receipt)?);
    } else {
        let message = if approve {
            "Record created"
        } else {
            "Request rejected"
        };
        println!(
            "{message} · {request} · {email} on {server}\nTrace   {}",
            display(&trace)
        );
    }
    Ok(())
}
