mod common;
use common::Running;

#[tokio::test]
async fn health_and_auth_static_contract() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
    std::fs::create_dir_all(&root).unwrap();
    let temp = tempfile::tempdir_in(root).unwrap();
    std::fs::write(temp.path().join("index.html"), "fixture index").unwrap();
    std::fs::create_dir(temp.path().join("assets")).unwrap();
    std::fs::write(temp.path().join("assets/hash.js"), "fixture script").unwrap();
    let app = Running::start(
        Some("test-token"),
        Some("https://trusted.invalid"),
        temp.path().into(),
    )
    .await;
    let health = app.http("GET", "/healthz", "").await;
    assert!(
        health.starts_with("HTTP/1.1 200") && health.ends_with("ok"),
        "{health}"
    );
    let auth = app.http("GET", "/auth", "").await;
    assert!(
        auth.starts_with("HTTP/1.1 200") && auth.ends_with(r#"{"required":true}"#),
        "{auth}"
    );
    for path in ["/", "/client/route", "/server/view"] {
        let response = app.http("GET", path, "").await;
        assert!(
            response.starts_with("HTTP/1.1 200") && response.ends_with("fixture index"),
            "{response}"
        );
        assert!(response.contains("cache-control: no-cache"));
        assert!(
            response
                .to_ascii_lowercase()
                .contains("content-type: text/html; charset=utf-8")
        );
    }
    let response = app.http("GET", "/assets/hash.js", "").await;
    assert!(
        response.starts_with("HTTP/1.1 200") && response.ends_with("fixture script"),
        "{response}"
    );
    assert!(response.contains("immutable"));
    assert!(
        response
            .to_ascii_lowercase()
            .contains("content-type: text/javascript; charset=utf-8")
    );
    let missing = app.http("GET", "/missing.js", "").await;
    assert!(missing.ends_with("Not found"));
    assert!(
        app.http("GET", "/missing.js", "")
            .await
            .starts_with("HTTP/1.1 404")
    );
    assert!(
        app.http("GET", "/%2e%2e/secret.txt", "")
            .await
            .starts_with("HTTP/1.1 404")
    );
    assert!(
        app.http("GET", "/%5csecret.txt", "")
            .await
            .starts_with("HTTP/1.1 404")
    );
    assert!(
        app.http("GET", "/files/download", "")
            .await
            .starts_with("HTTP/1.1 401")
    );
    // Complete pinned GatewayCompatibilityTest.routesAndStaticContract table.
    let registered: serde_json::Value =
        serde_json::from_str(include_str!("../../../tests/compatibility/contracts.json")).unwrap();
    let cases = registered["http"].as_array().unwrap();
    assert_eq!(cases.len(), 30);
    for route in cases {
        let verb = route["method"].as_str().unwrap();
        let path = route["sample_request"].as_str().unwrap();
        let expected = route["expected_status"].as_u64().unwrap();
        let raw = app.http(verb, path, "").await;
        assert!(
            raw.starts_with(&format!("HTTP/1.1 {expected} ")),
            "{verb} {path} expected {expected}; got {}",
            raw.lines().next().unwrap()
        );
        let (head, body) = raw.split_once("\r\n\r\n").unwrap();
        match (verb, path) {
            ("DELETE", "/account/resume") => {
                let line = head
                    .lines()
                    .find(|s| s.to_ascii_lowercase().starts_with("set-cookie:"))
                    .unwrap()
                    .to_ascii_lowercase();
                for attribute in ["httponly", "samesite=lax", "max-age=0"] {
                    assert!(line.contains(attribute));
                }
            }
            ("GET", "/auth/github/status") | ("GET", "/auth/mapay/status") => {
                let payload: serde_json::Value = serde_json::from_str(body).unwrap();
                if path.contains("github") {
                    assert_eq!(payload["bound"], false);
                } else {
                    assert!(payload.get("bindings").is_some());
                }
            }
            _ => {}
        }
    }
    let blocked = app
        .http(
            "POST",
            "/rtc/token",
            "Origin: https://untrusted.invalid\r\n",
        )
        .await;
    assert!(blocked.starts_with("HTTP/1.1 403 "));
    let cors = app.http("OPTIONS", "/auth", "Origin: https://trusted.invalid\r\nAccess-Control-Request-Method: GET\r\nAccess-Control-Request-Headers: x-file-token\r\n").await;
    assert!(
        cors.to_ascii_lowercase()
            .contains("access-control-allow-origin: https://trusted.invalid")
    );
    assert!(
        cors.to_ascii_lowercase()
            .contains("access-control-allow-credentials: true")
    );
    assert!(
        !app.http("GET", "/auth", "Origin: https://untrusted.invalid\r\n")
            .await
            .to_ascii_lowercase()
            .contains("access-control-allow-origin: https://untrusted.invalid")
    );
    app.stop().await;
}

#[tokio::test]
async fn auth_without_token_and_static_missing() {
    let app = Running::start(None, None, "nonexistent-test-web-dist".into()).await;
    assert!(
        app.http("GET", "/auth", "")
            .await
            .ends_with(r#"{"required":false}"#)
    );
    assert!(app.http("GET", "/", "").await.starts_with("HTTP/1.1 404"));
    app.stop().await;
}
