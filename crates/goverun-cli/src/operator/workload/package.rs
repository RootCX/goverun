//! Validate all data that can select SQL identifiers before the first write.
//! Only the response to Core's apply operation can introduce ORM scopes.
use crate::project::identifier;
use anyhow::{Context, Result, bail, ensure};
use indexmap::IndexMap;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};
use uuid::Uuid;

pub(super) fn app_name(name: &str) -> bool {
    name.len() <= 41 && identifier(name)
}

fn column(name: &str, mixed: bool) -> bool {
    identifier(name) || (mixed && identifier(&name.to_ascii_lowercase()))
}

#[derive(Deserialize)]
pub(super) struct Callback {
    pub method: String,
    pub entity: String,
    pub field: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Workload {
    pub image: String,
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default)]
    pub arguments: Vec<String>,
    #[serde(default)]
    pub callbacks: Vec<Callback>,
    #[serde(default)]
    collections: Vec<Value>,
}

pub(super) struct Package {
    pub app: String,
    pub manifest: Value,
    pub workload: Workload,
    pub image_only: bool,
    pub grants: Grants,
    pub policy: Option<Value>,
}

impl Package {
    pub fn load(dir: &Path, policy: Option<&Path>) -> Result<Self> {
        let source = dir.join("manifest.json");
        let has_manifest = source.try_exists()?;
        let manifest: Value = if has_manifest {
            serde_json::from_slice(&fs::read(source)?).context("Invalid manifest.json.")?
        } else {
            let app = std::path::absolute(dir)?
                .file_name()
                .context("Expected an application directory.")?
                .to_string_lossy()
                .replace('-', "_");
            json!({"appId":app,"name":app,"version":"1.0.0","dataContract":[]})
        };
        let app = manifest["appId"]
            .as_str()
            .filter(|s| app_name(s))
            .context("Invalid application identifier.")?
            .to_owned();
        ensure!(
            !app.starts_with("pg_")
                && !matches!(
                    app.as_str(),
                    "core"
                        | "postgres"
                        | "rootcx"
                        | "pooled"
                        | "public"
                        | "information_schema"
                        | "rootcx_system"
                        | "rootcx_ext"
                        | "cron"
                        | "pgmq"
                ),
            "Reserved application."
        );
        let raw: Value = serde_json::from_slice(
            &fs::read(dir.join("workload.json")).context("Missing workload.json.")?,
        )
        .context("Invalid workload.json.")?;
        let image_only = !has_manifest
            && raw
                .as_object()
                .is_some_and(|o| o.len() == 1 && o.contains_key("image"));
        let workload: Workload = serde_json::from_value(raw).context("Invalid workload fields.")?;
        ensure!(!workload.image.is_empty(), "Missing application image.");
        let grants = projections(&manifest, &workload.collections, false)?;
        let mut methods = BTreeSet::new();
        let method = Regex::new(r"^(?:[A-Za-z][A-Za-z0-9_]{0,62}|@job)$")?;
        for c in &workload.callbacks {
            ensure!(
                method.is_match(&c.method)
                    && methods.insert(&c.method)
                    && grants
                        .get(&c.entity)
                        .is_some_and(|g| g.update.contains(&c.field)),
                "Invalid callback projection."
            );
        }
        let policy = policy
            .map(|p| -> Result<Value> {
                let v =
                    serde_json::from_slice(&fs::read(p)?).context("Invalid direct API policy.")?;
                direct_policy(&v)?;
                ensure!(
                    !grants.is_empty(),
                    "Direct API requires a governed data contract."
                );
                Ok(v)
            })
            .transpose()?;
        Ok(Self {
            app,
            manifest,
            workload,
            image_only,
            grants,
            policy,
        })
    }

    pub fn reviewed(&mut self, response: &Value, id: Uuid) -> Result<()> {
        ensure!(
            response["appId"] == self.app
                && response["revision"]
                    .as_str()
                    .and_then(|v| Uuid::parse_str(v).ok())
                    == Some(id),
            "Unexpected revision."
        );
        self.grants = projections(
            response,
            response["collections"]
                .as_array()
                .context("Missing reviewed collections.")?,
            true,
        )?;
        Ok(())
    }
}

