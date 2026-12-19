//! Build PostgreSQL objects only from a validated, bounded catalog contract.
//! Logical fields drive authorization. They never decide physical precision.
use super::{Column, Contract, Index, Reference, Scope, Table, invalid, varchar};
use crate::{
    RuntimeError,
    manifest::{self, quote_ident as q, quote_literal as lit},
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

impl Column {
    pub(super) fn validate_enum(&self) -> Result<(), RuntimeError> {
        let name = self
            .enum_name
            .as_deref()
            .ok_or_else(|| invalid("missing enum name"))?;
        manifest::validate_new_ident(&name.to_ascii_lowercase(), "enum")?;
        Self::validate_labels(&self.enum_values)?;
        if self
            .default
            .as_ref()
            .is_some_and(|v| !self.enum_values.contains(v))
        {
            return Err(invalid("invalid enum default"));
        }
        Ok(())
    }

    fn validate_labels(labels: &[String]) -> Result<(), RuntimeError> {
        if !(1..=128).contains(&labels.len())
            || labels.iter().collect::<BTreeSet<_>>().len() != labels.len()
            || labels.iter().any(|label| {
                !(1..=63).contains(&label.len())
                    || label.starts_with(['-', ' '])
                    || !label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b' ' | b'-'))
            })
        {
            return Err(invalid("invalid, duplicate or excessive labels"));
        }
        Ok(())
    }

    pub(super) fn validate_values(&self) -> Result<(), RuntimeError> {
        if let Some(labels) = &self.allowed_values {
            if !matches!(self.sql_type.as_str(), "text" | "character varying")
                && !varchar(&self.sql_type)
            {
                return Err(invalid("allowedValues requires a text or varchar column"));
            }
            Self::validate_labels(labels)?;
        }
        Ok(())
    }

    // Only bounded ASCII labels reach this template. Identifiers are quoted
    // by the DDL builder or by PostgreSQL when comparing the live catalog.
    pub(super) fn check_expression(&self, column: &str) -> Option<String> {
        let values = self
            .allowed_values
            .as_ref()?
            .iter()
            .map(|v| format!("{}::text", lit(v)))
            .collect::<Vec<_>>()
            .join(", ");
        let lhs = if self.sql_type == "text" {
            column.to_owned()
        } else {
            format!("({column})::text")
        };
        Some(format!("({lhs} = ANY (ARRAY[{values}]))"))
    }

    pub(super) fn definition(&self, schema: &str) -> Result<String, RuntimeError> {
        // Re-check the canonical spelling exactly at the SQL boundary.
        self.field(false, false)?;
        let ty = match self.enum_name.as_deref() {
            Some(name) if self.sql_type == "enum" => format!("{schema}.{}", q(name)),
            _ => self.sql_type.clone(),
        };
        let default = match (self.name.as_str(), self.default.as_deref()) {
            ("id", Some("identity")) => " GENERATED ALWAYS AS IDENTITY PRIMARY KEY",
            ("id", _) => " PRIMARY KEY DEFAULT gen_random_uuid()",
            (_, Some(label)) if self.sql_type == "enum" => &format!(" DEFAULT {}", lit(label)),
            (_, Some("now")) => " DEFAULT now()",
            (_, Some("true")) => " DEFAULT true",
            (_, Some("false")) => " DEFAULT false",
            (_, None) => "",
            _ => return Err(invalid("unsupported default")),
        };
        let required = if self.required && self.name != "id" {
            " NOT NULL"
        } else {
            ""
        };
        let column = q(&self.name);
        let check = self
            .check_expression(&column)
            .map(|expr| format!(" CHECK {expr}"))
            .unwrap_or_default();
        Ok(format!("{column} {ty}{default}{required}{check}"))
    }

    pub(super) fn catalog(&self) -> Value {
        if let Some(name) = &self.enum_name {
            return json!([["enum", name], self.required, self.default]);
        }
        let default = match (self.name.as_str(), self.default.as_deref()) {
            ("id", Some("identity")) => Some("identity"),
            ("id", _) => Some("gen_random_uuid()"),
            (_, Some("now")) => Some("now()"),
            (_, other) => other,
        };
        json!([self.sql_type, self.required, default])
    }
}

impl Contract {
    pub(super) fn enums(&self) -> Result<BTreeMap<&str, &[String]>, RuntimeError> {
        let mut types = BTreeMap::new();
        for col in self.tables.values().flat_map(|t| &t.columns) {
            if col.sql_type == "enum" {
                col.validate_enum()?;
                let name = col.enum_name.as_deref().unwrap();
                if self.version != 2
                    || self.tables.contains_key(name)
                    || types
                        .insert(name, col.enum_values.as_slice())
                        .is_some_and(|v| v != col.enum_values)
                    || types.len() > 64
                {
                    return Err(invalid(
                        "conflicting, excessive or unsupported enum declarations",
                    ));
                }
            } else if col.enum_name.is_some() || !col.enum_values.is_empty() {
                return Err(invalid("enum metadata requires an enum column"));
            }
        }
        Ok(types)
    }
}

