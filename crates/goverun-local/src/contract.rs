use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entity {
    pub entity_name: String,
    pub fields: Vec<Field>,
}

#[derive(Deserialize)]
pub struct Field {
    pub name: String,
    #[serde(rename = "type")]
    kind: String,
    pub owner: Option<bool>,
    pub sensitive: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Projection {
    #[serde(default)]
    pub entity: String,
    pub scope: Option<String>,
    pub owner: Option<String>,
    pub protected_read: Option<bool>,
    pub provision: Option<Value>,
    pub select: Vec<String>,
    pub insert: Vec<String>,
    pub update: Vec<String>,
    pub delete: bool,
}

pub type Tables = BTreeMap<String, Projection>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Contract {
    pub app_id: String,
    pub data_contract: Vec<Entity>,
    pub revision: Option<String>,
    #[serde(default)]
    pub collections: Vec<Projection>,
}

pub fn identifier(name: &str, mixed: bool) -> Result<String> {
    ensure!(
        (1..=63).contains(&name.len())
            && name.as_bytes()[0].is_ascii_alphabetic()
            && name.bytes().all(|c| c.is_ascii_lowercase()
                || (mixed && c.is_ascii_uppercase())
                || c.is_ascii_digit()
                || c == b'_'),
        "Invalid SQL identifier."
    );
    Ok(format!("\"{name}\""))
}

pub fn manifest(app: &str, raw: &[u8]) -> Result<(Contract, Value)> {
    let mut value: Value = if raw.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(raw)?
    };
    let fields = value.as_object().context("Invalid manifest.")?;
    ensure!(
        fields
            .keys()
            .all(|k| matches!(k.as_str(), "appId" | "name" | "version" | "dataContract")),
        "Local web manifests support appId, name, version and dataContract."
    );
    ensure!(
        value["appId"].is_null() || value["appId"] == app,
        "The contract appId must match the directory name."
    );
    value["appId"] = json!(app);
    for (field, default) in [
        ("name", json!(app)),
        ("version", json!("1.0.0")),
        ("dataContract", json!([])),
    ] {
        if value[field].is_null() {
            value[field] = default;
        }
    }
    // Preserve all field metadata (including constraints) when forwarding to Core.
    let contract: Contract = serde_json::from_value(value.clone())?;
    for entity in &contract.data_contract {
        identifier(&entity.entity_name, false)?;
        let mut owners = entity.fields.iter().filter(|f| f.owner == Some(true));
        ensure!(
            owners
                .next()
                .is_some_and(|f| f.kind == "uuid" && f.sensitive != Some(true))
                && owners.next().is_none(),
            "{} needs one non-sensitive UUID owner field.",
            entity.entity_name
        );
        for f in &entity.fields {
            identifier(&f.name, false)?;
        }
    }
    Ok((contract, value))
}

pub fn permissions(
    app: &str,
    entities: &[String],
    mode: &str,
    tables: Option<&Tables>,
) -> Result<Vec<String>> {
    let mut keys = vec![];
    match mode {
        "none" => return Ok(keys),
        "editor" | "viewer" | "editor-delete" => {}
        _ => bail!("Choose viewer, editor, editor-delete or none."),
    }
    for entity in entities {
        let rule = tables
            .map(|t| t.get(entity).context("Missing active table policy."))
            .transpose()?;
        let key = |op: &str| format!("app:{app}:{entity}.{op}");
        if rule.and_then(|t| t.scope.as_deref()) == Some("shared") {
            keys.push(key("read"));
            continue;
        }
        keys.push(key("read.own"));
        if mode == "viewer" || rule.and_then(|t| t.owner.as_deref()) == Some("id") {
            continue;
        }
        if rule.is_none_or(|t| !t.insert.is_empty()) {
            keys.push(key("create.own"))
        }
        if rule.is_none_or(|t| !t.update.is_empty()) {
            keys.push(key("update.own"))
        }
        if mode == "editor-delete" && rule.is_some_and(|t| t.delete) {
            keys.push(key("delete.own"))
        }
    }
    ensure!(
        mode != "editor-delete" || keys.iter().any(|s| s.ends_with(".delete.own")),
        "Enable delete on a private table in governance.json before granting editor-delete."
    );
    Ok(keys)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn manifest_preserves_constraints_without_accepting_orm_metadata() {
        let mut raw = json!({"dataContract":[{"entityName":"tasks","fields":[{"name":"owner","type":"uuid","owner":true,"required":true}]}]});
        let (_, v) = manifest("tasks", &serde_json::to_vec(&raw).unwrap()).unwrap();
        assert_eq!(v["dataContract"], raw["dataContract"]);
        raw["revision"] = json!("foreign");
        assert!(manifest("tasks", &serde_json::to_vec(&raw).unwrap()).is_err());
        raw.as_object_mut().unwrap().remove("revision");
        raw["dataContract"][0]["fields"][0]["sensitive"] = json!(true);
        assert!(manifest("tasks", &serde_json::to_vec(&raw).unwrap()).is_err());
    }
    #[test]
    fn grants_honor_the_active_policy() {
        let entities = ["items".into(), "catalog".into(), "customers".into()];
        let tables=serde_json::from_value(json!({
          "items":{"select":["id"],"insert":[],"update":["body"],"delete":true},
          "catalog":{"scope":"shared","select":["id"],"insert":[],"update":[],"delete":false},
          "customers":{"scope":"mapped","owner":"id","select":["id"],"insert":[],"update":[],"delete":false}
        })).unwrap();
        assert_eq!(
            permissions("shop", &entities, "editor-delete", Some(&tables)).unwrap(),
            [
                "app:shop:items.read.own",
                "app:shop:items.update.own",
                "app:shop:items.delete.own",
                "app:shop:catalog.read",
                "app:shop:customers.read.own"
            ]
        );
        assert!(permissions("shop", &entities[1..], "editor-delete", Some(&tables)).is_err());
        assert!(permissions("shop", &["unknown".into()], "viewer", Some(&tables)).is_err());
        assert!(
            permissions("shop", &entities, "none", None)
                .unwrap()
                .is_empty()
        );
    }
}
