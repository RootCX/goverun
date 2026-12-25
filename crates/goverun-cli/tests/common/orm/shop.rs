//! Tenant and fixture paths deliberately use different installations.
use super::super::{Web, client};
use super::{source::Source, waves::request};
use crate::Tenant;
use serde_json::{Value, json};
use std::fs;
use uuid::Uuid;

fn mapped(fields: &[&str], update: &[&str], remove: bool) -> Value {
    let mut insert = vec!["customer_id"];
    insert.extend_from_slice(fields);
    json!({"scope":"mapped","owner":"customer_id","select":fields,
        "insert":insert,"update":update,"delete":remove})
}

pub(super) fn configure(t: &Tenant, db: &mut Source) {
    db.prepare(t, "shop");
    let path = t.root.path().join("shop/governance.json");
    let mut draft: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let tables = json!({
        "product_information":{"scope":"shared",
            "select":["product_name","product_info","product_category","product_img_url","discount_product_price","mrp_product_price"],
            "insert":[],"update":[],"delete":false},
        "users":{"scope":"mapped","owner":"id","importOnly":["password","created_at"],
            "select":["email","name","is_oauth_user"],"insert":[],"update":[],"delete":false},
        "cart":mapped(&["product_id","quantity"],&["quantity"],true),
        "orders":mapped(&["status","payment_id","order_date","order_total_price"],&[],false),
        "order_item":{"scope":"parent","owner":"order_id","select":["product_id","quantity","price"],
            "insert":["order_id","product_id","quantity","price"],"update":[],"delete":false},
        "shipping_detail":mapped(&["First_Name","Last_Name","Email","Shipping_Address","City","State","Pin_Code"],&[],false),
        "user_wishlist":mapped(&["product_id","in_wishlist"],&["in_wishlist"],false),
    });
    assert_eq!(draft["appId"], "shop");
    assert_eq!(draft["version"], 2);
    assert_eq!(
        draft["tables"].as_object().unwrap().len(),
        tables.as_object().unwrap().len()
    );
    for name in tables.as_object().unwrap().keys() {
        assert_eq!(
            draft["tables"][name],
            json!({"scope":"","owner":"","select":[],"insert":[],"update":[],"delete":false})
        );
    }
    draft["tables"] = tables;
    fs::write(path, serde_json::to_vec_pretty(&draft).unwrap()).unwrap();
    t.success(&["deploy", "shop"], None);
}

fn seed(t: &Tenant, table: &str, rows: Vec<Value>) {
    let name = format!("{table}.json");
    let mut file = tempfile::NamedTempFile::new_in(t.root.path()).unwrap();
    serde_json::to_writer(&mut file, &json!({"table":table,"rows":rows})).unwrap();
    file.persist_noclobber(t.root.path().join(&name)).unwrap();
    let out = t.success(&["seed", "--app", "shop", &name], None);
    assert!(out.contains("Seeded shop"));
}

#[test]
#[ignore = "requires local Docker, Core, SQL and the SQLAlchemy shop"]
fn local_fixture_import_and_mapping() {
    let mut t = Tenant::new();
    t.fixture = true;
    t.project = format!("gvrtest{}", &Uuid::new_v4().simple().to_string()[..12]);
    let mut db = Source::new(&t);
    configure(&t, &mut db);
    let history = t.success(&["audit", "shop", "--raw"], None);
    assert!(history.lines().any(|line| line.starts_with("Schema")));
    let products=["Notebook","Pencil"].iter().enumerate().map(|(i,name)|json!({
        "id":i+1,"product_name":name,"product_info":"Synthetic","product_category":"Stationery",
        "product_img_url":"/fixture.png","discount_product_price":10+i,"mrp_product_price":12+i
    })).collect();
    seed(&t, "product_information", products);
    let people = (1..=200)
        .map(|id| {
            json!({
                "password":"!disabled","created_at":"2001-01-01T00:00:00Z",
                "id":id,"name":if id==42{"Paul".to_owned()}else{format!("Customer {id}")},
                "email":format!("customer{id}@example.test"),"is_oauth_user":false
            })
        })
        .collect();
    seed(&t, "users", people);
    let sql = |query: &str| super::super::load::tenant_sql(&t, query);
    assert_eq!(
        sql("SELECT count(*) FROM shop.users WHERE password='!disabled';"),
        "200"
    );
    assert_eq!(sql("SELECT count(*) FROM rootcx_system.audit_log WHERE table_schema='shop'
        AND table_name='users' AND operation='INSERT' AND NOT (new_record ?| array['password','created_at']);"),"200");
    for role in [
        "pool_shop",
        "rootcx_app_executor",
        "goverun_protected_reader",
    ] {
        assert_eq!(
            sql(&format!(
                "SELECT has_column_privilege('{role}','shop.users','password','SELECT,INSERT,UPDATE');"
            )),
            "f"
        );
    }
    assert_eq!(sql("SELECT count(*) FROM shop.product_information;"), "2");
    t.success(&["access", "shop", "editor-delete", "paul"], None);
    t.success(&["link-user", "--app", "shop", "paul", "42"], None);
    let link = t.success(&["login", "shop", "paul"], None);
    let web = Web::exchange(&t, client(), "shop", &link, true);
    let read = || request(&web, "read", None).data;
    assert_eq!(read()["customer"], 42);
    let denied = t.run(&["unlink-user", "--app", "shop", "paul", "1"], None);
    assert!(!denied.status.success() && String::from_utf8_lossy(&denied.stderr).contains("409"));
    assert_eq!(read()["customer"], 42);
    t.success(&["unlink-user", "--app", "shop", "paul", "42"], None);
    let data = read();
    assert!(data["customer"].is_null());
    assert_eq!(data["products"], json!([1, 2]));
    assert_eq!(data["users"], json!([]));
    t.success(&["link-user", "--app", "shop", "paul", "42"], None);
    assert_eq!(read()["customer"], 42);
    t.success(&["access", "shop", "none", "paul"], None);
    assert_eq!(request(&web, "read", None).status, 403);
}