fn direct_policy(policy: &Value) -> Result<()> {
    let routes = policy
        .as_object()
        .filter(|r| !r.is_empty())
        .context("Expected an operator policy by method and application path.")?;
    let route = Regex::new(r"^(GET|POST|PUT|PATCH|DELETE) [a-zA-Z0-9_-]+(?:/[a-zA-Z0-9_-]+)*$")?;
    let permission = Regex::new(
        r"^(?:tool:(?:query_data|list_actions|describe_app)|app:[a-z][a-z0-9_]*:(?:invoke|files:read:(?:own|\*)|[a-z][a-z0-9_]*\.read(?:\.own)?))$",
    )?;
    for (path, rule) in routes {
        ensure!(route.is_match(path), "Invalid delegated route.");
        let rule = rule.as_object().context("Unknown direct service rule.")?;
        for (field, items) in rule {
            if field == "files" {
                ensure!(items.is_boolean(), "Files must be boolean.");
                continue;
            }
            ensure!(
                matches!(
                    field.as_str(),
                    "permissions" | "agents" | "workflows" | "tools"
                ),
                "Unknown direct service rule."
            );
            for value in items.as_array().context("Expected a list of strings.")? {
                let item = value.as_str().context("Expected a list of strings.")?;
                match field.as_str() {
                    "agents" => ensure!(app_name(item), "Invalid agent identifier."),
                    "workflows" => ensure!(Uuid::parse_str(item).is_ok(), "Invalid workflow ID."),
                    "tools" => ensure!(
                        matches!(item, "list_actions" | "describe_app"),
                        "Unsupported delegated tool."
                    ),
                    _ => ensure!(
                        permission.is_match(item),
                        "Delegation requires explicit read or invoke permissions."
                    ),
                }
            }
        }
    }
    Ok(())
}

#[derive(Deserialize, Debug, PartialEq)]
pub(super) struct Grant {
    pub select: Vec<String>,
    #[serde(default)]
    pub update: Vec<String>,
    #[serde(default)]
    pub insert: Vec<String>,
    #[serde(default)]
    pub delete: bool,
}
pub(super) type Grants = IndexMap<String, Grant>;
type Fields<'a> = BTreeMap<&'a str, &'a Value>;

fn owner<'a>(item: &'a Value, fields: &Fields<'a>, grant: &Grant) -> Result<Option<&'a str>> {
    let owners = fields
        .iter()
        .filter(|(_, f)| f["owner"] == true)
        .collect::<Vec<_>>();
    let scope = match item.get("scope") {
        None => "user",
        Some(s) => s.as_str().context("Invalid scope.")?,
    };
    if scope == "user" {
        let [(name, field)] = owners.as_slice() else {
            bail!("One user owner is required.")
        };
        ensure!(
            field["type"] == "uuid"
                || field["type"] == "text"
                || (field["type"] == "entity_link"
                    && field["references"] == json!({"entity":"core:users","field":"id"})),
            "Ownership must identify a user."
        );
        if item.get("scope").is_none() {
            return Ok(Some(name));
        }
        ensure!(
            item["owner"].as_str() == Some(name),
            "Incorrect user owner."
        );
    } else {
        ensure!(owners.is_empty(), "Conflicting ownership rules.");
        if scope == "shared" {
            ensure!(
                item.get("owner").is_none(),
                "Shared tables cannot have an owner."
            );
            return Ok(None);
        }
        ensure!(matches!(scope, "mapped" | "parent"), "Invalid scope.");
    }
    let name = item["owner"]
        .as_str()
        .filter(|s| column(s, true))
        .context("Invalid owner.")?;
    let field = fields.get(name).context("Unknown owner.")?;
    ensure!(
        field["required"] == true && grant.select.iter().any(|s| s == name),
        "A readable non-null owner is required."
    );
    ensure!(
        scope != "mapped" || field["type"] == "number",
        "A numeric mapped owner is required."
    );
    ensure!(scope != "parent" || name != "id", "Expected a parent key.");
    Ok(Some(name))
}

