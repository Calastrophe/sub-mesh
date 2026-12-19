use super::*;
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn setup(env_project: Option<&str>) -> Setup {
    Setup {
        env_project: env_project.map(str::to_owned),
        poll_interval: Duration::ZERO,
        poll_attempts: 3,
    }
}

fn credentials() -> Credentials {
    Credentials {
        access_token: "ya29.token".to_owned(),
        refresh_token: None,
        expires_at: None,
        chatgpt_account_id: None,
        email: None,
        gemini_project_id: None,
    }
}

fn endpoints(server: &MockServer) -> Endpoints {
    let mut endpoints = Endpoints::new(Provider::Gemini);
    endpoints.upstream_base = format!("{}/", server.uri()).parse().unwrap();
    endpoints
}

fn metadata() -> Value {
    json!({"ideType": "IDE_UNSPECIFIED", "platform": "PLATFORM_UNSPECIFIED", "pluginType": "GEMINI"})
}

async fn mock_load(server: &MockServer, request: Value, response: Value) {
    Mock::given(method("POST"))
        .and(path("/v1internal:loadCodeAssist"))
        .and(header("authorization", "Bearer ya29.token"))
        .and(body_json(request))
        .respond_with(ResponseTemplate::new(200).set_body_json(response))
        .expect(1)
        .mount(server)
        .await;
}

async fn discover(server: &MockServer, env: Option<&str>) -> Result<String, ProviderError> {
    discover_project(
        &reqwest::Client::new(),
        &endpoints(server),
        &credentials(),
        &setup(env),
    )
    .await
}

#[tokio::test]
async fn an_onboarded_account_names_its_project() {
    for project in [json!("managed-1"), json!({"id": "managed-1", "name": "x"})] {
        let server = MockServer::start().await;
        mock_load(
            &server,
            json!({"metadata": metadata()}),
            json!({"currentTier": {"id": "standard-tier"}, "cloudaicompanionProject": project}),
        )
        .await;
        assert_eq!(discover(&server, None).await.unwrap(), "managed-1");
    }
}

#[tokio::test]
async fn an_onboarded_account_without_a_project_uses_the_env_one() {
    let server = MockServer::start().await;
    let mut sent = metadata();
    sent["duetProject"] = json!("my-proj");
    mock_load(
        &server,
        json!({"cloudaicompanionProject": "my-proj", "metadata": sent}),
        json!({"currentTier": {"id": "standard-tier"}}),
    )
    .await;
    assert_eq!(discover(&server, Some("my-proj")).await.unwrap(), "my-proj");
}

#[tokio::test]
async fn no_project_at_all_is_an_error_that_says_what_to_set() {
    let server = MockServer::start().await;
    mock_load(
        &server,
        json!({"metadata": metadata()}),
        json!({"currentTier": {"id": "standard-tier"},
               "ineligibleTiers": [{"reasonMessage": "Workspace account"}]}),
    )
    .await;
    let error = discover(&server, None).await.unwrap_err().to_string();
    assert!(error.contains("GOOGLE_CLOUD_PROJECT"), "{error}");
    assert!(error.contains("Workspace account"), "{error}");
}

#[tokio::test]
async fn a_numeric_project_is_refused_without_a_request() {
    let server = MockServer::start().await;
    let error = discover(&server, Some("123456")).await.unwrap_err();
    assert!(error.to_string().contains("project id"), "{error}");
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_new_account_is_onboarded_and_polled_until_done() {
    let server = MockServer::start().await;
    let mut sent = metadata();
    sent["duetProject"] = json!("my-proj");
    mock_load(
        &server,
        json!({"cloudaicompanionProject": "my-proj", "metadata": sent}),
        json!({"allowedTiers": [{"id": "free-tier"}, {"id": "standard-tier", "isDefault": true}]}),
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/v1internal:onboardUser"))
        .and(body_json(json!({
            "tierId": "standard-tier",
            "cloudaicompanionProject": "my-proj",
            "metadata": sent,
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"name": "operations/op-1"})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1internal/operations/op-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "operations/op-1", "done": true,
            "response": {"cloudaicompanionProject": {"id": "onboarded-1"}},
        })))
        .expect(1)
        .mount(&server)
        .await;
    assert_eq!(
        discover(&server, Some("my-proj")).await.unwrap(),
        "onboarded-1"
    );
}

#[tokio::test]
async fn free_tier_onboarding_sends_no_project() {
    let server = MockServer::start().await;
    let mut sent = metadata();
    sent["duetProject"] = json!("my-proj");
    mock_load(
        &server,
        json!({"cloudaicompanionProject": "my-proj", "metadata": sent}),
        json!({"allowedTiers": [{"id": "free-tier", "isDefault": true}]}),
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/v1internal:onboardUser"))
        .and(body_json(
            json!({"tierId": "free-tier", "metadata": metadata()}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "done": true,
            "response": {"cloudaicompanionProject": {"id": "free-managed"}},
        })))
        .expect(1)
        .mount(&server)
        .await;
    assert_eq!(
        discover(&server, Some("my-proj")).await.unwrap(),
        "free-managed"
    );
}

