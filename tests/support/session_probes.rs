use super::*;

#[tokio::test]
async fn empty_session_probes_have_an_independent_budget_and_preserve_credential_throttling() {
    let w = World::start(false).await;
    let endpoint = format!("{}/api/v1/session", w.url);
    for _ in 0..24 {
        let response = w.client.get(&endpoint).send().await.unwrap();
        assert_eq!(response.status(), 401);
    }
    // Actual credential guesses still consume the five-attempt source budget.
    for _ in 0..5 {
        let response = w
            .client
            .post(&endpoint)
            .bearer_auth("wrong-credential")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 401);
    }
    assert_eq!(
        w.client
            .post(&endpoint)
            .bearer_auth("wrong-credential")
            .send()
            .await
            .unwrap()
            .status(),
        429
    );
    assert_eq!(
        w.client
            .get(&endpoint)
            .header("Cookie", "zeesm_session=invalid")
            .send()
            .await
            .unwrap()
            .status(),
        429
    );
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/resources", w.url))
            .send()
            .await
            .unwrap()
            .status(),
        429
    );
    assert_eq!(
        w.client
            .get(&endpoint)
            .header("Origin", "https://foreign.invalid")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let mut limited = false;
    for _ in 0..100 {
        let response = w.client.get(&endpoint).send().await.unwrap();
        match response.status().as_u16() {
            401 => {}
            429 => {
                limited = true;
                break;
            }
            status => panic!("unexpected probe status {status}"),
        }
    }
    assert!(limited, "session probes were not bounded");
    let response = w
        .client
        .post(&endpoint)
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(response.json::<Value>().await.unwrap()["csrf_token"].is_string());
    assert_eq!(
        w.get("/api/v1/resources").await["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}