impl Table {
    pub(super) fn column(&self, name: &str) -> Result<&Column, RuntimeError> {
        self.columns
            .iter()
            .find(|c| c.name == name)
            .ok_or_else(|| invalid("unknown column"))
    }

    pub(super) fn check_relations(&self, contract: &Contract) -> Result<(), RuntimeError> {
        if self.indexes.len() > 32 || self.references.len() > 16 {
            return Err(invalid("too many indexes or references"));
        }
        for index in &self.indexes {
            let keys = &index.columns;
            if keys.is_empty()
                || keys.len() > 8
                || keys.iter().collect::<BTreeSet<_>>().len() != keys.len()
            {
                return Err(invalid("expected 1 to 8 distinct index keys"));
            }
            for k in keys {
                self.column(k)?;
            }
            // PostgreSQL uniqueness and foreign-key checks bypass row policies.
            if index.unique && !self.seedable() && !keys.contains(&self.owner) {
                return Err(invalid("unique keys must include the row owner"));
            }
        }
        let mut used = BTreeSet::new();
        for r in &self.references {
            let parent = contract
                .tables
                .get(&r.table)
                .ok_or_else(|| invalid("ungoverned parent"))?;
            if (self.protected_read != Some(true) && parent.protected_read == Some(true))
                || (self.scope == Some(Scope::Parent)
                    && self.owner == r.column
                    && self.protected_read == Some(true)
                    && parent.protected_read != Some(true))
            {
                return Err(invalid("relationship crosses a protected read boundary"));
            }
            let allowed = if r.column == self.owner {
                match self.scope {
                    Some(Scope::Parent) => {
                        matches!(parent.scope, Some(Scope::User | Scope::Mapped))
                    }
                    Some(Scope::Mapped) => parent.scope == self.scope && parent.owner == "id",
                    _ => false,
                }
            } else if parent.scope == Some(Scope::Shared) {
                true
            } else {
                self.scope == parent.scope
                    && self.scope != Some(Scope::Parent)
                    && parent.owner != "id"
                    && self.column(&self.owner)?.sql_type == parent.column(&parent.owner)?.sql_type
            };
            if !used.insert(&r.column)
                || r.column == "id"
                || !allowed
                || self.column(&r.column)?.sql_type != parent.column("id")?.sql_type
            {
                return Err(invalid("invalid owner-scoped relationship"));
            }
        }
        Ok(())
    }

    // Include a stable owner index and a composite key only for referenced tables.
    pub(super) fn physical_indexes(&self, name: &str, contract: &Contract) -> BTreeSet<Index> {
        let mut result = self.indexes.clone();
        if self.seedable() {
            return result;
        }
        result.insert(Index {
            unique: false,
            columns: vec![self.owner.clone()],
        });
        if contract.tables.values().any(|t| {
            t.references
                .iter()
                .any(|r| r.table == name && r.composite(t, self))
        }) {
            result.insert(Index {
                unique: true,
                columns: vec![self.owner.clone(), "id".into()],
            });
        }
        result
    }

    pub(super) fn create(&self, schema: &str, table: &str) -> Result<String, RuntimeError> {
        let mut cols = self
            .columns
            .iter()
            .map(|c| c.definition(schema))
            .collect::<Result<Vec<_>, _>>()?;
        for key in ["created_at", "updated_at"] {
            if !self.columns.iter().any(|col| col.name == key) {
                cols.push(format!("{key} timestamptz NOT NULL DEFAULT now()"));
            }
        }
        Ok(format!("CREATE TABLE {table} ({})", cols.join(",")))
    }
}

impl Index {
    pub(super) fn create(&self, table: &str) -> String {
        let kind = if self.unique { "UNIQUE " } else { "" };
        let cols = self
            .columns
            .iter()
            .map(|n| q(n))
            .collect::<Vec<_>>()
            .join(",");
        format!("CREATE {kind}INDEX ON {table} ({cols})")
    }
}

impl Reference {
    fn composite(&self, child: &Table, parent: &Table) -> bool {
        self.column != child.owner && parent.scope != Some(Scope::Shared)
    }

    fn columns(
        &self,
        child: &Table,
        parent: &Table,
        quote: fn(&str) -> String,
    ) -> (String, String) {
        let mut left = quote(&self.column);
        let mut right = quote("id");
        if self.composite(child, parent) {
            left = format!("{},{left}", quote(&child.owner));
            right = format!("{},{right}", quote(&parent.owner));
        }
        (left, right)
    }

    pub(super) fn key(&self, name: &str, t: &Table, c: &Contract) -> String {
        let (left, right) = self.columns(t, &c.tables[&self.table], str::to_owned);
        format!("{name}:f:{left}:{}:{right}", self.table)
    }

    pub(super) fn create(&self, schema: &str, table: &str, t: &Table, c: &Contract) -> String {
        let (left, right) = self.columns(t, &c.tables[&self.table], q);
        format!(
            "ALTER TABLE {table} ADD FOREIGN KEY ({left}) REFERENCES {schema}.{} ({right})",
            q(&self.table)
        )
    }
}