async fn mock_onboarding_with_env(server: &MockServer, operation: Value) {
    let mut sent = metadata();
    sent["duetProject"] = json!("my-proj");
    mock_load(
        server,
        json!({"cloudaicompanionProject": "my-proj", "metadata": sent}),
        json!({}),
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/v1internal:onboardUser"))
        .respond_with(ResponseTemplate::new(200).set_body_json(operation))
        .expect(1)
        .mount(server)
        .await;
}

#[tokio::test]
async fn onboarding_errors_take_precedence_over_the_env_project() {
    let server = MockServer::start().await;
    mock_onboarding_with_env(
        &server,
        json!({"done": true, "error": {"code": 7, "message": "Access denied"}}),
    )
    .await;
    let error = discover(&server, Some("my-proj")).await.unwrap_err();
    assert!(error.to_string().contains("onboarding failed"), "{error}");
}

#[tokio::test]
async fn onboarding_stops_on_a_polled_error() {
    let server = MockServer::start().await;
    mock_onboarding_with_env(&server, json!({"name": "operations/op-1"})).await;
    Mock::given(method("GET"))
        .and(path("/v1internal/operations/op-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "operations/op-1", "error": {"code": 7, "message": "Access denied"},
        })))
        .expect(1)
        .mount(&server)
        .await;
    let error = discover(&server, Some("my-proj")).await.unwrap_err();
    assert!(error.to_string().contains("onboarding failed"), "{error}");
}

#[tokio::test]
async fn malformed_onboarding_cannot_use_the_env_project() {
    for operation in [
        json!(null),
        json!({}),
        json!({"done": false, "name": ""}),
        json!({"done": "true", "name": "operations/op-1"}),
        json!({"done": false, "response": {"cloudaicompanionProject": "premature"}}),
        json!({"done": true}),
        json!({"done": true, "response": []}),
    ] {
        let server = MockServer::start().await;
        mock_onboarding_with_env(&server, operation.clone()).await;
        let error = discover(&server, Some("my-proj")).await.unwrap_err();
        assert!(
            error.to_string().contains("malformed"),
            "{operation}: {error}"
        );
    }
}

#[tokio::test]
async fn successful_onboarding_without_a_project_uses_the_env_one() {
    let server = MockServer::start().await;
    mock_onboarding_with_env(&server, json!({"done": true, "response": {}})).await;
    assert_eq!(discover(&server, Some("my-proj")).await.unwrap(), "my-proj");
}

#[tokio::test]
async fn onboarding_that_never_finishes_times_out() {
    let server = MockServer::start().await;
    mock_load(&server, json!({"metadata": metadata()}), json!({})).await;
    Mock::given(method("POST"))
        .and(path("/v1internal:onboardUser"))
        .and(body_json(
            json!({"tierId": "legacy-tier", "metadata": metadata()}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"name": "operations/slow"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1internal/operations/slow"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"name": "operations/slow"})))
        .expect(u64::from(setup(None).poll_attempts))
        .mount(&server)
        .await;
    let error = discover(&server, None).await.unwrap_err();
    assert!(error.to_string().contains("timed out"), "{error}");
}

#[test]
fn identity_comes_from_the_id_token() {
    let tokens: TokenResponse = serde_json::from_value(json!({
        "access_token": "a",
        "id_token": jwt::tests::make_jwt(&json!({"email": "g@example.com"})),
    }))
    .unwrap();
    assert_eq!(identity(&tokens).email.as_deref(), Some("g@example.com"));
    let tokens: TokenResponse = serde_json::from_value(json!({"access_token": "a"})).unwrap();
    assert_eq!(identity(&tokens).email, None);
}

#[test]
fn the_quota_window_follows_the_model_with_the_most_left() {
    let windows = parse_usage(&json!({"buckets": [
        {"modelId": "gemini-3-pro", "remainingFraction": 0.0, "resetTime": "2026-12-02T00:00:00Z"},
        {"modelId": "gemini-3-flash", "remainingFraction": 0.75, "resetTime": "2026-12-02T08:00:00Z"},
        {"modelId": "other", "tokenType": "REQUESTS"},
    ]}));
    assert_eq!(windows.len(), 1);
    let window = &windows[0];
    assert_eq!(window.id, "daily");
    assert_eq!(window.duration_minutes, Some(1440));
    assert!((window.used - 0.25).abs() < 1e-9);
    assert!(!window.limited);
    assert_eq!(
        window.resets_at,
        DateTime::parse_from_rfc3339("2026-12-02T08:00:00Z")
            .ok()
            .map(|t| t.with_timezone(&Utc))
    );

    let spent = parse_usage(&json!({"buckets": [{"remainingFraction": 0}]}));
    assert!(spent[0].limited);
    assert_eq!(spent[0].used, 1.0);
    assert_eq!(spent[0].resets_at, None);

    assert!(parse_usage(&json!({"buckets": []})).is_empty());
    assert!(parse_usage(&json!({})).is_empty());
}
