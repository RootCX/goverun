use super::*;

fn change(original: &Value, patch: Value) -> Value {
    let mut copy = original.clone();
    copy.as_object_mut()
        .unwrap()
        .extend(patch.as_object().unwrap().clone());
    copy
}

#[test]
fn projections_require_review_and_preserve_column_boundaries() {
    let manifest = json!({"dataContract":[{"entityName":"customers","fields":[
        {"name":"id","type":"number","required":true},{"name":"First_Name","type":"text"},
        {"name":"password","type":"text","sensitive":true},{"name":"customer_id","type":"number","required":true}
    ]}]});
    let base = json!({"entity":"customers","select":["id","First_Name"]});
    let mapped = change(&base, json!({"scope":"mapped","owner":"id"}));
    let provision = change(
        &mapped,
        json!({"provision":{"First_Name":"displayName","password":"disabled"}}),
    );
    let project =
        |item: &Value, reviewed| projections(&manifest, std::slice::from_ref(item), reviewed);
    assert_eq!(
        project(&mapped, true).unwrap(),
        project(&provision, true).unwrap()
    );
    for patch in [
        json!({"protectedRead":true}),
        json!({"provision":"sql"}),
        json!({"owner":"customer_id"}),
    ] {
        assert!(project(&change(&provision, patch), true).is_err());
    }
    for item in [
        &mapped,
        &provision,
        &change(&base, json!({"scope":"shared"})),
    ] {
        assert!(project(item, false).is_err());
        assert_eq!(
            project(item, true).unwrap()["customers"].select,
            ["id", "First_Name"]
        );
        for patch in [
            json!({"delete":true}),
            json!({"update":["First_Name"]}),
            json!({"select":["password"]}),
            json!({"select":["id","id"]}),
        ] {
            assert!(project(&change(item, patch), true).is_err());
        }
    }
    let private = change(
        &mapped,
        json!({"owner":"customer_id","select":["id","customer_id","First_Name"]}),
    );
    for patch in [
        json!({"update":["customer_id"]}),
        json!({"insert":["First_Name"]}),
        json!({"protectedRead":true,"delete":true}),
    ] {
        assert!(project(&change(&private, patch), true).is_err());
    }
    let result = project(&change(&private, json!({"protectedRead":true})), true).unwrap();
    let grant = &result["customers"];
    assert!(
        grant.select.is_empty()
            && grant.update.is_empty()
            && grant.insert.is_empty()
            && !grant.delete
    );
    assert!(projections(&manifest, &[], true).is_err());
    assert!(projections(&manifest, &[mapped.clone(), mapped], true).is_err());
}

#[test]
fn only_reviewed_orm_clocks_are_writable() {
    let owner = json!({"name":"owner_id","type":"number","required":true});
    let created = json!({"name":"created_at","type":"timestamp","required":true});
    let updated = change(&created, json!({"name":"updated_at"}));
    let grant = json!({"entity":"tickets","owner":"owner_id","scope":"mapped",
            "select":["id","owner_id","created_at","updated_at"],
            "insert":["owner_id","created_at","updated_at"],"update":["updated_at"]});
    let review = |item: &Value, field: &Value| {
        projections(
            &json!({"dataContract":[{"entityName":"tickets","fields":[owner,created,field]}]}),
            std::slice::from_ref(item),
            true,
        )
    };
    let result = review(&grant, &updated).unwrap();
    assert_eq!(result["tickets"].update, ["updated_at"]);
    assert_eq!(
        result["tickets"].insert,
        ["owner_id", "created_at", "updated_at"]
    );
    let optional = change(&grant, json!({"insert":["owner_id","created_at"]}));
    let result = review(&optional, &change(&updated, json!({"required":false}))).unwrap();
    assert_eq!(result["tickets"].insert, ["owner_id", "created_at"]);
    for patch in [
        json!({"default_value":"now()"}),
        json!({"type":"text"}),
        json!({"sensitive":true}),
    ] {
        assert!(review(&grant, &change(&updated, patch)).is_err());
    }
    for patch in [
        json!({"update":["created_at"]}),
        json!({"insert":["owner_id","created_at"]}),
    ] {
        assert!(review(&change(&grant, patch), &updated).is_err());
    }
}

#[test]
fn only_explicit_read_and_invoke_on_exact_routes() {
    direct_policy(&json!({"POST reports/view":{"permissions":["tool:describe_app","app:assistant:invoke","app:expenses:notes.read.own","app:portal:files:read:*"],
        "agents":["assistant"],"tools":["describe_app"],"files":true,"workflows":["00112233-4455-6677-8899-aabbccddeeff"]}})).unwrap();
    for permission in [
        "*",
        "admin",
        "tool:mutate_data",
        "app:expenses:notes.update.own",
        "app:expenses:files:write:*",
    ] {
        assert!(direct_policy(&json!({"POST services":{"permissions":[permission]}})).is_err());
    }
    for patch in [
        json!({"tools":["call_action"]}),
        json!({"workflows":["bad-id"]}),
        json!({"files":"true"}),
        json!({"agents":["app/other"]}),
        json!({"tools":"describe_app"}),
        json!({"typo":1}),
    ] {
        assert!(direct_policy(&json!({"POST services":patch})).is_err());
    }
    for route in [
        "POST *",
        "POST /services",
        "post services",
        "GET x//y",
        "GET x?q=y",
    ] {
        assert!(direct_policy(&json!({(route):{"files":true}})).is_err());
    }
}

#[test]
fn callback_can_only_write_the_approved_column() -> Result<()> {
    let dir = tempfile::tempdir()?;
    fs::write(
        dir.path().join("manifest.json"),
        include_str!("../../../../../examples/onprem-governance/apps/expenses/manifest.json"),
    )?;
    let work = json!({"image":"fixture:1","collections":[{"entity":"notes","select":["body","id"],"update":["body"]}],
        "callbacks":[{"method":"@job","entity":"notes","field":"body"}]});
    let load = |value: &Value| {
        fs::write(dir.path().join("workload.json"), value.to_string()).unwrap();
        Package::load(dir.path(), None)
    };
    assert!(load(&work).is_ok());
    let mut invalid = work.clone();
    invalid["callbacks"][0]["field"] = "id".into();
    assert!(load(&invalid).is_err());
    let mut duplicate = work.clone();
    duplicate["callbacks"]
        .as_array_mut()
        .unwrap()
        .push(work["callbacks"][0].clone());
    assert!(load(&duplicate).is_err());
    for item in [
        json!({"select":["Body"]}),
        json!({"update":["tenant"]}),
        json!({"scope":"user"}),
        json!({"insert":["created_at"]}),
    ] {
        let mut invalid = work.clone();
        invalid["collections"][0] = change(&work["collections"][0], item);
        assert!(load(&invalid).is_err());
    }
    Ok(())
}
