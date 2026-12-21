//! The native contract can only narrow the grants from the general app policies.
//! Even a wildcard permission must not expose another customer's records.
use super::{Contract, Scope, Table, invalid};
use crate::{
    RuntimeError,
    manifest::{self, quote_ident as q, quote_literal as lit},
};
use std::collections::BTreeSet;

impl Table {
    pub(super) fn seedable(&self) -> bool {
        self.scope == Some(Scope::Shared) || self.scope == Some(Scope::Mapped) && self.owner == "id"
    }

    pub(super) fn check_scope(&self) -> Result<(), RuntimeError> {
        self.check_provision()?;
        if self.protected_read.is_some() && self.scope.is_none() {
            return Err(invalid("protectedRead requires a version 2 contract"));
        }
        if (self.seedable() || self.protected_read == Some(true))
            && (!self.insert.is_empty() || !self.update.is_empty() || self.delete)
        {
            return Err(invalid(
                "shared, mapped primary-key and protected tables are read-only",
            ));
        }
        if self.scope == Some(Scope::Shared) {
            return if self.owner.is_empty() {
                Ok(())
            } else {
                Err(invalid("shared tables cannot declare an owner"))
            };
        }
        let owner = self.column(&self.owner)?;
        let ty = owner.sql_type.as_str();
        let kind = match self.scope {
            Some(Scope::Mapped) => matches!(ty, "integer" | "bigint"),
            Some(Scope::Parent) => self.references.iter().any(|r| r.column == self.owner),
            _ => matches!(ty, "uuid" | "text"),
        };
        if !kind
            || !owner.required
            || (!self.seedable()
                && (manifest::is_system_field(&self.owner) || owner.default.is_some()))
        {
            return Err(invalid(
                "expected a non-null immutable owner of the declared type",
            ));
        }
        Ok(())
    }

    fn predicate(&self, app: &str) -> Result<String, RuntimeError> {
        let owner = q(&self.owner);
        match self.scope {
            Some(Scope::Shared) => Ok("true".into()),
            Some(Scope::Mapped) => Ok(format!(
                "{owner} = (SELECT rootcx_system.orm_customer_id({}))",
                lit(app)
            )),
            Some(Scope::Parent) => {
                let parent = self
                    .references
                    .iter()
                    .find(|r| r.column == self.owner)
                    .ok_or_else(|| invalid("missing parent relationship"))?;
                // This is an invoker subquery: the caller also needs read access
                // to the parent, including its non-bypassable ownership predicate.
                Ok(format!(
                    "{owner} IN (SELECT id FROM {}.{})",
                    q(app),
                    q(&parent.table)
                ))
            }
            Some(Scope::User) => {
                let ty = match self.column(&self.owner)?.sql_type.as_str() {
                    "uuid" => "uuid",
                    "text" => "text",
                    _ => return Err(invalid("invalid user column")),
                };
                Ok(format!(
                    "{owner} = (SELECT nullif(current_setting('rootcx.user_id',true),''))::{ty}"
                ))
            }
            None => Err(invalid("missing scope")),
        }
    }

    pub(super) fn policies(&self, app: &str, name: &str) -> Result<Vec<String>, RuntimeError> {
        if self.scope.is_none() {
            return Ok(vec![]);
        }
        let table = format!("{}.{}", q(app), q(name));
        let mine = self.predicate(app)?;
        let reader = if self.protected_read == Some(true) {
            "current_user = 'goverun_protected_reader' AND"
        } else {
            ""
        };
        let mut sql = vec![
            format!("DROP POLICY IF EXISTS goverun_scope ON {table}"),
            format!(
                "CREATE POLICY goverun_scope ON {table} AS RESTRICTIVE USING
                ({reader} (SELECT current_setting('rootcx.app_id',true))={}
                 AND (SELECT rootcx_system.check_access({})) AND {mine})",
                lit(app),
                lit(&format!("app:{app}:invoke"))
            ),
        ];
        for (command, action, enabled) in [
            ("SELECT", "read", true),
            ("INSERT", "create", !self.insert.is_empty()),
            ("UPDATE", "update", !self.update.is_empty()),
            ("DELETE", "delete", self.delete),
        ] {
            let suffix = command.to_ascii_lowercase();
            sql.push(format!("DROP POLICY IF EXISTS goverun_{suffix} ON {table}"));
            // The generic manifest can express UUID ownership only. Its broad
            // policies are safe here because goverun_scope also applies to them.
            let (mode, gate) = if !enabled {
                ("AS RESTRICTIVE", "false".to_owned())
            } else if matches!(self.scope, Some(Scope::Parent | Scope::Mapped)) {
                let key = lit(&format!("app:{app}:{name}.{action}.own"));
                ("", format!("(SELECT rootcx_system.check_access({key}))"))
            } else {
                continue;
            };
            let clause = if command == "INSERT" {
                "WITH CHECK"
            } else {
                "USING"
            };
            sql.push(format!(
                "CREATE POLICY goverun_{suffix} ON {table} {mode} FOR {command} {clause} ({gate})"
            ));
        }
        Ok(sql)
    }
}

