//! Policy checks use the same normalized catalog as a live inspection.
//! Real catalog reads, private links and CLI errors run in catalog.sh.
use super::{catalog, draft, samples, snapshot};
use serde_json::{Value, json};
use std::fs;

fn column(name: &str, ty: &str) -> Value {
    json!({"name":name,"type":ty,"required":true,"default":null})
}
fn id() -> Value {
    json!({"name":"id","type":"bigint","required":true,"default":"identity"})
}
fn review(policy: &Value, schema: &Value) -> anyhow::Result<Value> {
    snapshot(policy, &catalog::normalize(schema.clone())?, false)
}
fn invalid(policy: &Value, schema: &Value, reason: &str) {
    let error = review(policy, schema).unwrap_err().to_string();
    assert!(error.contains(reason), "expected {reason:?}, got {error}");
}
fn changed(value: &Value, changes: Value) -> Value {
    let mut copy = value.clone();
    copy.as_object_mut()
        .unwrap()
        .extend(changes.as_object().unwrap().clone());
    copy
}
fn grants(policy: &Value, table: &str, changes: Value) -> Value {
    let mut copy = policy.clone();
    copy["tables"][table] = changed(&policy["tables"][table], changes);
    copy
}

#[test]
fn legacy_policy_requires_explicit_upgrade_and_rechecks_writes() {
    let schema =
        json!({"expenses":{"columns":[id(),column("employee_id","uuid"),column("title","text")]}});
    let v1 = json!({"tables":{"expenses":{"owner":"employee_id","select":["title"]}}});
    assert_eq!(review(&v1, &schema).unwrap()["version"], 1);
    let partial = changed(&v1, json!({"version":2}));
    invalid(&partial, &schema, "choose scope");
    invalid(
        &grants(&v1, "expenses", json!({"scope":"user"})),
        &schema,
        "version to 2",
    );
    let policy = grants(&partial, "expenses", json!({"scope":"user"}));
    for (patch, reason) in [
        (json!({"owner":"id"}), "owner"),
        (json!({"columns":[]}), "governance.json"),
        (json!({"delete":"false"}), "governance.json"),
        (json!({"select":["unknown"]}), "existing column"),
        (json!({"update":["employee_id"]}), "immutable"),
        (json!({"insert":["employee_id"]}), "Missing title"),
        (json!({"select":[],"update":["title"]}), "readable"),
    ] {
        invalid(&grants(&policy, "expenses", patch), &schema, reason);
    }
    invalid(&policy, &json!({}), "Missing governed table");
    for (patch, reason) in [
        (json!({"unsupported":true}), "requires review"),
        (
            json!({"indexes":[{"unique":true,"columns":["title"]}]}),
            "unique keys must include the row owner",
        ),
        (
            json!({"references":[{"column":"title","table":"other"}]}),
            "parent table must also be governed",
        ),
    ] {
        invalid(
            &policy,
            &json!({"expenses":changed(&schema["expenses"],patch)}),
            reason,
        );
    }
}

#[test]
fn closed_text_lists_exclude_expressions_and_keep_imports_private() {
    let expression = |values: Vec<String>| {
        let terms = values
            .iter()
            .map(|s| format!("'{s}'::character varying"))
            .collect::<Vec<_>>()
            .join(", ");
        format!("((status)::text = ANY ((ARRAY[{terms}])::text[]))")
    };
    let labels = ["NEW", "PENDING", "IN REVIEW", "CLOSED", "EXPIRED"];
    let valid = expression(labels.map(String::from).to_vec());
    let check = |text: &str| json!({"column":"status","identifier":"status","expression":text});
    let created = column("created_at", "timestamp(6) without time zone");
    let schema = json!({
        "people":{"columns":[created,id(),column("name","text"),column("private_value","text")]},
        "requests":{"columns":[created,id(),column("status","character varying(20)"),column("updated_at","timestamp(6) with time zone"),column("user_id","bigint")],"checks":[check(&valid)]}
    });
    let policy = json!({"version":2,"tables":{
        "people":{"scope":"mapped","owner":"id","select":["name"],"importOnly":["private_value","created_at"]},
        "requests":{"scope":"mapped","owner":"user_id","select":["status","created_at","updated_at"],
        "insert":["user_id","status","created_at","updated_at"],"update":["status","updated_at"]}
    }});
    let contract = review(&policy, &schema).unwrap();
    assert_eq!(
        contract["tables"]["requests"]["columns"][2]["allowedValues"],
        json!(labels)
    );
    for forbidden in ["ANY", "checks", "expression"] {
        assert!(!contract.to_string().contains(forbidden));
    }
    let row = json!({"id":42,"name":"Example","private_value":"!disabled","created_at":"2001-01-01T00:00:00"});
    samples::validate(&json!({"people":[row]}), &contract).unwrap();
    for patch in [json!({"private_value":null}), json!({"other":"value"})] {
        let rows = json!({"people":[changed(&row,patch)]});
        assert!(
            samples::validate(&rows, &contract)
                .unwrap_err()
                .to_string()
                .contains("required fields")
        );
    }
    for text in [
        format!("{valid} OR true"),
        "(status IS NOT NULL)".into(),
        expression(vec![]),
        expression(vec!["NEW".into(), "NEW".into()]),
        expression(vec!["A".repeat(64)]),
        expression((0..129).map(|i| i.to_string()).collect()),
    ] {
        let mut bad = schema.clone();
        bad["requests"]["checks"] = json!([check(&text)]);
        invalid(&policy, &bad, "requires review");
    }
    let mut duplicate = schema.clone();
    duplicate["requests"]["checks"] = json!([check(&valid), check(&valid)]);
    invalid(&policy, &duplicate, "requires review");
    for (table, patch, reason) in [
        ("people", json!({"select":["private_value"]}), "importOnly"),
        ("people", json!({"importOnly":["id"]}), "importOnly"),
        ("people", json!({"importOnly":["unknown"]}), "importOnly"),
        (
            "people",
            json!({"importOnly":["private_value","private_value"]}),
            "importOnly",
        ),
        ("people", json!({"insert":["private_value"]}), "read-only"),
        ("people", json!({"update":["private_value"]}), "read-only"),
        ("requests", json!({"importOnly":["status"]}), "importOnly"),
        ("requests", json!({"update":["created_at"]}), "immutable"),
        (
            "requests",
            json!({"insert":["user_id","status"]}),
            "Missing created_at",
        ),
    ] {
        invalid(&grants(&policy, table, patch), &schema, reason);
    }
}

