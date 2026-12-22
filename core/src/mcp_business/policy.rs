//! Only operator configuration defines the destination, policy and projection.
//! A tool argument names one operation and cannot supply query options.
use std::{collections::HashSet, sync::OnceLock};

use rootcx_types::EntityContract;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::{Denied, Result};
use crate::{
    data_types::{self, FieldType, FieldTypes},
    governance::{authority, row_access},
    manifest,
    mcp_oauth::Grant,
};

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Verdict {
    pub agent: String,
    pub outcome: String,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct SubmissionRule {
    pub agent: String,
    pub outcome: String,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub check: Option<Verdict>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Operation {
    pub policy: String,
    pub operation: String,
    pub app_id: String,
    pub entity: String,
    pub fields: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub record_selection: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mapped: bool,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub source_operation: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub submit_via: Option<SubmissionRule>,
    /// Reject the whole read if more matching rows exist. This is never
    /// supplied by a tool caller and cannot be used to select a single row.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_rows: Option<u16>,
    #[serde(default)]
    pub create_fields: Vec<String>,
    #[serde(default)]
    pub approval_required: bool,
}

// Omission is intentional. A malformed limit (including null) must not
// silently grant the broader default collection access.
pub(super) fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    de: D,
) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(de).map(Some)
}

pub(super) fn parse(raw: &str) -> Result<Vec<Operation>> {
    let rules: Vec<Operation> = serde_json::from_str(raw).map_err(|_| Denied)?;
    let mut keys = HashSet::new();
    let mut approvals = std::collections::HashMap::new();
    let mut submitters = HashSet::new();
    for rule in &rules {
        if !keys.insert((&rule.policy, &rule.operation))
            || manifest::validate_new_ident(&rule.policy, "policy").is_err()
            || manifest::validate_app_id(&rule.app_id).is_err()
            || rule.app_id == "core"
            || manifest::validate_new_ident(&rule.operation, "operation").is_err()
            || manifest::validate_new_ident(&rule.entity, "entity").is_err()
            || rule.fields.is_empty() && rule.create_fields.is_empty()
            || rule
                .max_rows
                .is_some_and(|n| rule.fields.is_empty() || !(1..=1000).contains(&n))
            || rule.approval_required && rule.create_fields.is_empty()
            || rule.record_selection && !rule.fields.iter().any(|name| name == "id")
            || rule.mapped && !rule.create_fields.is_empty()
            || rule.submit_via.as_ref().is_some_and(|via| {
                !submitters.insert((&rule.policy, &via.agent))
                    || rule.source(&rules).is_none_or(|source| {
                        rule.create_fields
                            .iter()
                            .any(|f| !source.fields.contains(f))
                    })
            })
            || rule.source_operation.is_some()
                && (!rule.approval_required
                    || rule.source(&rules).is_none_or(|source| {
                        !source.record_selection || source.mapped || source.entity == rule.entity
                    }))
        {
            return Err(Denied);
        }
        // A second alias on the same connection must not allow the same
        // target to be written without its independent decision.
        if !rule.create_fields.is_empty()
            && let Some(previous) = approvals.insert(
                (&rule.policy, &rule.app_id, &rule.entity),
                (
                    rule.approval_required,
                    &rule.source_operation,
                    &rule.submit_via,
                ),
            )
            && previous
                != (
                    rule.approval_required,
                    &rule.source_operation,
                    &rule.submit_via,
                )
        {
            return Err(Denied);
        }
        for fields in [&rule.fields, &rule.create_fields] {
            let mut seen = HashSet::new();
            for name in fields {
                if !seen.insert(name)
                    || manifest::validate_new_ident(&name.to_ascii_lowercase(), "field").is_err()
                {
                    return Err(Denied);
                }
            }
        }
        if rule
            .create_fields
            .iter()
            .any(|name| manifest::is_system_field(name))
        {
            return Err(Denied);
        }
    }
    Ok(rules)
}

pub(super) fn rules() -> &'static [Operation] {
    static RULES: OnceLock<Vec<Operation>> = OnceLock::new();
    RULES.get_or_init(|| {
        let Ok(raw) = std::env::var("GOVERUN_MCP_OPERATIONS") else {
            return vec![];
        };
        parse(&raw).unwrap_or_else(|_| {
            tracing::error!("Invalid GOVERUN_MCP_OPERATIONS, business tools disabled");
            vec![]
        })
    })
}