impl Contract {
    pub(crate) fn protected_read(&self, table: &str) -> bool {
        self.tables
            .get(table)
            .is_some_and(|t| t.protected_read == Some(true))
    }

    pub(crate) fn mapped_read_owner(&self, table: &str, fields: &[String]) -> Option<&str> {
        let t = self.tables.get(table)?;
        (self.version == 2
            && t.scope == Some(Scope::Mapped)
            && !self.protected_read(table)
            && t.owner != "id"
            && fields.iter().all(|f| t.select.contains(f)))
        .then_some(&t.owner)
    }

    /// A direct user collection may expose only explicit ORM projections.
    /// The implicit ID and owner grants are for internal use. Recorded write
    /// effects require a UUID key, and fixed inputs cannot omit required data.
    pub(crate) fn allows_user_operation(
        &self,
        table: &str,
        owner: &str,
        fields: &[String],
        insert: &[String],
    ) -> bool {
        let Some(t) = self.tables.get(table) else {
            return false;
        };
        self.version == 2
            && t.scope == Some(Scope::User)
            && !self.protected_read(table)
            && t.owner == owner
            && fields.iter().all(|f| t.select.contains(f))
            && (insert.is_empty()
                || t.column("id").is_ok_and(|c| c.sql_type == "uuid")
                    && t.insert.contains(owner)
                    && insert.iter().all(|f| t.insert.contains(f))
                    && t.columns.iter().all(|c| {
                        c.name == "id"
                            || c.name == owner
                            || !c.required
                            || c.default.is_some()
                            || insert.contains(&c.name)
                    }))
    }

    pub(crate) fn accepts_customer_id(&self, id: i64) -> bool {
        let mut mapped = false;
        for table in self
            .tables
            .values()
            .filter(|t| t.scope == Some(Scope::Mapped))
        {
            mapped = true;
            if !table
                .column(&table.owner)
                .is_ok_and(|c| match c.sql_type.as_str() {
                    "bigint" => true,
                    "integer" => i32::try_from(id).is_ok(),
                    _ => false,
                })
            {
                return false;
            }
        }
        mapped && id > 0
    }

