use super::{array, field};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{collections::HashSet, fs, path::Path};

pub fn load(project: &Path, file: &Path, contract: &Value) -> Result<Value> {
    let stat = fs::symlink_metadata(file)?;
    ensure!(
        stat.is_file()
            && stat.len() <= 65_536
            && !crate::platform::within(
                &dunce::canonicalize(project)?,
                &dunce::canonicalize(file)?
            ),
        "Provide a regular synthetic JSON file outside the project, up to 64 KiB."
    );
    let samples = serde_json::from_slice(&fs::read(file)?).context("Invalid local sample JSON.")?;
    validate(&samples, contract)?;
    println!("Prepared synthetic data for the first local deployment only.");
    Ok(samples)
}

pub fn validate(samples: &Value, contract: &Value) -> Result<()> {
    let groups = samples
        .as_object()
        .filter(|s| !s.is_empty() && contract["version"] == 2)
        .context("Use an object of synthetic row arrays for a version 2 policy.")?;
    let mut identity = false;
    for (name, rows) in groups {
        let table = &contract["tables"][name];
        let mapped = table["scope"] == "mapped" && table["owner"] == "id";
        ensure!(
            !mapped || table.get("provision").is_none(),
            "Automatic profiles must start empty. Link the development database again without a profile sample."
        );
        ensure!(
            (mapped || table["scope"] == "shared") && table["protectedRead"] != true,
            "Samples require ordinary read-only catalogs or mapped identity tables."
        );
        let rows = rows
            .as_array()
            .filter(|rows| (1..=20).contains(&rows.len()))
            .context("Supply 1 to 20 synthetic rows per table.")?;
        let mut ids = HashSet::new();
        for row in rows {
            ensure!(
                !row["id"].is_null()
                    && ids.insert(&row["id"])
                    && row.as_object().is_some_and(|m| m.keys().all(|k| k == "id"
                        || array(&table["select"])
                            .iter()
                            .chain(array(&table["importOnly"]))
                            .any(|col| col == k)))
                    && array(&table["columns"])
                        .iter()
                        .all(|c| c["required"] != true
                            || !c["default"].is_null()
                            || !row[field(c, "name")].is_null()),
                "{name}: provide distinct IDs and required fields using only readable or importOnly columns."
            );
        }
        if mapped {
            ensure!(
                !identity
                    && rows.len() == 1
                    && rows[0]["id"]
                        .as_u64()
                        .is_some_and(|n| (1..=9_007_199_254_740_991).contains(&n)),
                "Supply a single synthetic identity with a positive integer ID for the local developer."
            );
            identity = true;
        }
    }
    Ok(())
}
