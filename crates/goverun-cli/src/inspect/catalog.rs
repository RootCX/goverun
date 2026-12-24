use super::{array, column, field};
use crate::project::identifier;
use anyhow::{Result, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::LazyLock;

pub fn clock(col: &Value) -> bool {
    matches!(field(col, "name"), "created_at" | "updated_at") && col["default"] == "now"
}

pub fn timestamp(t: &str) -> bool {
    static TIME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^timestamp(\([0-6]\))? (with|without) time zone$").unwrap());
    TIME.is_match(t)
}

fn labels(list: &Value) -> bool {
    static LABEL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_][A-Za-z0-9_ -]{0,62}$").unwrap());
    let mut seen = HashSet::new();
    list.as_array().is_some_and(|values| {
        (1..=128).contains(&values.len())
            && values.iter().all(|v| {
                v.as_str()
                    .is_some_and(|s| LABEL.is_match(s) && seen.insert(s))
            })
    })
}

fn allowed_values(col: &Value, check: &Value) -> Option<Value> {
    let name = col["name"].as_str()?;
    let id = check["identifier"].as_str()?;
    let expr = check["expression"].as_str()?;
    if col.get("allowedValues").is_some()
        || expr.len() > 16384
        || !(id == name || id == format!("\"{name}\""))
    {
        return None;
    }
    static LITERAL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("'([A-Za-z0-9_][A-Za-z0-9_ -]{0,62})'").unwrap());
    let values: Vec<_> = LITERAL
        .captures_iter(expr)
        .map(|m| m.get(1).unwrap().as_str())
        .collect();
    if !labels(&json!(values)) {
        return None;
    }
    let list = |ty: &str| {
        values
            .iter()
            .map(|s| format!("'{s}'::{ty}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let text = col["type"] == "text";
    let lhs = if text {
        id.to_owned()
    } else {
        format!("({id})::text")
    };
    // Match the complete PostgreSQL representation. Never export expressions.
    let items = list("text");
    let exact = expr == format!("({lhs} = ANY (ARRAY[{items}]))")
        || (!text
            && expr
                == format!(
                    "({lhs} = ANY ((ARRAY[{}])::text[]))",
                    list("character varying")
                ))
        || (values.len() == 1 && expr == format!("({lhs} = {items})"));
    exact.then(|| json!(values))
}

pub fn normalize(mut catalog: Value) -> Result<Value> {
    let Some(tables) = catalog.as_object_mut() else {
        anyhow::bail!("Invalid PostgreSQL catalog.");
    };
    for table in tables.values_mut() {
        let Some(object) = table.as_object_mut() else {
            anyhow::bail!("Invalid PostgreSQL catalog.");
        };
        let Some(checks) = object.shift_remove("checks") else {
            continue;
        };
        if object.get("unsupported").is_some_and(|v| v == true) {
            continue;
        }
        let Some(checks) = checks.as_array() else {
            anyhow::bail!("Invalid PostgreSQL catalog.");
        };
        for check in checks {
            let Some(col) = object
                .get_mut("columns")
                .and_then(Value::as_array_mut)
                .and_then(|cols| cols.iter_mut().find(|c| c["name"] == check["column"]))
            else {
                object.insert("unsupported".into(), json!(true));
                break;
            };
            if let Some(values) = allowed_values(col, check) {
                col["allowedValues"] = values;
            } else {
                object.insert("unsupported".into(), json!(true));
                break;
            }
        }
    }
    Ok(catalog)
}

fn valid_name(s: &str, v2: bool) -> bool {
    if v2 {
        identifier(&s.to_ascii_lowercase())
    } else {
        identifier(s)
    }
}

fn supported(col: &Value, v2: bool) -> bool {
    let name = field(col, "name");
    let typ = field(col, "type");
    let Some(req) = col["required"].as_bool() else {
        return false;
    };
    let Some(default) = col.get("default") else {
        return false;
    };
    if !valid_name(name, v2) {
        return false;
    }
    static VARCHAR: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^character varying(?:\(([1-9][0-9]*)\))?$").unwrap());
    static NUMERIC: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^numeric\(([1-9][0-9]*),(0|[1-9][0-9]*)\)$").unwrap());
    if let Some(allowed) = col.get("allowedValues")
        && (!v2 || !labels(allowed) || !(typ == "text" || VARCHAR.is_match(typ)))
    {
        return false;
    }
    if name == "id" {
        return req
            && ((typ == "uuid" && (default == "uuid" || default.is_null()))
                || (matches!(typ, "integer" | "bigint") && default == "identity"));
    }
    if matches!(name, "created_at" | "updated_at") {
        return (req && typ == "timestamp with time zone" && default == "now")
            || (v2 && timestamp(typ) && default.is_null());
    }
    if typ == "enum" {
        return v2
            && valid_name(field(col, "enumName"), true)
            && labels(&col["enumValues"])
            && (default.is_null() || array(&col["enumValues"]).contains(default));
    }
    if timestamp(typ) {
        return default.is_null() || default == "now";
    }
    if !default.is_null() && !(typ == "boolean" && (default == "true" || default == "false")) {
        return false;
    }
    if let Some(c) = VARCHAR.captures(typ) {
        return c
            .get(1)
            .is_none_or(|m| m.as_str().parse::<u32>().is_ok_and(|n| n <= 10_485_760));
    }
    if let Some(c) = NUMERIC.captures(typ) {
        return c[1]
            .parse::<u16>()
            .is_ok_and(|n| n <= 1000 && c[2].parse::<u16>().is_ok_and(|m| m <= n));
    }
    matches!(
        typ,
        "boolean"
            | "integer"
            | "bigint"
            | "smallint"
            | "text"
            | "text[]"
            | "date"
            | "uuid"
            | "numeric"
            | "jsonb"
            | "double precision"
    )
}

pub fn check(table: &Value, v2: bool) -> Result<()> {
    let columns = array(&table["columns"]);
    ensure!(
        table["unsupported"] != true && column(table, "id").is_some(),
        "Expected an ordinary table with an id primary key, plain btrees and non-cascading foreign keys to id. Check triggers, generated expressions, constraints and RLS."
    );
    let bad: Vec<_> = columns
        .iter()
        .filter(|c| !supported(c, v2))
        .map(|c| c["name"].to_string())
        .collect();
    ensure!(
        bad.is_empty(),
        "Check column types, names and defaults for {}.{}",
        bad.join(", "),
        if v2 {
            ""
        } else {
            " Use version 2 with explicit scopes for native enums and mixed-case fields."
        }
    );
    ensure!(
        columns.len() <= 200
            && array(&table["indexes"]).len() <= 32
            && array(&table["references"]).len() <= 16,
        "Use at most 200 columns, 32 secondary indexes and 16 foreign keys per table."
    );
    Ok(())
}
