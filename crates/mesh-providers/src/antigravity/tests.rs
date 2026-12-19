use super::*;
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn credentials() -> Credentials {
    Credentials {
        access_token: "ya29.token".to_owned(),
        refresh_token: None,
        expires_at: None,
        chatgpt_account_id: None,
        email: None,
        gemini_project_id: Some("agy-project".to_owned()),
    }
}

fn setup(env_project: Option<&str>) -> gemini::Setup {
    gemini::Setup {
        env_project: env_project.map(str::to_owned),
        poll_interval: Duration::ZERO,
        poll_attempts: 3,
    }
}

fn endpoints(server: &MockServer) -> Endpoints {
    let mut endpoints = Endpoints::new(Provider::Antigravity);
    endpoints.upstream_base = format!("{}/", server.uri()).parse().unwrap();
    endpoints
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

async fn mock_load(server: &MockServer, response: Value) {
    Mock::given(method("POST"))
        .and(path("/v1internal:loadCodeAssist"))
        .and(header("authorization", "Bearer ya29.token"))
        .and(header("user-agent", UPSTREAM_USER_AGENT))
        .and(body_json(json!({"metadata": {"ideType": "ANTIGRAVITY"}})))
        .respond_with(ResponseTemplate::new(200).set_body_json(response))
        .expect(1)
        .mount(server)
        .await;
}

fn object(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap()
}

#[tokio::test]
async fn a_loaded_account_names_its_project_in_any_spelling() {
    for answer in [
        json!({"cloudaicompanionProject": "p-1"}),
        json!({"cloudaicompanionProject": {"id": "p-1"}}),
        json!({"projectId": "p-1"}),
        json!({"project": {"id": "p-1"}}),
    ] {
        let server = MockServer::start().await;
        mock_load(&server, answer).await;
        assert_eq!(discover(&server, None).await.unwrap(), "p-1");
    }
}

#[tokio::test]
async fn a_new_account_is_onboarded_with_the_default_tier() {
    let server = MockServer::start().await;
    mock_load(
        &server,
        json!({"allowedTiers": [{"id": "free-tier"}, {"id": "standard-tier", "isDefault": true}]}),
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/v1internal:onboardUser"))
        .and(body_json(json!({
            "tier_id": "standard-tier",
            "metadata": {"ide_type": "ANTIGRAVITY", "ide_version": "2.29.0", "ide_name": "antigravity"},
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "done": true, "response": {"cloudaicompanionProject": {"id": "onboarded-1"}},
        })))
        .expect(1)
        .mount(&server)
        .await;
    assert_eq!(discover(&server, None).await.unwrap(), "onboarded-1");
}

#[tokio::test]
async fn onboarding_that_never_finishes_falls_back_to_the_env_project_or_fails() {
    for env in [Some("my-proj"), None] {
        let server = MockServer::start().await;
        mock_load(&server, json!({})).await;
        Mock::given(method("POST"))
            .and(path("/v1internal:onboardUser"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"done": false})))
            .expect(3)
            .mount(&server)
            .await;
        let found = discover(&server, env).await;
        match env {
            Some(project) => assert_eq!(found.unwrap(), project),
            None => {
                let error = found.unwrap_err().to_string();
                assert!(error.contains("GOOGLE_CLOUD_PROJECT"), "{error}");
            }
        }
    }
}

#[test]
fn auth_replaces_consumer_credentials_and_speaks_as_the_app() {
    let mut headers = HeaderMap::new();
    headers.insert("authorization", HeaderValue::from_static("Bearer mesh"));
    headers.insert("x-goog-api-key", HeaderValue::from_static("key"));
    headers.insert(
        USER_AGENT,
        HeaderValue::from_static("antigravity/cli/1.5.21"),
    );
    apply_auth(&credentials(), &mut headers);
    assert_eq!(headers["authorization"], "Bearer ya29.token");
    assert!(!headers.contains_key("x-goog-api-key"));
    assert_eq!(headers[USER_AGENT], UPSTREAM_USER_AGENT);

    let upstream = upstream_headers(&credentials());
    assert_eq!(upstream[CONTENT_TYPE], "application/json");
    assert_eq!(upstream["accept-encoding"], "identity");
    assert_eq!(upstream["authorization"], "Bearer ya29.token");
}

