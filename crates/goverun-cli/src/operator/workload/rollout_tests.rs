use super::*;

fn state() -> Value {
    let config = json!({"appId":"shop","rolloutId":"a".repeat(32),"replicas":2,"image":"shop:1","connectorImage":"sql:1","runtimeClassName":"gvisor"});
    let labels = json!({"component":"application","execution":"shop-pool","goverun.io/rollout":config["rolloutId"]});
    let service = json!({"spec":{"clusterIP":"10.1.1.1","selector":labels}});
    let deploy = json!({"metadata":{"generation":4},"spec":{"replicas":2,"template":{"metadata":{"labels":labels}}},
        "status":{"observedGeneration":4,"replicas":2,"updatedReplicas":2,"availableReplicas":2,"readyReplicas":2}});
    let mut pods = Vec::new();
    let mut endpoints = Vec::new();
    for uid in ["1", "2"] {
        let ip = format!("10.1.2.{uid}");
        pods.push(json!({"metadata":{"uid":uid,"labels":labels,"deletionTimestamp":null},
            "spec":{"runtimeClassName":"gvisor","containers":[{"name":"app","image":"shop:1"},{"name":"connector","image":"sql:1"}]},
            "status":{"phase":"Running","conditions":[{"type":"Ready","status":"True"}],"podIPs":[{"ip":ip}]}}));
        endpoints.push(json!({"targetRef":{"kind":"Pod","uid":uid},"addresses":[ip],"conditions":{"ready":true,"terminating":false,"serving":true}}));
    }
    json!({"config":config,"deployment":deploy,"service":service,"pods":pods,"slices":[{"addressType":"IPv4","ports":[{"port":8443,"protocol":"TCP"}],"endpoints":endpoints}]})
}

fn address(v: &Value) -> Result<Option<IpAddr>> {
    ready(
        &v["config"],
        &v["deployment"],
        &v["service"],
        v["pods"].as_array().unwrap(),
        v["slices"].as_array().unwrap(),
    )
}

#[test]
fn wait_for_every_current_pod_and_its_own_endpoint() -> Result<()> {
    let v = state();
    assert_eq!(address(&v)?, Some("10.1.1.1".parse()?));
    for (path, value) in [
        ("/deployment/status/observedGeneration", json!(3)),
        ("/deployment/status/updatedReplicas", json!(1)),
        ("/pods/1/metadata/deletionTimestamp", json!("now")),
        ("/pods/1/metadata/labels/goverun.io~1rollout", json!("old")),
        ("/pods/1/status/conditions", json!([])),
        ("/slices/0/endpoints/1/conditions/ready", json!(false)),
        ("/slices/0/endpoints/1/conditions/terminating", json!(true)),
        ("/slices/0/endpoints/1/conditions/serving", json!(false)),
        ("/slices/0/endpoints/0/addresses", json!(["10.1.2.2"])),
        ("/slices/0/endpoints/0/targetRef/uid", json!("stale")),
        (
            "/slices/0/endpoints",
            json!([v["slices"][0]["endpoints"][0]]),
        ),
        ("/slices/0/ports/0/port", json!(443)),
        ("/slices/0/addressType", json!("IPv6")),
    ] {
        let mut changing = v.clone();
        *changing.pointer_mut(path).unwrap() = value;
        assert_eq!(address(&changing)?, None, "{path}");
    }
    let mut stale = v["pods"][0].clone();
    stale["metadata"]["uid"] = "old".into();
    stale["metadata"]["deletionTimestamp"] = "now".into();
    let mut v = v;
    v["pods"].as_array_mut().unwrap().push(stale);
    assert_eq!(address(&v)?, None);
    v["pods"][2]["status"]["phase"] = "Succeeded".into();
    assert_eq!(address(&v)?, Some("10.1.1.1".parse()?));
    Ok(())
}

#[test]
fn reject_unapproved_pod_images_sandbox_or_selectors() {
    for (path, value) in [
        ("/service/spec/selector", json!({})),
        ("/deployment/spec/replicas", json!(1)),
        ("/pods/0/spec/runtimeClassName", json!("unapproved")),
        ("/pods/0/spec/containers/0/image", json!("wrong")),
        ("/pods/0/spec/containers/1/image", json!("wrong")),
    ] {
        let mut v = state();
        *v.pointer_mut(path).unwrap() = value;
        assert!(address(&v).is_err(), "{path}");
    }
}
