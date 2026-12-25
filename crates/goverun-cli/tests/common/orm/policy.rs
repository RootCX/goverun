use crate::Tenant;
use serde_json::{Value, json};
use std::fs;

pub(super) fn configure(t: &Tenant, app: &str, table: &str) {
    let path = t.root.path().join(app).join("governance.json");
    let mut draft: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(draft["version"], 2);
    assert_eq!(draft["appId"], app);
    let tables = draft["tables"].as_object_mut().unwrap();
    assert!(tables.contains_key(table));
    assert_eq!(tables.len(), if app == "claims" { 2 } else { 1 });
    for (name, rule) in tables {
        assert_eq!(rule["owner"], "owner_id");
        assert_eq!(rule["scope"], "user");
        let (select, insert, update) = match name.as_str() {
            "receipts" => (
                json!(["expense_id"]),
                json!(["owner_id", "expense_id"]),
                json!([]),
            ),
            "requests" => (
                json!(["reference", "status", "requested"]),
                json!(["owner_id", "reference", "requested"]),
                json!(["status"]),
            ),
            "tickets" => (
                json!(["reference", "status", "stage", "created_at", "updated_at"]),
                json!(["owner_id", "reference", "stage", "created_at", "updated_at"]),
                json!(["status", "stage", "updated_at"]),
            ),
            "expenses" | "items" => (
                json!(["reference", "status"]),
                json!(["owner_id", "reference"]),
                json!(["status"]),
            ),
            _ => panic!("Unexpected table {name}"),
        };
        rule["select"] = select;
        rule["insert"] = insert;
        rule["update"] = update;
    }
    fs::write(path, serde_json::to_vec_pretty(&draft).unwrap()).unwrap();
}