fn projection(item: &Value, table: &Value, reviewed: bool) -> Result<Grant> {
    let scoped = reviewed && item.get("scope").is_some();
    let provision = scoped
        && item["scope"] == "mapped"
        && item["owner"] == "id"
        && item["protectedRead"] != true
        && item["provision"].is_object();
    for key in item.as_object().context("Invalid projection.")?.keys() {
        ensure!(
            matches!(
                key.as_str(),
                "entity" | "select" | "update" | "insert" | "delete"
            ) || (scoped && matches!(key.as_str(), "scope" | "owner" | "protectedRead"))
                || (provision && key == "provision"),
            "Unknown projection field."
        );
    }
    let canonical = |value: &Value| value.is_null() || value == false || value == "";
    ensure!(
        canonical(&table["derivedFrom"]) && canonical(&table["share"]),
        "A canonical table is required."
    );
    let mut fields = Fields::new();
    for field in table["fields"].as_array().context("Missing fields.")? {
        let name = field["name"].as_str().context("Invalid field.")?;
        ensure!(fields.insert(name, field).is_none(), "Duplicate field.");
        for key in ["sensitive", "required", "owner"] {
            ensure!(
                field[key].is_null() || field[key].is_boolean(),
                "Invalid field flag."
            );
        }
    }
    let mut grant: Grant = serde_json::from_value(item.clone()).context("Invalid projection.")?;
    ensure!(!grant.select.is_empty(), "Invalid projection.");
    for names in [&grant.select, &grant.insert, &grant.update] {
        let mut seen = BTreeSet::new();
        for name in names {
            ensure!(column(name, scoped), "Invalid column identifier.");
            ensure!(seen.insert(name), "Duplicate column.");
        }
    }
    let owner = owner(item, &fields, &grant)?;
    let protected = match item.get("protectedRead") {
        None => false,
        Some(v) => v.as_bool().context("Invalid protectedRead.")?,
    };
    if protected || owner.is_none() || owner == Some("id") {
        ensure!(
            grant.update.is_empty() && grant.insert.is_empty() && !grant.delete,
            "Protected, shared and mapped identity projections are read-only."
        );
    }
    if reviewed && !grant.insert.is_empty() {
        ensure!(
            grant.insert.iter().any(|n| Some(n.as_str()) == owner)
                && grant.insert.iter().all(|n| grant.select.contains(n)),
            "Insert requires readable columns and owner."
        );
    }
    let allowed = |n: &str| fields.get(n).is_some_and(|f| f["sensitive"] != true);
    let clock = |n: &str| matches!(n, "created_at" | "updated_at");
    let writable = |n: &str| {
        allowed(n)
            && n != "id"
            && (!clock(n)
                || (scoped
                    && fields[n]["type"] == "timestamp"
                    && fields[n]["default_value"].is_null()))
    };
    ensure!(
        grant.select.iter().all(|n| n == "id" || allowed(n))
            && grant.update.iter().all(|n| grant.select.contains(n)
                && writable(n)
                && Some(n.as_str()) != owner
                && n != "created_at"),
        "Invalid column grant."
    );
    ensure!(
        grant.insert.iter().all(|n| writable(n)),
        "Invalid insert column."
    );
    if !grant.insert.is_empty() {
        for n in ["created_at", "updated_at"] {
            ensure!(
                !writable(n)
                    || fields[n]["required"] != true
                    || grant.insert.iter().any(|v| v == n),
                "Missing required timestamp."
            );
        }
    }
    if protected {
        grant.select.clear();
    }
    Ok(grant)
}

fn projections(manifest: &Value, items: &[Value], reviewed: bool) -> Result<Grants> {
    let mut tables = BTreeMap::new();
    for table in manifest["dataContract"]
        .as_array()
        .context("Missing data contract.")?
    {
        let entity = table["entityName"]
            .as_str()
            .context("Missing entity name.")?;
        ensure!(tables.insert(entity, table).is_none(), "Duplicate entity.");
    }
    let mut grants = Grants::new();
    for item in items {
        let entity = item["entity"]
            .as_str()
            .filter(|s| identifier(s))
            .context("Invalid entity identifier.")?;
        let table = tables.get(entity).context("Unknown entity.")?;
        let grant = projection(item, table, reviewed)?;
        ensure!(
            grants.insert(entity.to_owned(), grant).is_none(),
            "A canonical table is required."
        );
    }
    ensure!(
        !grants.is_empty() || tables.is_empty(),
        "A data contract requires at least one approved projection."
    );
    ensure!(
        !reviewed || (!grants.is_empty() && grants.len() == tables.len()),
        "Each reviewed table requires an approved projection."
    );
    Ok(grants)
}

#[cfg(test)]
#[path = "package_tests.rs"]
mod tests;
