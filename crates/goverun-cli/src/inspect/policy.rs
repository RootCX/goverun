use super::{
    array,
    catalog::{clock, timestamp},
    column, field, scope,
};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::collections::HashSet;

fn listed(list: &Value, name: &str) -> bool {
    array(list).iter().any(|k| k == name)
}

fn required(col: &Value) -> bool {
    col["required"] == true && col["default"].is_null() && col["name"] != "id"
}

fn distinct(list: &Value, valid: impl Fn(&str) -> bool) -> bool {
    let mut keys = HashSet::new();
    list.as_array().is_some_and(|items| {
        items
            .iter()
            .all(|v| v.as_str().is_some_and(|k| keys.insert(k) && valid(k)))
    })
}

pub fn validate(name: &str, grants: &Value, source: &Value, v2: bool) -> Result<()> {
    ensure!(
        grants
            .as_object()
            .is_some_and(|m| m.keys().all(|key| matches!(
                key.as_str(),
                "scope"
                    | "owner"
                    | "select"
                    | "insert"
                    | "update"
                    | "delete"
                    | "protectedRead"
                    | "importOnly"
                    | "provision"
            )))
            && grants.get("delete").is_none_or(Value::is_boolean),
        "{name}: only scope, owner, select, insert, update, delete, protectedRead, importOnly and provision belong in governance.json."
    );
    ensure!(
        grants
            .get("protectedRead")
            .is_none_or(|v| v2 && v.is_boolean()),
        "{name}: protectedRead requires a boolean in a version 2 policy."
    );
    ensure!(
        v2 || grants.get("scope").is_none(),
        "{name}: set version to 2 in governance.json and specify a scope for every table."
    );
    ensure!(
        !v2 || matches!(
            field(grants, "scope"),
            "user" | "mapped" | "parent" | "shared"
        ),
        "{name}: choose scope user (UUID/text), mapped (linked integer), parent (private foreign key) or shared (read-only, omit owner)."
    );
    let scope = scope(grants);
    let owner = field(grants, "owner");
    let key = column(source, owner).filter(|c| !clock(c) && c["required"] == true);
    let cols = array(&source["columns"]);
    let refs = array(&source["references"]);
    let (select, insert, update) = (&grants["select"], &grants["insert"], &grants["update"]);
    if let Some(hidden) = grants.get("importOnly") {
        ensure!(
            v2 && (scope == "shared" || (scope == "mapped" && owner == "id"))
                && distinct(hidden, |k| column(source, k).is_some_and(required)
                    && !listed(select, k)),
            "{name}: importOnly requires unreadable, required fields without defaults on a read-only catalog or identity table."
        );
    }
    match scope {
        "shared" => ensure!(
            grants.get("owner").is_none(),
            "{name}: omit owner for a shared table."
        ),
        "user" => ensure!(
            owner != "id" && key.is_some_and(|k| matches!(field(k, "type"), "uuid" | "text")),
            "{name}: confirm a non-null UUID or text row owner. Integer customer IDs require version 2 and scope mapped."
        ),
        "mapped" => ensure!(
            key.is_some_and(|k| matches!(field(k, "type"), "integer" | "bigint")),
            "{name}: mapped ownership requires a non-null integer or bigint owner."
        ),
        "parent" => ensure!(
            owner != "id" && key.is_some() && refs.iter().any(|r| r["column"] == owner),
            "{name}: parent ownership requires a non-null foreign key to a user or mapped table."
        ),
        _ => unreachable!(),
    }
    for k in ["select", "insert", "update"] {
        ensure!(
            grants.get(k).is_none_or(
                |list| distinct(list, |item| column(source, item).is_some_and(|c| !clock(c)))
            ),
            "{name}: use arrays of distinct existing column names for grants."
        );
    }
    let writes = !array(insert).is_empty() || !array(update).is_empty() || grants["delete"] == true;
    ensure!(
        !writes || (scope != "shared" && owner != "id"),
        "{name}: shared tables and mapped identity rows are read-only."
    );
    ensure!(
        !writes || grants["protectedRead"] != true,
        "{name}: protectedRead requires a read-only table."
    );
    ensure!(
        array(insert)
            .iter()
            .chain(array(update))
            .all(|v| v != "id" && (v == owner || array(select).contains(v)))
            && !listed(update, owner)
            && !listed(update, "created_at"),
        "{name}: writes require readable columns. The id, owner and created_at are immutable."
    );
    let mandatory = || {
        cols.iter()
            .filter(|c| required(c))
            .map(|c| field(c, "name"))
    };
    if !array(insert).is_empty() {
        let missing: Vec<_> = mandatory().filter(|k| !listed(insert, k)).collect();
        ensure!(
            missing.is_empty(),
            "{name}: include the owner and all required columns in insert. Missing {}",
            missing.join(", ")
        );
    }
    if let Some(provision) = grants.get("provision") {
        let rules=provision.as_object().filter(|_|v2 && scope=="mapped" && owner=="id" && grants["protectedRead"]!=true && refs.is_empty())
            .with_context(||format!("{name}: provision requires a version 2 mapped identity table owned by id without protectedRead or foreign keys."))?;
        for (k, v) in rules {
            let hidden = listed(&grants["importOnly"], k);
            let col=column(source,k).filter(|c|k!="id" && c["default"].is_null() && c.get("allowedValues").is_none() && (listed(select,k) || hidden))
                .with_context(||format!("{name}: provision targets must be selected or importOnly fields without an id, default or list constraint."))?;
            let ty = field(col, "type");
            let text = ty == "text" || ty.starts_with("character varying");
            ensure!(
                (text && (v == "email" || v == "displayName" || (v == "disabled" && hidden)))
                    || (v == "now" && timestamp(ty))
                    || (v == "false" && ty == "boolean"),
                "{name}.{k}: use email or displayName for text, disabled for importOnly text, now for timestamps or \"false\" for booleans."
            );
        }
        let missing: Vec<_> = mandatory().filter(|k| !rules.contains_key(*k)).collect();
        ensure!(
            missing.is_empty(),
            "{name}: provision is missing required fields {}",
            missing.join(", ")
        );
    }
    Ok(())
}

