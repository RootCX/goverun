mod catalog;
mod policy;
pub mod postgres;
pub mod samples;
pub mod source;
#[cfg(test)]
mod tests;

use crate::{
    args::Args,
    project::{app_id, directory_id, identifier, policy as read_policy},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use source::Source;
use std::{collections::HashMap, fs, io::Write, path::Path};

const BEGIN: &str = include_str!("begin.sql");
const CATALOG: &str = include_str!("catalog.sql");

fn array(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}
fn field<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}
fn column<'a>(table: &'a Value, name: &str) -> Option<&'a Value> {
    array(&table["columns"]).iter().find(|c| c["name"] == name)
}
fn scope(table: &Value) -> &str {
    table["scope"].as_str().unwrap_or("user")
}
fn history(name: &str) -> bool {
    matches!(
        name,
        "alembic_version" | "flyway_schema_history" | "schema_migrations" | "_prisma_migrations"
    )
}

fn draft(dir: &Path, app: &str, schema: &str, catalog: &Value, only: bool) -> Result<()> {
    ensure!(
        !dir.join("manifest.json").try_exists()?,
        "Use either manifest.json or governance.json for the same project."
    );
    let mut tables = json!({});
    let mut ambiguous = false;
    for (name, table) in catalog.as_object().context("Invalid catalog.")? {
        if history(name) {
            continue;
        }
        if !identifier(name) {
            eprintln!(
                "Skipped {}. Table names require lowercase letters, digits and underscores.",
                json!(name)
            );
            continue;
        }
        if let Err(e) = catalog::check(table, true) {
            eprintln!("Skipped {}. {e}", json!(name));
            continue;
        }
        let columns = array(&table["columns"]);
        let owners: Vec<_> = columns
            .iter()
            .filter(|c| {
                matches!(field(c, "type"), "uuid" | "text")
                    && c["required"] == true
                    && matches!(field(c, "name"), "user_id" | "employee_id" | "owner_id")
            })
            .collect();
        let owner = if owners.len() == 1 {
            field(owners[0], "name")
        } else {
            ambiguous = true;
            ""
        };
        tables[name] = json!({"scope":if owner.is_empty(){""}else{"user"},"owner":owner,"select":[],"insert":[],"update":[],"delete":false});
        if only {
            println!("{name} {table}");
            continue;
        }
        println!(
            "{name}   {}",
            columns
                .iter()
                .map(|c| field(c, "name"))
                .collect::<Vec<_>>()
                .join("  ")
        );
        for reference in array(&table["references"]) {
            println!(
                "  {} → {}.id",
                field(reference, "column"),
                reference["table"]
            );
        }
    }
    ensure!(
        tables.as_object().is_some_and(|m| !m.is_empty()),
        "No supported tables. Use an ordinary table with a UUID or generated integer id primary key."
    );
    if only {
        return Ok(());
    }
    let mut file = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        file.mode(0o600);
    }
    let mut file = file
        .write(true)
        .create_new(true)
        .open(dir.join("governance.json"))?;
    writeln!(
        file,
        "{:#}",
        json!({"version":2,"appId":app,"schema":schema,"tables":tables})
    )?;
    println!(
        "Review governance.json. Confirm each scope and owner, then list permitted columns. Only id and owner are implicit."
    );
    if ambiguous {
        println!(
            "Choose user (UUID/text), mapped (linked integer), parent (private foreign key) or shared (read-only, omit owner). No scope is inferred for ambiguous tables."
        );
    }
    Ok(())
}

