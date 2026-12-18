//! Native ORM deployments accept bounded catalog facts and a column policy.
//! Never execute SQL, default expressions or identifiers from an ORM verbatim.
use std::collections::{BTreeMap, BTreeSet};

use rootcx_types::{AppManifest, EntityContract, FieldContract};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::data_types::FieldType;
use crate::{RuntimeError, manifest};

mod adoption;
pub(crate) use adoption::{adopt, seed};
mod install;
mod physical;
mod scope;
pub(crate) use install::{Change, apply, bootstrap, guarded, projection, revision};

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Contract {
    version: u8,
    tables: BTreeMap<String, Table>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    adoption: Option<Adoption>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Adoption {
    table: String,
    rows: u16,
    sha256: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Table {
    columns: Vec<Column>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scope: Option<Scope>,
    #[serde(
        default,
        rename = "protectedRead",
        skip_serializing_if = "Option::is_none"
    )]
    protected_read: Option<bool>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    owner: String,
    #[serde(default)]
    select: BTreeSet<String>,
    #[serde(default)]
    insert: BTreeSet<String>,
    #[serde(default)]
    update: BTreeSet<String>,
    #[serde(default)]
    delete: bool,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    indexes: BTreeSet<Index>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    references: BTreeSet<Reference>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Scope {
    User,
    Mapped,
    Parent,
    Shared,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
struct Index {
    unique: bool,
    columns: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
struct Reference {
    column: String,
    table: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Column {
    name: String,
    #[serde(rename = "type")]
    sql_type: String,
    required: bool,
    default: Option<String>,
    #[serde(default, rename = "enumName", skip_serializing_if = "Option::is_none")]
    enum_name: Option<String>,
    #[serde(default, rename = "enumValues", skip_serializing_if = "Vec::is_empty")]
    enum_values: Vec<String>,
}

fn invalid(reason: impl Into<String>) -> RuntimeError {
    RuntimeError::Invalid(reason.into())
}

fn varchar(ty: &str) -> bool {
    ty.strip_prefix("character varying(")
        .and_then(|v| v.strip_suffix(')'))
        .and_then(|v| v.parse::<u32>().ok())
        .is_some_and(|n| (1..=10485760).contains(&n) && ty == format!("character varying({n})"))
}

fn timestamp(ty: &str) -> bool {
    let Some(prefix) = ty
        .strip_suffix(" with time zone")
        .or_else(|| ty.strip_suffix(" without time zone"))
    else {
        return false;
    };
    prefix == "timestamp" || (0..=6).any(|n| prefix == format!("timestamp({n})"))
}

impl Column {
    fn field(&self, owner: bool, sensitive: bool) -> Result<FieldContract, RuntimeError> {
        manifest::validate_new_ident(&self.name.to_ascii_lowercase(), "column")?;
        let mut field = FieldContract {
            name: self.name.clone(),
            required: self.required,
            owner,
            sensitive,
            ..Default::default()
        };
        let ty = self.sql_type.as_str();
        field.field_type = match ty {
            "text" | "uuid" | "boolean" | "date" => ty,
            "text[]" => "[text]",
            "enum" => {
                self.validate_enum()?;
                "text"
            }
            "smallint" | "integer" | "bigint" => "number",
            "character varying" => "text",
            _ if varchar(ty) => "text",
            _ if timestamp(ty) => "timestamp",
            "jsonb" => "json",
            "double precision" => "number",
            "numeric" => "decimal",
            _ if ty.starts_with("numeric(") && ty.ends_with(')') => {
                let (p, s) = ty[8..ty.len() - 1]
                    .split_once(',')
                    .ok_or_else(|| invalid("invalid numeric type"))?;
                field.precision = Some(p.parse().map_err(|_| invalid("invalid precision"))?);
                field.scale = Some(s.parse().map_err(|_| invalid("invalid scale"))?);
                if ty
                    != format!(
                        "numeric({},{})",
                        field.precision.unwrap(),
                        field.scale.unwrap()
                    )
                {
                    return Err(invalid("noncanonical numeric type"));
                }
                "decimal"
            }
            _ => return Err(invalid(format!("unsupported type on {}", self.name))),
        }
        .into();
        if self.name == "id" {
            if !self.required
                || owner
                || !(ty == "uuid"
                    || (matches!(ty, "integer" | "bigint")
                        && self.default.as_deref() == Some("identity")))
            {
                return Err(invalid("expected a UUID or generated integer/bigint id"));
            }
            field.is_primary_key = Some(true);
        }
        if owner && (!matches!(ty, "uuid" | "text") || !self.required || self.default.is_some()) {
            return Err(invalid("ownership requires a non-null UUID or text column"));
        }
        match (self.name.as_str(), ty, self.default.as_deref()) {
            (_, _, None)
            | ("id", "uuid", Some("uuid"))
            | ("id", "integer" | "bigint", Some("identity")) => {}
            (_, "enum", Some(label)) => field.default_value = Some(json!(label)),
            (_, _, Some("now")) if timestamp(ty) => field.default_value = Some(json!("now()")),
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
        names.insert("id".into());
        if !self.owner.is_empty() {
            names.insert(self.owner.clone());
        }
        names
    }
    fn entity(&self, name: &str) -> Result<EntityContract, RuntimeError> {
        manifest::validate_new_ident(name, "table")?;
        if self.columns.len() > 200 {
            return Err(invalid("too many columns"));
        }
        self.check_scope()?;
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
            let user = col.name == self.owner && self.scope.unwrap_or(Scope::User) == Scope::User;
            fields.push(col.field(user, !readable.contains(&col.name))?);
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
        if old.protected_read == Some(true) && self.protected_read != Some(true) {
            return Err(invalid(
                "cannot remove protected reads in a schema revision",
            ));
        }
        if !old.indexes.is_subset(&self.indexes) || !old.references.is_subset(&self.references) {
            return Err(invalid(
                "cannot drop an index or relationship during schema import",
            ));
        }
        if self.owner != old.owner
            || self.scope.unwrap_or(Scope::User) != old.scope.unwrap_or(Scope::User)
        {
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
        if !matches!(self.version, 1 | 2)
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
        self.enums()?;
        for (name, table) in &self.tables {
            if (self.version == 2) != table.scope.is_some() {
                return Err(invalid(
                    "an explicit scope is required only in contract version 2",
                ));
            }
            if table.columns.windows(2).any(|p| p[0].name >= p[1].name) {
                return Err(invalid("expected unique columns sorted by name"));
            }
            manifest.data_contract.push(table.entity(name)?);
            table.check_relations(self)?;
        }
        if let Some(batch) = &self.adoption {
            if !(1..=500).contains(&batch.rows)
                || batch.sha256.len() != 64
                || !batch
                    .sha256
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                || self.tables.get(&batch.table).is_none_or(|t| {
                    !t.seedable()
                        && (t.insert.is_empty() || t.scope == Some(Scope::Parent))
                })
            {
                return Err(invalid(
                    "expected a bounded batch for a user-owned table or read-only catalog",
                ));
            }
        }
        manifest::validate_manifest_names(&manifest, self.version == 2)?;
        Ok(manifest)
    }

    pub(crate) fn extends(&self, previous: &Self) -> Result<(), RuntimeError> {
        if self.version < previous.version {
            return Err(invalid("cannot downgrade row protection"));
        }
        for (name, old) in &previous.tables {
            self.tables
                .get(name)
                .ok_or_else(|| invalid(format!("cannot remove {name} during schema import")))?
                .extends(old)?;
        }
        Ok(())
    }

    pub(crate) fn collections(&self) -> Value {
        Value::Array(self.tables.iter().map(|(name,t)| {
            let mut item = json!({
                "entity":name,"select":t.readable(),"insert":t.insert,"update":t.update,"delete":t.delete
            });
            if let Some(scope) = t.scope {
                item["scope"] = json!(scope);
                if t.protected_read == Some(true) {
                    item["protectedRead"] = json!(true);
                }
                if scope != Scope::Shared {
                    item["owner"] = json!(t.owner);
                }
            }
            item
        }).collect())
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
            serde_json::to_vec(&(
                format!("goverun.pg.v{}", self.version),
                app,
                digest,
                parent,
                request,
                actor,
                self,
            ))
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
    fn legacy_contracts_may_adopt_only_the_matching_stricter_scope() {
        let old = contract();
        let mut next = old.clone();
        next.version = 2;
        assert!(next.manifest("expenses").is_err());
        next.tables.get_mut("reports").unwrap().scope = Some(Scope::User);
        next.manifest("expenses").unwrap();
        next.extends(&old).unwrap();
        assert!(old.extends(&next).is_err());
        next.tables.get_mut("reports").unwrap().scope = Some(Scope::Shared);
        next.tables.get_mut("reports").unwrap().owner.clear();
        next.tables.get_mut("reports").unwrap().update.clear();
        next.manifest("expenses").unwrap();
        assert!(next.extends(&old).is_err());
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
                enum_name: None,
                enum_values: Vec::new(),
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
        for kind in [
            "int4",
            "text;",
            "numeric(3,4)",
            "serial",
            "numeric(01,0)",
            "character varying(0)",
            "character varying(4)[]",
            "timestamp(7) with time zone",
            "bigint default 1",
        ] {
            let mut c = contract();
            c.tables.get_mut("reports").unwrap().columns[0].sql_type = kind.into();
            assert!(c.manifest("expenses").is_err());
        }
        let mut c = contract();
        c.tables.get_mut("reports").unwrap().columns[0].required = true;
        assert!(c.extends(&contract()).is_err());
        assert!(c.manifest("core").is_err());
    }

    #[test]
    fn only_protected_relationships_can_be_proposed() {
        let baseline = contract();
        let mut valid = baseline.clone();
        let table = valid.tables.get_mut("reports").unwrap();
        table.indexes.insert(Index {
            unique: true,
            columns: vec!["employee_id".into(), "title".into()],
        });
        table.columns.insert(
            3,
            Column {
                name: "parent_id".into(),
                sql_type: "uuid".into(),
                required: false,
                default: None,
                enum_name: None,
                enum_values: Vec::new(),
            },
        );
        table.references.insert(Reference {
            column: "parent_id".into(),
            table: "reports".into(),
        });
        valid.manifest("expenses").unwrap();
        valid.extends(&baseline).unwrap();
        let mut changed = valid.clone();
        changed
            .tables
            .get_mut("reports")
            .unwrap()
            .references
            .clear();
        assert!(changed.extends(&valid).is_err());
        for index in [
            vec!["title"],
            vec!["employee_id", "missing"],
            vec!["employee_id", "employee_id"],
        ] {
            let mut changed = valid.clone();
            changed
                .tables
                .get_mut("reports")
                .unwrap()
                .indexes
                .insert(Index {
                    unique: true,
                    columns: index.into_iter().map(String::from).collect(),
                });
            assert!(changed.manifest("expenses").is_err());
        }
        for (column, parent) in [
            ("employee_id", "reports"),
            ("id", "reports"),
            ("title", "reports"),
            ("parent_id", "unknown"),
        ] {
            let mut changed = valid.clone();
            changed.tables.get_mut("reports").unwrap().references = BTreeSet::from([Reference {
                column: column.into(),
                table: parent.into(),
            }]);
            assert!(changed.manifest("expenses").is_err());
        }
        let mut raw = json!(baseline);
        raw["tables"]["reports"]["sql"] = json!("untrusted");
        assert!(serde_json::from_value::<Contract>(raw).is_err());
    }
}