#[test]
fn the_quota_windows_follow_the_family_with_the_least_left() {
    let windows = parse_usage(&json!({"groups": [
        {"displayName": "Gemini", "buckets": [
            {"bucketId": "g-5h", "window": "5h", "remainingFraction": 0.25, "resetTime": "2026-12-04T03:00:00Z"},
            {"bucketId": "g-w", "window": "weekly", "remainingFraction": "0.5", "resetTime": "2026-12-08T00:00:00Z"},
        ]},
        {"displayName": "Claude", "buckets": [
            {"bucketId": "c-5h", "window": "5h", "remainingFraction": 0.75, "resetTime": "2026-12-04T05:00:00Z"},
            {"bucketId": "c-w", "window": "WEEKLY", "remainingFraction": 1.0},
            {"bucketId": "odd", "window": "monthly", "remainingFraction": 1.0},
        ]},
    ]}));
    assert_eq!(windows.len(), 2);
    let five = windows.iter().find(|w| w.id == "five_hour").unwrap();
    assert_eq!(five.duration_minutes, Some(300));
    assert!((five.used - 0.75).abs() < 1e-9);
    assert_eq!(
        five.resets_at,
        DateTime::parse_from_rfc3339("2026-12-04T03:00:00Z")
            .ok()
            .map(|t| t.with_timezone(&Utc))
    );
    let weekly = windows.iter().find(|w| w.id == "weekly").unwrap();
    assert_eq!(weekly.duration_minutes, Some(10_080));
    assert!((weekly.used - 0.5).abs() < 1e-9);
    assert_eq!(
        weekly.resets_at,
        DateTime::parse_from_rfc3339("2026-12-08T00:00:00Z")
            .ok()
            .map(|t| t.with_timezone(&Utc))
    );
    assert!(!weekly.limited);

    let spent = parse_usage(&json!({"groups": [{"buckets": [
        {"window": "5h", "resetTime": "2026-12-04T05:00:00Z"},
        {"window": "weekly"},
    ]}]}));
    assert_eq!(spent.len(), 1);
    assert!(spent[0].limited);
    assert_eq!(spent[0].used, 1.0);

    assert!(parse_usage(&json!({})).is_empty());
    assert!(parse_usage(&json!({"groups": [{"buckets": []}]})).is_empty());
}

#[test]
fn a_generate_body_is_wrapped_for_the_account_and_loses_what_a_consumer_may_not_send() {
    let body = br#"{
        "contents": [{"role": "user", "parts": [{"text": "hello"}]}],
        "system_instruction": {"parts": [{"text": "be brief"}]},
        "generationConfig": {"temperature": 0.2},
        "safetySettings": [{"category": "x"}],
        "model": "other-model",
        "project": "someone-elses",
        "enabledCreditTypes": ["GOOGLE_ONE_AI"],
        "enabled_credit_types": ["GOOGLE_ONE_AI"],
        "requestType": "web_search"
    }"#;
    let call = AntigravityCall::StreamGenerate {
        model: "gemini-3-flash",
    };
    let wrapped = object(&upstream_body(call, body, "agy-project").unwrap());
    assert_eq!(wrapped["model"], "gemini-3-flash");
    assert_eq!(wrapped["project"], "agy-project");
    assert_eq!(wrapped["userAgent"], "antigravity");
    assert_eq!(wrapped["requestType"], "agent");
    assert!(wrapped["requestId"].as_str().unwrap().starts_with("agent-"));
    assert_eq!(
        wrapped.as_object().unwrap().len(),
        6,
        "only the envelope: {wrapped}"
    );
    let request = wrapped["request"].as_object().unwrap();
    let mut names: Vec<&str> = request.keys().map(String::as_str).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "contents",
            "generationConfig",
            "sessionId",
            "systemInstruction"
        ]
    );
    assert_eq!(request["systemInstruction"]["parts"][0]["text"], "be brief");

    let again = object(&upstream_body(call, body, "agy-project").unwrap());
    assert_eq!(again["request"]["sessionId"], request["sessionId"]);
    assert_ne!(again["requestId"], wrapped["requestId"]);
    assert!(request["sessionId"].as_str().unwrap().starts_with('-'));
}

#[test]
fn a_consumer_session_id_and_image_models_are_kept_apart() {
    let body = br#"{"contents": [], "sessionId": "mine"}"#;
    let image = object(
        &upstream_body(
            AntigravityCall::Generate {
                model: "gemini-3.1-flash-image",
            },
            body,
            "p",
        )
        .unwrap(),
    );
    assert_eq!(image["request"]["sessionId"], "mine");
    assert_eq!(image["requestType"], "image_gen");
    assert!(
        image["requestId"]
            .as_str()
            .unwrap()
            .starts_with("image_gen/")
    );
}

