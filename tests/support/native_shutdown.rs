#[cfg(unix)]
#[tokio::test]
async fn native_shutdown_closes_pairing_with_wire_confirmation_and_releases_coordinator() {
    let temp=tempfile::tempdir().unwrap();let audit=temp.path().join("pairing-audit");
    let mut w=World::start_extra(false,&["--pairing-audit",audit.to_str().unwrap()]).await;
    let mut body=request("network",NETWORK,"network.permit_join",json!({"seconds":120}));
    body["expected_revision"]=w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
    let admitted=w.submit(&body).await;
    assert_eq!(w.complete(admitted["operation_id"].as_str().unwrap()).await["status"],"succeeded");
    assert!(std::fs::read_to_string(&audit).unwrap().ends_with("pairing 120\nbroadcast 120\n"));
    let process=&mut w.daemon.as_mut().unwrap().0;
    assert_eq!(unsafe{libc::kill(process.id()as i32,libc::SIGTERM)},0);
    let start=std::time::Instant::now();
    loop {
        if let Some(status)=process.try_wait().unwrap(){assert!(status.success());break;}
        assert!(start.elapsed()<Wait::from_secs(10));
        tokio::time::sleep(Wait::from_millis(25)).await;
    }
    // Shutdown closes the coordinator's window and every router's.
    assert!(std::fs::read_to_string(&audit).unwrap().ends_with("pairing 120\nbroadcast 120\npairing 0\nbroadcast 0\n"));
    w.restart().await;
    assert_eq!(w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],"ready");
}
