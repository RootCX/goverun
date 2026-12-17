//! Build PostgreSQL objects only from a validated, bounded catalog contract.
//! Logical fields drive authorization. They never decide physical precision.
use super::{Column, Contract, Index, Reference, Table, invalid};
use crate::{RuntimeError, manifest::quote_ident as q};
use serde_json::{Value, json};
use std::collections::BTreeSet;

impl Column {
    pub(super) fn definition(&self) -> Result<String, RuntimeError> {
        // Re-check the canonical spelling exactly at the SQL boundary.
        self.field(false, false)?;
        let default = match (self.name.as_str(), self.default.as_deref()) {
            ("id", Some("identity")) => " GENERATED ALWAYS AS IDENTITY PRIMARY KEY",
            ("id", _) => " PRIMARY KEY DEFAULT gen_random_uuid()",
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
        Ok(format!(
            "{} {}{default}{required}",
            q(&self.name),
            self.sql_type
        ))
    }

    pub(super) fn catalog(&self) -> Value {
        let default = match (self.name.as_str(), self.default.as_deref()) {
            ("id", Some("identity")) => Some("identity"),
            ("id", _) => Some("gen_random_uuid()"),
            (_, Some("now")) => Some("now()"),
            (_, other) => other,
        };
        json!([self.sql_type, self.required, default])
    }
}

impl Table {
    fn column(&self, name: &str) -> Result<&Column, RuntimeError> {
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
            if index.unique && !keys.contains(&self.owner) {
                return Err(invalid("unique keys must include the row owner"));
            }
        }
        let mut used = BTreeSet::new();
        for r in &self.references {
            let parent = contract
                .tables
                .get(&r.table)
                .ok_or_else(|| invalid("ungoverned parent"))?;
            if !used.insert(&r.column)
                || r.column == "id"
                || r.column == self.owner
                || self.column(&r.column)?.sql_type != parent.column("id")?.sql_type
                || self.column(&self.owner)?.sql_type != parent.column(&parent.owner)?.sql_type
            {
                return Err(invalid("invalid owner-scoped relationship"));
            }
        }
        Ok(())
    }

    // Include a stable owner index and a composite key only for referenced tables.
    pub(super) fn physical_indexes(&self, name: &str, contract: &Contract) -> BTreeSet<Index> {
        let mut result = self.indexes.clone();
        result.insert(Index {
            unique: false,
            columns: vec![self.owner.clone()],
        });
        if contract
            .tables
            .values()
            .any(|t| t.references.iter().any(|r| r.table == name))
        {
            result.insert(Index {
                unique: true,
                columns: vec![self.owner.clone(), "id".into()],
            });
        }
        result
    }

    pub(super) fn create(&self, table: &str) -> Result<String, RuntimeError> {
        let mut cols = self
            .columns
            .iter()
            .filter(|c| !matches!(c.name.as_str(), "created_at" | "updated_at"))
            .map(Column::definition)
            .collect::<Result<Vec<_>, _>>()?;
        for key in ["created_at", "updated_at"] {
            cols.push(format!("{key} timestamptz NOT NULL DEFAULT now()"));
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
    pub(super) fn create(&self, schema: &str, table: &str, t: &Table, c: &Contract) -> String {
        format!(
            "ALTER TABLE {table} ADD FOREIGN KEY ({},{}) REFERENCES {schema}.{} ({},id)",
            q(&t.owner),
            q(&self.column),
            q(&self.table),
            q(&c.tables[&self.table].owner)
        )
    }
}
