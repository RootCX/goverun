use super::{Contract, Scope, Table, invalid, timestamp, varchar};
use crate::RuntimeError;
use serde::{Deserialize, Deserializer, Serialize, de::IntoDeserializer};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) enum Source {
    Email,
    DisplayName,
    Disabled,
    Now,
    False,
}

// Absence keeps manual linking. An explicit empty object requests a default-only profile.
pub(super) fn fields<'de, D: Deserializer<'de>>(
    input: D,
) -> Result<Option<BTreeMap<String, Source>>, D::Error> {
    // Serde also accepts {"email": null} for a unit variant. Only strings belong on the wire.
    BTreeMap::<String, String>::deserialize(input)?
        .into_iter()
        .map(|(name, value)| {
            Source::deserialize(value.into_deserializer()).map(|source| (name, source))
        })
        .collect::<Result<_, _>>()
        .map(Some)
}

impl Table {
    pub(super) fn check_provision(&self) -> Result<(), RuntimeError> {
        let Some(fields) = &self.provision else {
            return Ok(());
        };
        if self.scope != Some(Scope::Mapped)
            || self.owner != "id"
            || self.protected_read == Some(true)
            || !self.references.is_empty()
        {
            return Err(invalid(
                "provision requires a mapped table owned by id without protectedRead or foreign keys",
            ));
        }
        for (name, source) in fields {
            let column = self.column(name)?;
            let ty = column.sql_type.as_str();
            let text = matches!(ty, "text" | "character varying") || varchar(ty);
            let hidden = self.import_only.contains(name);
            let compatible = match source {
                Source::Email | Source::DisplayName => text,
                Source::Disabled => text && hidden,
                Source::Now => timestamp(ty),
                Source::False => ty == "boolean",
            };
            if name == "id"
                || column.default.is_some()
                || column.allowed_values.is_some()
                || !(hidden || self.select.contains(name))
                || !compatible
            {
                return Err(invalid(format!(
                    "invalid provision source or target for {name}"
                )));
            }
        }
        // A unique constant or display name can strand the second employee.
        for key in self.indexes.iter().filter(|key| key.unique) {
            if !key
                .columns
                .iter()
                .any(|name| name == "id" || matches!(fields.get(name), Some(Source::Email)))
            {
                return Err(invalid(
                    "unique profile keys must include id or a provisioned email",
                ));
            }
        }
        if let Some(missing) = self.columns.iter().find(|c| {
            c.name != "id" && c.required && c.default.is_none() && !fields.contains_key(&c.name)
        }) {
            return Err(invalid(format!(
                "provision must populate required field {}",
                missing.name
            )));
        }
        Ok(())
    }
}

impl Contract {
    pub(super) fn profile(&self) -> Option<(&str, &Table)> {
        self.tables
            .iter()
            .find(|(_, t)| t.provision.is_some())
            .map(|(name, t)| (name.as_str(), t))
    }

    pub(crate) fn provisions(&self) -> bool {
        self.profile().is_some()
    }

