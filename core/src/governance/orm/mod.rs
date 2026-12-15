//! Native ORM deployments accept bounded catalog facts and a column policy.
//! Never execute SQL, default expressions or identifiers from an ORM verbatim.
use std::collections::{BTreeMap, BTreeSet};

use rootcx_types::{AppManifest, EntityContract, FieldContract};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::data_types::FieldType;
use crate::{RuntimeError, manifest};

mod install;
pub(crate) use install::{Change, apply, bootstrap, guarded, projection, revision};

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Contract {
    version: u8,
    tables: BTreeMap<String, Table>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Table {
    columns: Vec<Column>,
    owner: String,
    #[serde(default)]
    select: BTreeSet<String>,
    #[serde(default)]
    insert: BTreeSet<String>,
    #[serde(default)]
    update: BTreeSet<String>,
    #[serde(default)]
    delete: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Column {
    name: String,
    #[serde(rename = "type")]
    sql_type: String,
    required: bool,
    default: Option<String>,
}

fn invalid(reason: impl Into<String>) -> RuntimeError {
    RuntimeError::Invalid(reason.into())
}

impl Column {
    fn field(&self, owner: bool, sensitive: bool) -> Result<FieldContract, RuntimeError> {
        manifest::validate_new_ident(&self.name, "column")?;
        let mut field = FieldContract {
            name: self.name.clone(),
            required: self.required,
            owner,
            sensitive,
            ..Default::default()
        };
        let ty = self.sql_type.as_str();
        field.field_type = match ty {
            "text" | "uuid" | "boolean" | "date" | "text[]" => ty,
            "timestamp with time zone" => "timestamp",
            "jsonb" => "json",
            "double precision" => "number",
            "numeric" => "decimal",
            _ if ty.starts_with("numeric(") && ty.ends_with(')') => {
                let (p, s) = ty[8..ty.len() - 1]
                    .split_once(',')
                    .ok_or_else(|| invalid("invalid numeric type"))?;
                field.precision = Some(p.parse().map_err(|_| invalid("invalid precision"))?);
                field.scale = Some(s.parse().map_err(|_| invalid("invalid scale"))?);
                "decimal"
            }
            _ => return Err(invalid(format!("unsupported type on {}", self.name))),
        }
        .into();
        if self.name == "id" {
            if ty != "uuid" || !self.required || owner {
                return Err(invalid("expected a UUID id primary key"));
            }
            field.is_primary_key = Some(true);
        }
        if owner && (ty != "uuid" || !self.required) {
            return Err(invalid("ownership requires a non-null UUID column"));
        }
        match (self.name.as_str(), ty, self.default.as_deref()) {
            (_, _, None) | ("id", "uuid", Some("uuid")) => {}
            (_, "boolean", Some(v @ ("true" | "false"))) => {
                field.default_value = Some(json!(v == "true"))
            }
            _ => return Err(invalid(format!("unsupported default on {}", self.name))),
        }
        FieldType::from_field(&field).map_err(invalid)?;
        Ok(field)
    }
}

impl Table {
    fn readable(&self) -> BTreeSet<String> {
        let mut names = self.select.clone();
        names.extend(["id".into(), self.owner.clone()]);
        names
    }
    fn entity(&self, name: &str) -> Result<EntityContract, RuntimeError> {
        manifest::validate_new_ident(name, "table")?;
        if self.columns.len() > 200 || self.owner == "id" || manifest::is_system_field(&self.owner)
        {
            return Err(invalid("invalid ownership or too many columns"));
        }
        let mut fields = Vec::new();
        let readable = self.readable();
        let mut names = BTreeSet::new();
        for col in &self.columns {
            if matches!(col.name.as_str(), "created_at" | "updated_at") {
                if col.sql_type != "timestamp with time zone"
                    || !col.required
                    || col.default.as_deref() != Some("now")
                {
                    return Err(invalid(
                        "system timestamps must be timestamptz NOT NULL DEFAULT now()",
                    ));
                }
                continue;
            }
            if !names.insert(col.name.clone()) {
                return Err(invalid("duplicate column"));
            }
            fields.push(col.field(col.name == self.owner, !readable.contains(&col.name))?);
        }
        if !readable.is_subset(&names)
            || !self.insert.is_subset(&readable)
            || !self.update.is_subset(&readable)
            || self.update.contains(&self.owner)
            || self.update.contains("id")
            || self.insert.contains("id")
            || (!self.insert.is_empty() && !self.insert.contains(&self.owner))
        {
            return Err(invalid(format!(
                "{name}: invalid grants, missing id or missing owner. Writes require readable columns and inserts require the owner."
            )));
        }
        if !self.insert.is_empty()
            && fields.iter().any(|f| {
                f.name != "id"
                    && f.required
                    && f.default_value.is_none()
                    && !self.insert.contains(&f.name)
            })
        {
            return Err(invalid(format!(
                "{name}: an insert would omit a required field"
            )));
        }
        Ok(EntityContract {
            entity_name: name.into(),
            fields,
            ..Default::default()
        })
    }

    fn extends(&self, old: &Self) -> Result<(), RuntimeError> {
        if self.owner != old.owner {
            return Err(invalid("ownership change requires a separate data review"));
        }
        if !old.columns.iter().all(|c| self.columns.contains(c)) {
            return Err(invalid(
                "missing, renamed or altered column. No destructive changes are inferred",
            ));
        }
        if self
            .columns
            .iter()
            .any(|c| !old.columns.contains(c) && (c.required || c.default.is_some()))
        {
            return Err(invalid(
                "add a nullable column without a default before backfilling data",
            ));
        }
        Ok(())
    }
}

impl Contract {
    pub(crate) fn manifest(&self, app: &str) -> Result<AppManifest, RuntimeError> {
        manifest::validate_app_id(app)?;
        if self.version != 1
            || self.tables.is_empty()
            || self.tables.len() > 40
            || app.len() > 31
            || matches!(app, "core" | "postgres" | "rootcx" | "control" | "operator")
        {
            return Err(invalid("invalid app, contract version or number of tables"));
        }
        let mut manifest: AppManifest =
            serde_json::from_value(json!({"appId":app,"name":app,"version":"1.0.0"}))
                .map_err(|e| invalid(e.to_string()))?;
        for (name, table) in &self.tables {
            if table.columns.windows(2).any(|p| p[0].name >= p[1].name) {
                return Err(invalid("expected unique columns sorted by name"));
            }
            manifest.data_contract.push(table.entity(name)?);
        }
        manifest::validate_manifest(&manifest)?;
        Ok(manifest)
    }

    pub(crate) fn extends(&self, previous: &Self) -> Result<(), RuntimeError> {
        for (name, old) in &previous.tables {
            self.tables
                .get(name)
                .ok_or_else(|| invalid(format!("cannot remove {name} during schema import")))?
                .extends(old)?;
        }
        Ok(())
    }

    pub(crate) fn collections(&self) -> Value {
        Value::Array(self.tables.iter().map(|(name,t)| json!({
            "entity":name,"select":t.readable(),"insert":t.insert,"update":t.update,"delete":t.delete
        })).collect())
    }

    pub(crate) fn hash(
        &self,
        app: &str,
        digest: &str,
        parent: Option<uuid::Uuid>,
        request: uuid::Uuid,
        actor: uuid::Uuid,
    ) -> String {
        hex::encode(Sha256::digest(
            serde_json::to_vec(&("goverun.pg.v1", app, digest, parent, request, actor, self))
                .expect("serializable contract"),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn contract() -> Contract {
        serde_json::from_value(json!({"version":1,"tables":{"reports":{"owner":"employee_id","select":["title"],"update":["title"],"columns":[
            {"name":"amount","type":"numeric(12,2)","required":false},{"name":"employee_id","type":"uuid","required":true},
            {"name":"id","type":"uuid","required":true},{"name":"title","type":"text","required":true}
        ]}}})).unwrap()
    }
    #[test]
    fn projections_and_changes_are_explicit() {
        let c = contract();
        let m = c.manifest("expenses").unwrap();
        assert!(m.data_contract[0].fields[0].sensitive);
        let mut next = c.clone();
        next.tables.get_mut("reports").unwrap().columns.insert(
            1,
            Column {
                name: "currency".into(),
                sql_type: "text".into(),
                required: false,
                default: None,
            },
        );
        next.extends(&c).unwrap();
        assert!(c.extends(&next).is_err());
        assert!(next.manifest("expenses").unwrap().data_contract[0].fields[1].sensitive);
        next.tables
            .get_mut("reports")
            .unwrap()
            .update
            .insert("employee_id".into());
        assert!(next.manifest("expenses").is_err());
    }
    #[test]
    fn reject_untrusted_fragments_and_incompatible_changes() {
        for kind in ["int4", "text;", "numeric(3,4)", "serial"] {
            let mut c = contract();
            c.tables.get_mut("reports").unwrap().columns[0].sql_type = kind.into();
            assert!(c.manifest("expenses").is_err());
        }
        let mut c = contract();
        c.tables.get_mut("reports").unwrap().columns[0].required = true;
        assert!(c.extends(&contract()).is_err());
        assert!(c.manifest("core").is_err());
    }
}