#[test]
fn provisioned_profiles_need_one_identity_and_complete_compatible_sources() {
    let schema = json!({
        "people":{"columns":[id(),column("Email","character varying(100)"),column("name","text"),
            column("active","boolean"),column("hash","character varying"),column("created_at","timestamp(3) without time zone")]},
        "orders":{"columns":[id(),column("buyer","bigint")],"references":[{"column":"buyer","table":"people"}]}
    });
    let rules = json!({"Email":"email","name":"displayName","active":"false","hash":"disabled","created_at":"now"});
    let policy = json!({"version":2,"tables":{
        "people":{"scope":"mapped","owner":"id","select":["Email","name","active"],"importOnly":["hash","created_at"],"provision":rules},
        "orders":{"scope":"mapped","owner":"buyer"}
    }});
    let contract = review(&policy, &schema).unwrap();
    assert_eq!(contract["tables"]["people"]["provision"], rules);
    assert!(
        samples::validate(&json!({"people":[{"id":1}]}), &contract)
            .unwrap_err()
            .to_string()
            .contains("Automatic profiles")
    );
    for field in ["hash", "active", "name", "Email"] {
        let mut unique = schema.clone();
        unique["people"]["indexes"] = json!([{"unique":true,"columns":[field]}]);
        if field == "Email" {
            review(&policy, &unique).unwrap();
        } else {
            invalid(&policy, &unique, "unique profile");
        }
    }
    for patch in [
        json!(null),
        json!([]),
        json!(true),
        json!({}),
        json!({"Email":"email"}),
    ] {
        invalid(
            &grants(&policy, "people", json!({"provision":patch})),
            &schema,
            "provision",
        );
    }
    for patch in [
        json!({"id":"email"}),
        json!({"Email":"custom"}),
        json!({"Email":"disabled"}),
        json!({"name":"now"}),
        json!({"active":false}),
        json!({"other":"email"}),
        json!({"active":"true"}),
        json!({"hash":"disabled()"}),
        json!({"created_at":"email"}),
    ] {
        let bad = grants(
            &policy,
            "people",
            json!({"provision":changed(&rules,patch)}),
        );
        let message = review(&bad, &schema).unwrap_err().to_string();
        assert!(
            message.contains("provision") || message.contains("use email"),
            "{message}"
        );
    }
    for (patch, reason) in [
        (json!({"protectedRead":true}), "provision"),
        (json!({"select":["Email","active"]}), "provision"),
        (json!({"delete":true}), "read-only"),
    ] {
        invalid(&grants(&policy, "people", patch), &schema, reason);
    }
    let mut unrelated = schema.clone();
    unrelated["orders"]["references"] = json!([]);
    invalid(&policy, &unrelated, "must reference");
    let mut outbound = schema.clone();
    outbound["people"]["references"] = json!([{"column":"Email","table":"orders"}]);
    invalid(&policy, &outbound, "foreign keys");
    for patch in [
        json!({"allowedValues":["one"]}),
        json!({"type":"boolean","default":"false"}),
    ] {
        let mut constrained = schema.clone();
        constrained["people"]["columns"][2] = changed(&schema["people"]["columns"][2], patch);
        invalid(&policy, &constrained, "provision");
    }
    let pair = json!({"a":{"columns":[id()]},"b":{"columns":[id()]}});
    let automatic = json!({"scope":"mapped","owner":"id","provision":{}});
    let two = |a: Value, b: Value| json!({"version":2,"tables":{"a":a,"b":b}});
    let accepted = two(automatic.clone(), json!({"scope":"shared"}));
    assert_eq!(
        review(&accepted, &pair).unwrap()["tables"]["a"]["provision"],
        json!({})
    );
    invalid(
        &two(automatic.clone(), automatic.clone()),
        &pair,
        "only one",
    );
    invalid(
        &two(automatic, json!({"scope":"mapped","owner":"id"})),
        &pair,
        "must reference",
    );
    invalid(
        &grants(&accepted, "a", json!({"scope":"user"})),
        &pair,
        "owner",
    );
}