    pub(super) fn check_profile(&self) -> Result<(), RuntimeError> {
        let Some((profile, _)) = self.profile() else {
            return Ok(());
        };
        // A newly generated key must never acquire pre-existing private rows.
        for (name, table) in &self.tables {
            if table.scope != Some(Scope::Mapped) || name == profile {
                continue;
            }
            if table.owner == "id"
                || !table
                    .references
                    .iter()
                    .any(|r| r.column == table.owner && r.table == profile)
            {
                return Err(invalid(format!(
                    "{name}: mapped owners must reference the single provisioned profile"
                )));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use uuid::Uuid;

    fn shop() -> Value {
        json!({"version":2,"tables":{
            "people":{"scope":"mapped","owner":"id","select":["active","email","full_name"],
                "importOnly":["created_at","password_hash"],
                "provision":{"active":"false","created_at":"now","email":"email",
                    "full_name":"displayName","password_hash":"disabled"},
                "columns":[
                    {"name":"active","type":"boolean","required":true},
                    {"name":"created_at","type":"timestamp(6) without time zone","required":true},
                    {"name":"email","type":"character varying(255)","required":true},
                    {"name":"full_name","type":"text","required":false},
                    {"name":"id","type":"integer","required":true,"default":"identity"},
                    {"name":"password_hash","type":"character varying","required":true}
                ]},
            "orders":{"scope":"mapped","owner":"buyer","insert":["buyer"],
                "references":[{"column":"buyer","table":"people"}],
                "columns":[{"name":"buyer","type":"integer","required":true},
                    {"name":"id","type":"uuid","required":true}]}
        }})
    }

    fn checked(value: Value) -> Contract {
        let c: Contract = serde_json::from_value(value).unwrap();
        c.manifest("shop").unwrap();
        c
    }

    fn rejected(value: Value) {
        if let Ok(c) = serde_json::from_value::<Contract>(value) {
            assert!(c.manifest("shop").is_err(), "{c:?}");
        }
    }

    #[test]
    fn a_profile_is_explicit_reviewed_and_immutable() {
        let mut raw = shop();
        let automatic = checked(raw.clone());
        assert_eq!(automatic.profile().unwrap().0, "people");
        assert_eq!(
            automatic.collections()[1]["provision"],
            raw["tables"]["people"]["provision"]
        );
        automatic.extends(&automatic).unwrap();
        raw["tables"]["people"]["provision"]["full_name"] = json!("email");
        let changed = checked(raw.clone());
        raw["tables"]["people"]
            .as_object_mut()
            .unwrap()
            .remove("provision");
        let manual = checked(raw);
        assert!(!manual.provisions());
        assert!(manual.collections()[1].get("provision").is_none());
        assert!(json!(manual)["tables"]["people"].get("provision").is_none());
        let hash = |c: &Contract| c.hash("shop", "local", None, Uuid::nil(), Uuid::nil());
        for other in [manual, changed] {
            assert_ne!(hash(&automatic), hash(&other));
            assert!(automatic.extends(&other).is_err());
            assert!(other.extends(&automatic).is_err());
        }
    }

    #[test]
    fn only_approved_and_typed_sources_can_initialize_a_profile() {
        for (path, value) in [
            ("/provision", Value::Null),
            ("/provision", json!({})),
            ("/provision/active", json!(false)),
            ("/provision/active", json!("true")),
            ("/provision/created_at", json!("email")),
            ("/provision/email", json!({"email":null})),
            ("/provision/email", json!("disabled")),
            ("/provision/full_name", json!("now")),
            ("/provision/password_hash", json!("!")),
            ("/select", json!(["email", "active"])),
            (
                "/columns/0",
                json!({"name":"active","type":"boolean","required":true,"default":"false"}),
            ),
            (
                "/columns/2",
                json!({"name":"email","type":"text","required":true,"allowedValues":["A"]}),
            ),
        ] {
            let mut raw = shop();
            *raw["tables"]["people"].pointer_mut(path).unwrap() = value;
            rejected(raw);
        }
        for key in ["id", "unknown"] {
            let mut raw = shop();
            raw["tables"]["people"]["provision"][key] = json!("email");
            rejected(raw);
        }
        for key in ["password_hash", "active", "full_name"] {
            let mut raw = shop();
            raw["tables"]["people"]["indexes"] = json!([{"unique":true,"columns":[key]}]);
            rejected(raw);
        }
        let default_only = checked(json!({"version":2,"tables":{"people":{
        "scope":"mapped","owner":"id","provision":{},"columns":[
            {"name":"id","type":"bigint","required":true,"default":"identity"}
        ]}}}));
        assert!(default_only.provisions());
    }

    #[test]
    fn every_mapped_owner_must_reference_the_single_read_only_profile() {
        for (key, value) in [
            ("protectedRead", json!(true)),
            ("delete", json!(true)),
            ("update", json!(["email"])),
            ("insert", json!(["id"])),
        ] {
            let mut raw = shop();
            raw["tables"]["people"][key] = value;
            rejected(raw);
        }
        let mut raw = shop();
        raw["tables"]["orders"]["references"] = json!([]);
        rejected(raw);
        let mut raw = shop();
        raw["tables"]["other"] = raw["tables"]["people"].clone();
        rejected(raw);
        let mut raw = shop();
        raw["tables"]["orders"]["provision"] = json!({});
        rejected(raw);
        let mut raw = shop();
        raw["tables"]["catalog"] = json!({"scope":"shared",
            "columns":[{"name":"id","type":"integer","required":true,"default":"identity"}]});
        raw["tables"]["people"]["columns"][0] =
            json!({"name":"active","type":"integer","required":false});
        raw["tables"]["people"]["provision"]
            .as_object_mut()
            .unwrap()
            .remove("active");
        raw["tables"]["people"]["references"] = json!([{"column":"active","table":"catalog"}]);
        rejected(raw);
    }

    #[test]
    fn approved_batches_cannot_set_automatic_identity_keys_or_their_private_rows() {
        let mut raw = shop();
        raw["tables"]["catalog"] = json!({"scope":"shared",
            "columns":[{"name":"id","type":"uuid","required":true}]});
        raw["tables"]["notes"] = json!({"scope":"user","owner":"author","insert":["author"],
            "columns":[{"name":"author","type":"uuid","required":true},
                {"name":"id","type":"uuid","required":true}]});
        for name in ["people", "orders", "catalog", "notes"] {
            raw["adoption"] = json!({"table":name,"rows":1,"sha256":"a".repeat(64)});
            if matches!(name, "people" | "orders") {
                rejected(raw.clone());
            } else {
                checked(raw.clone());
            }
        }
    }
}
