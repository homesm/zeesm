#[tokio::test]
async fn native_leave_reports_acceptance_rejection_or_uncertainty() {
    for (mode, status) in [("normal","succeeded"),("reject","failed"),("drop","unknown")] {
        let audit_dir=tempfile::tempdir().unwrap();let audit=audit_dir.path().join("leave-audit");
        let mut w=World::start_extra(false,&["--leave-response",mode,"--leave-audit",audit.to_str().unwrap()]).await;
        let resource=w.get("/api/v1/resources").await["items"][0].clone();
        let id=resource["id"].as_str().unwrap();
        let mut body=request("resource",id,"device.leave",json!({"rejoin":true,"remove_children":true}));
        body["expected_revision"]=resource["revision"].clone();body["timeout_ms"]=json!(1200);
        assert!(!audit.exists());
        let accepted=w.submit(&body).await;let opid=accepted["operation_id"].as_str().unwrap();
        let done=w.complete(opid).await;
        assert_eq!(done["status"],status,"{mode}: {done}");
        if mode=="normal" {
            assert_eq!(done["result"]["leave_requested"],true);
            assert_eq!(done["result"]["departure_observed"],false);
            assert_eq!(done["result"]["local_record_retained"],true);
            assert!(done["evidence"].as_array().unwrap().iter().all(|e|e["kind"]!="observed_state"));
        }
        assert_eq!(std::fs::read_to_string(&audit).unwrap(),"leave 192\n");
        assert_eq!(w.get(&format!("/api/v1/resources/{id}")).await["components"],resource["components"]);
        w.restart().await;
        assert_eq!(w.get(&format!("/api/v1/operations/{opid}")).await,done);
        assert_eq!(w.submit(&body).await["operation_id"],accepted["operation_id"]);
        assert_eq!(std::fs::read_to_string(&audit).unwrap(),"leave 192\n","leave must never replay on restart or idempotent retry");
    }
}