    // Only the explicit projection can leave the database via a destination.
    // Implicit ORM keys (id, owner) are insufficient to authorize export.
    pub(crate) fn projection_sql(
        &self,
        app: &str,
        table: &str,
        fields: &[String],
    ) -> Result<String, RuntimeError> {
        manifest::validate_app_id(app)?;
        manifest::validate_new_ident(table, "table")?;
        let t = self
            .tables
            .get(table)
            .ok_or_else(|| invalid("unknown projection table"))?;
        if fields.is_empty()
            || fields.len() > 32
            || fields.iter().collect::<BTreeSet<_>>().len() != fields.len()
            || fields
                .iter()
                .any(|f| !t.select.contains(f) || t.column(f).is_err())
        {
            return Err(invalid(
                "expected 1 to 32 distinct explicitly readable fields",
            ));
        }
        let id = match t.column("id")?.sql_type.as_str() {
            "integer" => "integer",
            "bigint" => "bigint",
            "uuid" => "uuid",
            _ => return Err(invalid("unsupported record key")),
        };
        let args = fields
            .iter()
            .map(|f| format!("{},{}", lit(f), q(f)))
            .collect::<Vec<_>>()
            .join(",");
        // A syntactically valid UUID may target an integer table, or an i64
        // may overflow an int4. A mismatch denies the read without aborting
        // the transaction that still needs to record the denial. Cast the CASE
        // result: PostgreSQL can fold an invalid cast inside THEN at plan time.
        Ok(format!(
            "SELECT jsonb_build_object({args}) FROM {}.{} WHERE id=
                (CASE WHEN pg_catalog.pg_input_is_valid($1::text,'{id}') THEN $1::text END)::{id}",
            q(app),
            q(table)
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn private() -> Value {
        json!({"version":2,"tables":{"items":{
            "scope":"mapped","owner":"customerId","select":["title"],
            "columns":[{"name":"customerId","type":"integer","required":true},
                {"name":"id","type":"bigint","default":"identity","required":true},
                {"name":"internal","type":"text","required":false},
                {"name":"title","type":"enum","enumName":"Title","enumValues":["A","B"],"required":true}]
        }}})
    }

    fn decode(value: Value) -> Contract {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn only_explicit_read_columns_can_leave_the_app() {
        let c = decode(private());
        c.manifest("shop").unwrap();
        assert!(c.projection_sql("shop", "items", &["title".into()]).is_ok());
        for fields in [
            vec![],
            vec!["id"],
            vec!["customerId"],
            vec!["title", "internal"],
            vec!["title", "title"],
            vec!["missing"],
        ] {
            let names = fields.iter().map(|s| s.to_string()).collect::<Vec<_>>();
            assert!(
                c.projection_sql("shop", "items", &names).is_err(),
                "{fields:?}"
            );
        }
        let mut raw = private();
        raw["tables"]["items"]["select"] = json!(["id", "customerId", "title"]);
        assert!(
            decode(raw)
                .projection_sql("shop", "items", &["id".into(), "customerId".into()])
                .is_ok()
        );
    }

    #[test]
    fn links_must_fit_the_narrowest_owner_column() {
        let c = decode(private());
        for (id, accepted) in [
            (-1, false),
            (0, false),
            (1, true),
            (i64::from(i32::MAX), true),
            (i64::from(i32::MAX) + 1, false),
        ] {
            assert_eq!(c.accepts_customer_id(id), accepted, "{id}");
        }
        let mut raw = private();
        raw["tables"]["items"]["columns"][0]["type"] = json!("bigint");
        assert!(decode(raw).accepts_customer_id(i64::MAX));
    }

    #[test]
    fn unreviewable_enum_definitions_cannot_reach_ddl() {
        for (key, value) in [
            ("enumName", json!("Title;")),
            ("enumValues", json!([])),
            ("enumValues", json!(["A", "A"])),
            ("enumValues", json!(["A", "';--"])),
            ("enumValues", json!(["A".repeat(64)])),
            ("default", json!("C")),
            ("type", json!("text")),
        ] {
            let mut raw = private();
            raw["tables"]["items"]["columns"][3][key] = value.clone();
            assert!(decode(raw).manifest("shop").is_err(), "{key}={value}");
        }
    }

    #[test]
    fn reject_ambiguous_or_mutable_ownership_and_unprotected_keys() {
        for (key, value) in [
            ("scope", json!(null)),
            ("scope", json!("parent")),
            ("scope", json!("shared")),
            ("scope", json!("user")),
            ("owner", json!("internal")),
            ("owner", json!("")),
            ("insert", json!(["title"])),
            ("update", json!(["customerId"])),
            ("indexes", json!([{"unique":true,"columns":["title"]}])),
        ] {
            let mut raw = private();
            raw["tables"]["items"][key] = value.clone();
            assert!(decode(raw).manifest("shop").is_err(), "{key}={value}");
        }
    }

    #[test]
    fn a_revision_cannot_reclassify_private_rows_or_downgrade_protected_access() {
        let baseline = decode(private());
        let mut public = private();
        public["tables"]["items"]["scope"] = json!("shared");
        public["tables"]["items"]
            .as_object_mut()
            .unwrap()
            .remove("owner");
        let catalog = decode(public);
        catalog.manifest("shop").unwrap();
        assert!(!catalog.accepts_customer_id(42));
        assert!(catalog.extends(&baseline).is_err());

        let mut restricted = private();
        restricted["tables"]["items"]["protectedRead"] = json!(true);
        let protected = decode(restricted.clone());
        protected.manifest("shop").unwrap();
        protected.extends(&baseline).unwrap();
        assert!(baseline.extends(&protected).is_err());
        restricted["tables"]["items"]["delete"] = json!(true);
        assert!(decode(restricted).manifest("shop").is_err());
    }
}