#[test]
fn count_tokens_and_the_model_list_take_their_own_bodies() {
    let counted = object(
        &upstream_body(
            AntigravityCall::CountTokens { model: "m" },
            br#"{"contents": [{"parts": [{"text": "x"}]}], "toolConfig": {}, "model": "m"}"#,
            "p",
        )
        .unwrap(),
    );
    assert_eq!(
        counted,
        json!({"request": {"contents": [{"parts": [{"text": "x"}]}]}})
    );
    let listed = object(&upstream_body(AntigravityCall::ListModels, b"", "p").unwrap());
    assert_eq!(listed, json!({"project": "p"}));
    assert!(upstream_body(AntigravityCall::Generate { model: "m" }, b"[1]", "p").is_err());
    assert!(upstream_body(AntigravityCall::Generate { model: "m" }, b"", "p").is_err());
}

#[test]
fn upstream_paths_name_the_cloud_code_method() {
    assert_eq!(
        upstream_path(AntigravityCall::StreamGenerate { model: "m" }),
        "v1internal:streamGenerateContent?alt=sse"
    );
    assert_eq!(
        upstream_path(AntigravityCall::Generate { model: "m" }),
        "v1internal:generateContent"
    );
    assert_eq!(
        upstream_path(AntigravityCall::ListModels),
        "v1internal:fetchAvailableModels"
    );
}

#[test]
fn documents_are_unwrapped_and_errors_pass() {
    let body = br#"{"response": {"candidates": [], "usageMetadata": {"totalTokenCount": 3}}, "traceId": "t"}"#;
    assert_eq!(
        object(&unwrap_document(body).unwrap()),
        json!({"candidates": [], "usageMetadata": {"totalTokenCount": 3}})
    );
    assert_eq!(unwrap_document(br#"{"error": {"code": 429}}"#), None);
    assert_eq!(unwrap_document(br#"{"totalTokens": 5}"#), None);
    assert_eq!(unwrap_document(b"not json"), None);
}

#[test]
fn an_event_stream_is_unwrapped_whatever_its_chunks() {
    let upstream = concat!(
        "data: {\"response\": {\"candidates\": [{\"content\": {\"parts\": [{\"text\": \"Hi\"}]}}]}, \"traceId\": \"t\"}\r\n\r\n",
        "data: {\"response\": {\"usageMetadata\": {\"promptTokenCount\": 5}}, \"traceId\": \"t\"}\r\n\r\n",
        ": comment\n",
        "data: {\"error\": {\"code\": 500}}\n\n",
        "data: [DONE]",
    );
    let expected = concat!(
        "data: {\"candidates\": [{\"content\": {\"parts\": [{\"text\": \"Hi\"}]}}]}\r\n\r\n",
        "data: {\"usageMetadata\": {\"promptTokenCount\": 5}}\r\n\r\n",
        ": comment\n",
        "data: {\"error\": {\"code\": 500}}\n\n",
        "data: [DONE]",
    );
    for size in [1, 7, upstream.len()] {
        let mut unwrapper = EventUnwrapper::default();
        let mut out = Vec::new();
        for chunk in upstream.as_bytes().chunks(size) {
            out.extend(unwrapper.push(chunk));
        }
        out.extend(unwrapper.finish());
        assert_eq!(
            String::from_utf8(out).unwrap(),
            expected,
            "chunks of {size}"
        );
    }
}

#[test]
fn the_model_list_is_the_gemini_api_list_without_internal_models() {
    let answer = json!({"models": {
        "gemini-3-flash": {"displayName": "Gemini 3 Flash", "maxTokens": 1048576, "maxOutputTokens": "65536"},
        "claude-sonnet-4-5": {"displayName": "Claude Sonnet 4.5"},
        "chat_20706": {},
        "tab_flash_lite_preview": {},
        "bad/id": {},
    }, "webSearchModelIds": ["x"]});
    let list = object(&model_list(&serde_json::to_vec(&answer).unwrap()).unwrap());
    let models = list["models"].as_array().unwrap();
    let names: Vec<&str> = models.iter().map(|m| m["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["models/claude-sonnet-4-5", "models/gemini-3-flash"]);
    assert_eq!(models[1]["inputTokenLimit"], 1_048_576);
    assert_eq!(models[1]["outputTokenLimit"], 65_536);
    assert_eq!(models[1]["displayName"], "Gemini 3 Flash");
    assert_eq!(models[0]["baseModelId"], "claude-sonnet-4-5");
    assert!(model_list(br#"{"models": []}"#).is_none());
    assert!(model_list(b"{}").is_none());
}