pub fn snapshot(input: &Value, catalog: &Value, verbose: bool) -> Result<Value> {
    let version = input["version"].as_u64().unwrap_or(1);
    let grants = input["tables"]
        .as_object()
        .context("Invalid governance.json.")?;
    let mut tables = json!({});
    let mut enums = HashMap::new();
    let mut profile = None;
    for (name, rules) in grants {
        let table = &catalog[name];
        ensure!(
            identifier(name) && !array(&table["columns"]).is_empty(),
            "Missing governed table {}",
            json!(name)
        );
        if let Err(e) = catalog::check(table, version == 2) {
            bail!("{name} requires review. {e}");
        }
        policy::validate(name, rules, table, version == 2)?;
        for col in array(&table["columns"])
            .iter()
            .filter(|c| c["type"] == "enum")
        {
            let key = field(col, "enumName");
            let values = &col["enumValues"];
            ensure!(
                !grants.contains_key(key) && enums.insert(key, values).is_none_or(|v| v == values),
                "{name}: conflicting enum declaration {key}"
            );
        }
        if rules.get("provision").is_some() {
            ensure!(
                profile.is_none(),
                "Use provision on only one mapped identity table."
            );
            profile = Some(name.as_str());
        }
        let mut result = rules.clone();
        for key in ["columns", "indexes", "references"] {
            result[key] = table.get(key).cloned().unwrap_or_else(|| json!([]));
        }
        tables[name] = result;
        if verbose {
            println!(
                "Inspected {name} · {} columns · {}",
                array(&table["columns"]).len(),
                scope(rules)
            );
        }
    }
    ensure!(
        (1..=40).contains(&grants.len()),
        "Choose 1 to 40 tables in governance.json."
    );
    ensure!(
        enums.len() <= 64,
        "Use at most 64 native enums in the governed schema."
    );
    for name in grants.keys() {
        policy::validate_keys(name, &tables[name], &tables, profile)?;
    }
    if verbose && let Some(p) = profile {
        println!("Automatic private profiles on first authorized use · {p}");
    }
    for name in catalog.as_object().context("Invalid catalog.")?.keys() {
        if !grants.contains_key(name) && !history(name) {
            eprintln!("Excluded from deployment {}", json!(name));
        }
    }
    Ok(json!({"version":version,"tables":tables}))
}

pub fn contract(input: &Value, source: &Source, verbose: bool) -> Result<Value> {
    let schema = match input.get("schema") {
        None => "public",
        Some(s) => s.as_str().context("Invalid source schema.")?,
    };
    snapshot(input, &catalog::normalize(source.read(schema)?)?, verbose)
}

pub fn command(raw: &[String]) -> Result<()> {
    let args = Args::parse(
        raw,
        &["app", "schema", "compose", "sample"],
        &["link", "catalog"],
    )?;
    ensure!(
        args.positional.len() <= 1,
        "Use goverun --help for local inspection options."
    );
    let dir = dunce::canonicalize(args.positional.first().map_or(".", String::as_str))?;
    let policy = read_policy(&dir)?;
    let policy_app = policy.as_ref().and_then(|v| v["appId"].as_str());
    let inferred = directory_id(&dir);
    let app = app_id(args.get("app").or(policy_app).unwrap_or(&inferred), false)?;
    let policy_schema = policy
        .as_ref()
        .and_then(|v| v["schema"].as_str())
        .unwrap_or("public");
    let schema = args.get("schema").unwrap_or(policy_schema);
    ensure!(
        policy_app.is_none_or(|id| id == app && schema == policy_schema),
        "Inspect the same app and schema as governance.json."
    );
    ensure!(
        identifier(schema)
            && policy
                .as_ref()
                .is_none_or(|p| p.get("schema").is_none_or(Value::is_string)),
        "Invalid source schema."
    );
    let only = args.get("catalog").is_some();
    let link = args.get("link").is_some();
    let sample = args.get("sample");
    ensure!(
        !only || !link,
        "--catalog only reads metadata. Link after checking the policy."
    );
    ensure!(
        sample.is_none_or(|s| link && policy.is_some() && !s.is_empty()),
        "Use --sample FILE with --link after preparing governance.json."
    );
    let source = if let Some(service) = args.get("compose") {
        Source::compose(&dir, service, None)?
    } else if link {
        Source::Url(
            postgres::loopback_link(
                &std::env::var("GOVERUN_DEV_DATABASE_URL").unwrap_or_default(),
            )?
            .into(),
        )
    } else {
        match Source::local(&dir, &app)?.0 {
            Some(s) => s,
            None => Source::environment()?,
        }
    };
    let tables = catalog::normalize(source.read(schema)?)?;
    let mut samples = None;
    if let Some(policy) = policy.as_ref()
        && !only
    {
        let contract = snapshot(policy, &tables, true)?;
        if let Some(file) = sample {
            samples = Some(samples::load(&dir, Path::new(file), &contract)?);
        }
        println!("Checked the existing governance.json without changing it.");
    } else {
        draft(&dir, &app, schema, &tables, only)?;
    }
    if link {
        source.save(&dir, &app, samples)?;
    }
    Ok(())
}