#[test]
fn shop_draft_rechecks_scopes_enums_and_parent_keys() {
    let mut status = column("status", "enum");
    status["enumName"] = json!("orderstatus");
    status["enumValues"] = json!(["PLACED", "DELIVERED"]);
    let schema = json!({
        "products":{"columns":[id(),column("name","text")]},
        "users":{"columns":[column("Email","text"),id()],"indexes":[{"unique":true,"columns":["Email"]}]},
        "orders":{"columns":[column("customer_id","bigint"),id(),status],"references":[{"column":"customer_id","table":"users"}]},
        "items":{"columns":[id(),column("order_id","bigint"),column("product_id","bigint")],
            "references":[{"column":"order_id","table":"orders"},{"column":"product_id","table":"products"}]}
    });
    let dir = tempfile::tempdir().unwrap();
    draft(dir.path(), "shop", "dev", &schema, false).unwrap();
    let mut policy: Value =
        serde_json::from_slice(&fs::read(dir.path().join("governance.json")).unwrap()).unwrap();
    let tables = policy["tables"].as_object().unwrap();
    assert!(tables.keys().eq(schema.as_object().unwrap().keys()));
    assert!(tables.values().all(|t| t["scope"] == ""));
    invalid(&policy, &schema, "choose scope");
    policy["tables"] = json!({
        "products":{"scope":"shared","select":["name"]},
        "users":{"scope":"mapped","owner":"id","select":["Email"]},
        "orders":{"scope":"mapped","owner":"customer_id","select":["status"],"insert":["customer_id","status"]},
        "items":{"scope":"parent","owner":"order_id","select":["product_id"],"insert":["order_id","product_id"]}
    });
    review(&policy, &schema).unwrap();
    for (table, patch, reason) in [
        ("products", json!({"owner":""}), "omit owner"),
        ("products", json!({"update":["name"]}), "read-only"),
        ("users", json!({"delete":true}), "read-only"),
        (
            "users",
            json!({"protectedRead":true}),
            "incompatible protectedRead",
        ),
        ("orders", json!({"scope":"user"}), "UUID"),
        ("orders", json!({"update":["customer_id"]}), "immutable"),
        ("orders", json!({"protectedRead":true}), "read-only"),
        ("orders", json!({"protectedRead":"true"}), "boolean"),
        ("orders", json!({"customerId":42}), "governance.json"),
        (
            "items",
            json!({"owner":"product_id","insert":[]}),
            "incompatible foreign key",
        ),
    ] {
        invalid(&grants(&policy, table, patch), &schema, reason);
    }
    for patch in [
        json!({"enumName":"not.sql"}),
        json!({"enumValues":[]}),
        json!({"enumValues":["DUP","DUP"]}),
        json!({"default":"unknown"}),
    ] {
        let mut bad = schema.clone();
        bad["orders"]["columns"][2] = changed(&status, patch);
        invalid(&policy, &bad, "requires review");
    }
}

#[test]
fn samples_limit_rows_ids_and_identity_count() {
    let profile = json!({"scope":"mapped","owner":"id"});
    let contract = json!({"version":2,"tables":{"people":profile,"accounts":profile,"products":{"scope":"shared","select":["name"]}}});
    let rows = |n: u64| {
        (1..=n)
            .map(|i| json!({"id":i,"name":"Example"}))
            .collect::<Vec<_>>()
    };
    samples::validate(
        &json!({"products":rows(20),"people":[{"id":9007199254740991u64}]}),
        &contract,
    )
    .unwrap();
    for input in [
        json!({"people":[{"id":0}]}),
        json!({"people":[{"id":9007199254740992u64}]}),
        json!({"people":[{"id":1}],"accounts":[{"id":1}]}),
        json!({"products":[{"id":1},{"id":1}]}),
        json!({"products":rows(21)}),
        json!({"products":[]}),
        json!({"unknown":[{"id":1}]}),
    ] {
        assert!(samples::validate(&input, &contract).is_err(), "{input}");
    }
}
