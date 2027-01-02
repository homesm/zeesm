#[tokio::test]
async fn native_reporting_binding_targets_the_verified_network_coordinator() {
    let mut w=World::start(false).await;
    let r=w.get("/api/v1/resources").await["items"][0].clone();
    let c=r["components"].as_array().unwrap().iter().find(|c|c["key"]=="temperature").unwrap();
    let n=w.get(&format!("/api/v1/networks/{NETWORK}")).await;
    let op=w.execute("network",NETWORK,"binding.set",json!({"source":c["id"],"cluster":1026,"destination":{"kind":"network","id":NETWORK}})).await;
    assert_eq!(op["status"],"succeeded","{op}");
    assert_eq!(op["result"]["binding"]["destination"]["ieee"],n["coordinator_identity"]["coordinator_ieee"]);
    assert_eq!(op["result"]["binding"]["destination"]["endpoint"],1);
    let binding=op["result"]["binding_id"].as_str().unwrap();
    w.restart().await;
    assert_eq!(w.execute("binding",binding,"binding.read",json!({})).await["status"],"succeeded");
    assert_eq!(w.execute("binding",binding,"binding.remove",json!({})).await["status"],"succeeded");
}

#[tokio::test]
async fn native_reporting_configures_reads_disables_and_restores_defaults() {
    let mut w=World::start_extra(false,&["--standard-capabilities"]).await;
    let r=w.get("/api/v1/resources").await["items"][0].clone();
    let interview=w.get(&format!("/api/v1/resources/{}/interview",r["id"].as_str().unwrap())).await;
    let options=interview["reporting"].as_array().unwrap();
    assert_eq!(options.len(),8);
    for item in options {
        let component=item["component_id"].as_str().unwrap();
        let mut args=json!({"property":item["property"],"minimum_interval_s":5,"maximum_interval_s":300});
        if item["change_required"]==true {args["change_raw"]=json!(10);}
        let mut body=request("component",component,"reporting.configure",args);
        body["expected_revision"]=r["revision"].clone();
        let accepted=w.submit(&body).await;
        let op=w.complete(accepted["operation_id"].as_str().unwrap()).await;
        assert_eq!(op["status"],"succeeded","{op}");assert_eq!(op["result"]["verified"],true);
        assert_eq!(op["result"]["configuration"]["minimum_interval_s"],5);
        assert_eq!(op["result"]["configuration"]["maximum_interval_s"],300);
        assert!(op["evidence"].as_array().unwrap().iter().all(|e|e["kind"]!="observed_state"));
        assert_eq!(w.submit(&body).await["operation_id"],accepted["operation_id"]);
        let read=w.execute("component",component,"reporting.read",json!({"property":item["property"]})).await;
        assert_eq!(read["result"],op["result"]);
        // Respect the public principal budget while exercising all eight mappings.
        tokio::time::sleep(Wait::from_millis(400)).await;
    }
    let temperature=options.iter().find(|v|v["property"]=="temperature").unwrap();
    let component=temperature["component_id"].as_str().unwrap();
    w.restart().await;
    let read=w.execute("component",component,"reporting.read",json!({"property":"temperature"})).await;
    assert_eq!(read["result"]["configuration"]["change_raw"],10);
    let revision=w.get(&format!("/api/v1/resources/{}",r["id"].as_str().unwrap())).await["revision"].clone();
    for (min,max,mode) in [(0,0,"change_only"),(0,65535,"disabled"),(65535,0,"periodic_and_change")] {
        let mut body=request("component",component,"reporting.configure",json!({"property":"temperature","minimum_interval_s":min,"maximum_interval_s":max,"change_raw":0}));
        body["expected_revision"]=revision.clone();
        let accepted=w.submit(&body).await;let op=w.complete(accepted["operation_id"].as_str().unwrap()).await;
        assert_eq!(op["status"],"succeeded","{op}");assert_eq!(op["result"]["configuration"]["mode"],mode);
        if min==65535 {assert_eq!(op["result"]["configuration"]["maximum_interval_s"],600);}
        if max==65535 {assert_eq!(op["result"]["configuration"]["configuration_retained"],false);}
    }
}

#[tokio::test]
async fn native_reporting_rejection_and_lost_or_mismatched_readback_never_claim_confirmation() {
    for (flag,status) in [("--reject-reporting","failed"),("--mismatch-reporting-readback","unknown"),("--drop-reporting-readback","unknown")] {
        let w=World::start_extra(false,&[flag]).await;
        let r=w.get("/api/v1/resources").await["items"][0].clone();
        let c=r["components"].as_array().unwrap().iter().find(|c|c["key"]=="temperature").unwrap();
        let mut body=request("component",c["id"].as_str().unwrap(),"reporting.configure",json!({"property":"temperature","minimum_interval_s":5,"maximum_interval_s":300,"change_raw":10}));
        body["expected_revision"]=r["revision"].clone();body["timeout_ms"]=json!(1500);
        let accepted=w.submit(&body).await;let op=w.complete(accepted["operation_id"].as_str().unwrap()).await;
        assert_eq!(op["status"],status,"{flag}: {op}");
        assert!(op["evidence"].as_array().unwrap().iter().all(|e|e["kind"]!="observed_state"));
    }
}