pub fn validate_keys(
    name: &str,
    table: &Value,
    tables: &Value,
    profile: Option<&str>,
) -> Result<()> {
    let owner = field(table, "owner");
    let kind = scope(table);
    let refs = array(&table["references"]);
    if let Some(p) = profile
        && kind == "mapped"
        && p != name
    {
        ensure!(
            refs.iter().any(|r| r["column"] == owner && r["table"] == p),
            "{name}: the mapped owner must reference {p}.id for automatic profiles."
        );
    }
    for idx in array(&table["indexes"])
        .iter()
        .filter(|idx| idx["unique"] == true)
    {
        let columns = &idx["columns"];
        if let Some(provision) = table.get("provision") {
            ensure!(
                array(columns)
                    .iter()
                    .any(|k| k == "id" || k.as_str().is_some_and(|k| provision[k] == "email")),
                "{name}: unique profile keys must include id or a provisioned email."
            );
        }
        ensure!(
            kind == "shared" || owner == "id" || listed(columns, owner),
            "{name}: unique keys must include the row owner."
        );
    }
    let mut seen = HashSet::new();
    for r in refs {
        let parent_name = field(r, "table");
        let parent = tables.get(parent_name).with_context(|| {
            format!(
                "{name}: the parent table must also be governed. Check {}",
                r["table"]
            )
        })?;
        let target = scope(parent);
        let key = field(r, "column");
        let owns = key == owner;
        let protected = table["protectedRead"] == true;
        let parent_protected = parent["protectedRead"] == true;
        ensure!(
            (protected || !parent_protected)
                && (!protected || kind != "parent" || !owns || parent_protected),
            "{name}: incompatible protectedRead settings for foreign key to {parent_name}."
        );
        let ty = |t: &Value, k: &str| column(t, k).map(|c| c["type"].clone());
        let compatible = if owns {
            (kind == "parent" && matches!(target, "user" | "mapped"))
                || (kind == "mapped" && target == "mapped" && parent["owner"] == "id")
        } else {
            target == "shared"
                || (matches!(kind, "user" | "mapped")
                    && kind == target
                    && parent["owner"] != "id"
                    && ty(table, owner) == ty(parent, field(parent, "owner")))
        };
        ensure!(
            compatible && key != "id" && seen.insert(key) && ty(table, key) == ty(parent, "id"),
            "{name}.{}: incompatible foreign key to {parent_name}. Check types, scope and ownership.",
            r["column"]
        );
    }
    Ok(())
}