impl Operation {
    pub fn source<'a>(&self, rules: &'a [Operation]) -> Option<&'a Operation> {
        let name = self.source_operation.as_ref()?;
        rules
            .iter()
            .find(|r| r.policy == self.policy && r.app_id == self.app_id && &r.operation == name)
    }

    pub fn permission(&self, action: &str) -> String {
        format!("app:{}:mcp:{}.{}", self.app_id, self.operation, action)
    }

    pub fn invoke(&self) -> String {
        format!("app:{}:invoke", self.app_id)
    }

    pub fn own_key(&self, action: &str) -> String {
        format!("app:{}:{}.{}.own", self.app_id, self.entity, action)
    }

    pub fn allowed(&self, grant: &Grant, permissions: &[String], action: &str) -> bool {
        grant.scopes.contains("mcp:read")
            && self.permitted(
                &grant.policy,
                grant.scopes.contains("mcp:write"),
                permissions,
                action,
            )
    }

    fn permitted(&self, policy: &str, write: bool, permissions: &[String], action: &str) -> bool {
        self.policy == policy
            && match action {
                "read" => !self.fields.is_empty(),
                "create" => !self.create_fields.is_empty() && write,
                _ => false,
            }
            && authority::has_permission(permissions, &self.invoke())
            && authority::has_permission(permissions, &self.permission(action))
            && authority::perms::meet(&self.own_key(action), permissions).is_some()
    }

    pub fn describe(&self, policy: &str, write: bool, permissions: &[String]) -> Option<Value> {
        let read = self.permitted(policy, write, permissions, "read");
        let create = self.permitted(policy, write, permissions, "create")
            && self.submit_via.as_ref().is_none_or(|via| {
                std::iter::once(&via.agent)
                    .chain(via.check.iter().map(|c| &c.agent))
                    .all(|agent| {
                        authority::has_permission(
                            permissions,
                            &format!("app:mcp.{policy}.{agent}:invoke"),
                        )
                    })
            });
        (read || create).then(|| {
            let mut description = json!({
                "operation": self.operation,
                "fields": if read { self.fields.as_slice() } else { &[] },
                "createFields": if create { self.create_fields.as_slice() } else { &[] },
                "approvalRequired": create && self.approval_required,
            });
            if read && self.record_selection {
                description["recordSelection"] = json!(true);
            }
            if read && self.mapped {
                description["mapped"] = json!(true);
            }
            if create && let Some(source) = &self.source_operation {
                description["sourceOperation"] = json!(source);
            }
            if create && let Some(via) = &self.submit_via {
                description["submitVia"] = json!(via.agent);
            }
            if read && let Some(max_rows) = self.max_rows {
                description["maxRows"] = json!(max_rows);
            }
            description
        })
    }

    pub(super) fn contract(&self, entity: &EntityContract) -> Result<(String, FieldTypes)> {
        row_access::validate_owner_field(entity).map_err(|_| Denied)?;
        let owner = row_access::owner_field(entity).ok_or(Denied)?;
        let types = self.projection(entity, owner)?;
        Ok((owner.into(), types))
    }

    pub(super) fn projection(&self, entity: &EntityContract, owner: &str) -> Result<FieldTypes> {
        let types = data_types::field_types(entity).map_err(|_| Denied)?;
        if entity.is_derived()
            || row_access::owner_parent(entity).is_some()
            || types.get(owner).is_none_or(|f| f.sensitive)
            || manifest::is_system_field(owner)
        {
            return Err(Denied);
        }
        for name in self.fields.iter().chain(&self.create_fields) {
            let field = types.get(name).ok_or(Denied)?;
            // No nested documents, file handles or relationships carrying
            // data outside the explicitly approved flat scalar projection.
            if name == owner
                || field.sensitive
                || matches!(
                    field.field_type,
                    FieldType::File
                        | FieldType::Json
                        | FieldType::EntityLink
                        | FieldType::TextArray
                        | FieldType::NumberArray
                )
            {
                return Err(Denied);
            }
        }
        Ok(types)
    }

    pub(super) fn check_values(
        &self,
        entity: &EntityContract,
        values: &Map<String, Value>,
    ) -> Result<()> {
        if values.is_empty() || values.len() != self.create_fields.len() {
            return Err(Denied);
        }
        for key in &self.create_fields {
            let field = entity
                .fields
                .iter()
                .find(|f| f.name == *key)
                .ok_or(Denied)?;
            let value = values.get(key).ok_or(Denied)?;
            let valid = match field.field_type.as_str() {
                "boolean" => value.is_boolean(),
                "number" => value.is_number(),
                "decimal" => value.as_str().is_some_and(|s| decimal(s, field.scale)),
                "uuid" | "text" | "date" | "timestamp" => {
                    value.as_str().is_some_and(|s| s.len() <= 4096)
                }
                _ => false,
            };
            if !valid {
                return Err(Denied);
            }
        }
        Ok(())
    }
}

// Reject values PostgreSQL would round and avoid unbounded decimal exponents.
fn decimal(s: &str, scale: Option<u16>) -> bool {
    let s = s.strip_prefix('-').unwrap_or(s);
    let (whole, fraction) = s.split_once('.').unwrap_or((s, ""));
    !whole.is_empty()
        && !s.ends_with('.')
        && s.len() <= 1001
        && whole
            .bytes()
            .chain(fraction.bytes())
            .all(|c| c.is_ascii_digit())
        && scale.is_none_or(|n| fraction.len() <= usize::from(n))
}

pub(crate) fn read_scope(policy: &str, operation: &str) -> Option<[String; 3]> {
    rules()
        .iter()
        .find(|r| r.policy == policy && r.operation == operation && !r.fields.is_empty())
        .map(|r| [r.permission("read"), r.own_key("read"), r.invoke()])
}

pub(crate) fn submissions() -> impl Iterator<Item = (&'static Operation, &'static SubmissionRule)> {
    rules()
        .iter()
        .filter_map(|op| Some((op, op.submit_via.as_ref()?)))
}

pub(crate) fn submission(policy: &str, agent: &str) -> Option<&'static Operation> {
    submissions()
        .find(|(op, via)| op.policy == policy && via.agent == agent)
        .map(|(op, _)| op)
}

pub(crate) fn record_selection(policy: &str, operation: &str) -> bool {
    rules()
        .iter()
        .any(|r| r.policy == policy && r.operation == operation && r.record_selection)
}
