//! Antigravity (Google Antigravity through a Google login): OAuth settings,
//! auth headers, the account's Cloud Code project, the
//! `v1internal:retrieveUserQuotaSummary` response, and the translation
//! between the Gemini API that consumers speak and Cloud Code's
//! `v1internal:` methods.
//!
//! The OAuth client, project setup, request envelope, and quota shape follow
//! the official Antigravity app, as CLIProxyAPI documents them
//! (`internal/auth/antigravity`, `internal/runtime/executor`).

use std::collections::BTreeMap;
use std::time::Duration;

use chrono::{DateTime, Utc};
use http::header::{ACCEPT, CONTENT_TYPE, USER_AGENT};
use http::{HeaderMap, HeaderValue};
use mesh_core::{AntigravityCall, Provider, Window};
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::oauth::{Encoding, OAuthApp, REQUEST_TIMEOUT, read_response};
use crate::{Credentials, Endpoints, ProviderError, gemini};

/// The Antigravity app's installed-app client. Google does not treat the
/// secret of an installed app as confidential.
pub(crate) const APP: OAuthApp = OAuthApp {
    client_id: "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com",
    client_secret: Some(CLIENT_SECRET),
    scope: "https://www.googleapis.com/auth/cloud-platform \
            https://www.googleapis.com/auth/userinfo.email \
            https://www.googleapis.com/auth/userinfo.profile \
            https://www.googleapis.com/auth/aicode \
            https://www.googleapis.com/auth/cclog \
            https://www.googleapis.com/auth/experimentsandconfigs",
    refresh_scope: None,
    callback_host: "localhost",
    callback_path: "/oauth-callback",
    manual_redirect_uri: None,
    // Without `prompt=consent` Google returns a refresh token only on the
    // first login of this client.
    extra_authorize_params: &[("access_type", "offline"), ("prompt", "consent")],
    exchange_encoding: Encoding::Form,
    refresh_encoding: Encoding::Form,
    exchange_sends_state: false,
};

const CLIENT_SECRET: &str = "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";

/// The `User-Agent` of the Antigravity app, sent on every request mesh makes
/// to Cloud Code for an Antigravity account. Cloud Code withholds newer
/// models from older app versions.
pub const UPSTREAM_USER_AGENT: &str =
    "antigravity/hub/2.29.0 (aidev_client; os_type=darwin; arch=arm64; cl=1013060670)";

/// Replace the consumer's credentials with this account's, and speak as the
/// Antigravity app.
pub(crate) fn apply_auth(credentials: &Credentials, headers: &mut HeaderMap) {
    crate::auth::replace_bearer(headers, &credentials.access_token);
    headers.remove("x-goog-api-key");
    headers.insert(USER_AGENT, HeaderValue::from_static(UPSTREAM_USER_AGENT));
}

pub(crate) use gemini::identity;

/// The body of the quota request.
pub(crate) fn usage_body(credentials: &Credentials) -> Result<Value, ProviderError> {
    Ok(json!({ "project": stored_project(credentials)? }))
}

/// The Cloud Code project stored for an Antigravity account.
pub fn stored_project(credentials: &Credentials) -> Result<&str, ProviderError> {
    credentials
        .gemini_project_id
        .as_deref()
        .filter(|project| !project.is_empty())
        .ok_or_else(|| {
            ProviderError::Other(
                "no Cloud Code project is stored for this Antigravity account; log in again"
                    .to_owned(),
            )
        })
}

const FIVE_HOUR_MINUTES: u32 = 5 * 60;
const DAY_MINUTES: u32 = 24 * 60;
const WEEK_MINUTES: u32 = 7 * DAY_MINUTES;

/// The mesh window of a quota bucket's `window`, such as `"5h"` or
/// `"weekly"`: its id and length. `None` for a window mesh does not know.
fn bucket_window(window: &str) -> Option<(&'static str, u32)> {
    let name: String = window
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let name = name.strip_prefix("window").unwrap_or(&name);
    match name {
        "5h" | "5hour" | "5hours" | "fivehour" | "fivehours" => {
            Some(("five_hour", FIVE_HOUR_MINUTES))
        }
        "week" | "weekly" | "7d" | "7day" | "7days" | "1w" | "168h" | "sevenday" => {
            Some(("weekly", WEEK_MINUTES))
        }
        "day" | "daily" | "1d" | "24h" => Some(("daily", DAY_MINUTES)),
        _ => None,
    }
}

/// A number given as a JSON number or a string, as protobuf JSON may send.
fn fraction(value: &Value) -> Option<f64> {
    let number = match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }?;
    number.is_finite().then_some(number)
}

/// Read the quota body: `groups` of model families, each with `buckets`
/// `{"window": "5h"|"weekly", "remainingFraction": <0-1>, "resetTime": ...}`.
///
/// Mesh windows are account-wide, so each window tracks the bucket of that
/// window with the least quota left (most used): usage in one model family
/// (e.g. Gemini) is not masked by an untouched family (e.g. Claude/GPT).
/// Protobuf JSON leaves out a zero, so a bucket with a reset time and no
/// fraction has none left.
pub(crate) fn parse_usage(body: &Value) -> Vec<Window> {
    let mut tightest: BTreeMap<&'static str, (u32, f64, &Value)> = BTreeMap::new();
    let buckets = body
        .get("groups")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|group| group.get("buckets").and_then(Value::as_array))
        .flatten();
    for bucket in buckets {
        let Some((id, minutes)) = bucket
            .get("window")
            .and_then(Value::as_str)
            .and_then(bucket_window)
        else {
            continue;
        };
        let reset = bucket.get("resetTime").or_else(|| bucket.get("reset_time"));
        let remaining = match bucket
            .get("remainingFraction")
            .or_else(|| bucket.get("remaining_fraction"))
        {
            Some(value) => fraction(value),
            None if reset.is_some() => Some(0.0),
            None => None,
        };
        let Some(mut remaining) = remaining else {
            continue;
        };
        if remaining > 1.0 && remaining <= 100.0 {
            remaining /= 100.0;
        }
        let remaining = remaining.clamp(0.0, 1.0);
        if tightest.get(id).is_none_or(|(_, kept, _)| remaining < *kept) {
            tightest.insert(id, (minutes, remaining, bucket));
        }
    }
    tightest
        .into_iter()
        .map(|(id, (minutes, remaining, bucket))| Window {
            id: id.to_owned(),
            duration_minutes: Some(minutes),
            used: 1.0 - remaining,
            resets_at: bucket
                .get("resetTime")
                .or_else(|| bucket.get("reset_time"))
                .and_then(Value::as_str)
                .and_then(|time| DateTime::parse_from_rfc3339(time).ok())
                .map(|time| time.with_timezone(&Utc)),
            limited: remaining <= 0.0,
        })
        .collect()
}

/// Find the Cloud Code project that bills this account's requests,
/// onboarding the account first when it has none. Follows the Antigravity
/// app: `loadCodeAssist` names the project, else `onboardUser` with the
/// default tier makes one. `GOOGLE_CLOUD_PROJECT` is the last resort.
pub(crate) async fn discover_project(
    client: &reqwest::Client,
    endpoints: &Endpoints,
    credentials: &Credentials,
    setup: &gemini::Setup,
) -> Result<String, ProviderError> {
    let call = Call {
        client,
        endpoints,
        credentials,
    };
    let loaded = call
        .post(
            "loadCodeAssist",
            &json!({"metadata": {"ideType": "ANTIGRAVITY"}}),
        )
        .await?;
    if let Some(project) = project_id(&loaded) {
        return Ok(project);
    }
    let tier = loaded
        .get("allowedTiers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|tier| tier.get("isDefault").and_then(Value::as_bool) == Some(true))
        .and_then(|tier| tier.get("id")?.as_str())
        .or_else(|| loaded.get("currentTier")?.get("id")?.as_str())
        .unwrap_or("free-tier");
    let onboard = json!({
        "tier_id": tier,
        "metadata": {"ide_type": "ANTIGRAVITY", "ide_version": "2.29.0", "ide_name": "antigravity"},
    });
    for attempt in 0..setup.poll_attempts.max(1) {
        if attempt > 0 {
            tokio::time::sleep(setup.poll_interval).await;
        }
        let operation = call.post("onboardUser", &onboard).await?;
        if operation.get("done").and_then(Value::as_bool) == Some(true) {
            if let Some(project) = operation.get("response").and_then(project_id) {
                return Ok(project);
            }
            break;
        }
    }
    setup.env_project.clone().ok_or_else(|| {
        ProviderError::Other(
            "Antigravity named no Cloud Code project for this account; set \
             GOOGLE_CLOUD_PROJECT to your Google Cloud project id and log in again"
                .to_owned(),
        )
    })
}

/// The first project in `cloudaicompanionProject`, `projectId` or
/// `project`, each a string or `{"id": ...}`.
fn project_id(value: &Value) -> Option<String> {
    ["cloudaicompanionProject", "projectId", "project"]
        .into_iter()
        .filter_map(|name| value.get(name))
        .find_map(|value| {
            value
                .as_str()
                .or_else(|| value.get("id")?.as_str())
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
        })
}

/// Requests to Cloud Code setup methods with the account's token.
struct Call<'a> {
    client: &'a reqwest::Client,
    endpoints: &'a Endpoints,
    credentials: &'a Credentials,
}

impl Call<'_> {
    async fn post(&self, method: &str, body: &Value) -> Result<Value, ProviderError> {
        let url = self
            .endpoints
            .upstream_url(&format!("v1internal:{method}"))?;
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        crate::apply_auth(Provider::Antigravity, self.credentials, &mut headers);
        let response = self
            .client
            .post(url)
            .json(body)
            .headers(headers)
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        let status = response.status();
        if !status.is_success() {
            return Err(ProviderError::Status {
                status: status.as_u16(),
                body: "Antigravity setup request failed".to_owned(),
            });
        }
        let body = read_response(response).await?;
        Ok(serde_json::from_slice(&body)?)
    }
}

/// How often onboarding is retried, and how many tries it gets, as the
/// Antigravity app does.
pub(crate) const ONBOARD_POLL: (Duration, u32) = (Duration::from_secs(2), 5);

// ---- The Gemini API on top of Cloud Code ----

/// The Cloud Code path and query of `call`.
#[must_use]
pub fn upstream_path(call: AntigravityCall<'_>) -> String {
    let mut path = format!("v1internal:{}", call.upstream_method());
    if matches!(call, AntigravityCall::StreamGenerate { .. }) {
        path.push_str("?alt=sse");
    }
    path
}

/// Headers for a Cloud Code request on behalf of a consumer. Only the
/// content type is taken from the consumer; the rest is the app's.
#[must_use]
pub fn upstream_headers(credentials: &Credentials) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(ACCEPT, HeaderValue::from_static("*/*"));
    headers.insert(
        http::header::ACCEPT_ENCODING,
        HeaderValue::from_static("identity"),
    );
    apply_auth(credentials, &mut headers);
    headers
}

type Object = BTreeMap<String, Box<RawValue>>;

/// Whether `name` is a spelling of the JSON field `field`: the same letters,
/// whatever their case and wherever the underscores are.
fn same_field(name: &str, field: &str) -> bool {
    fn letters(text: &str) -> impl Iterator<Item = u8> + '_ {
        text.bytes()
            .filter(|byte| *byte != b'_')
            .map(|byte| byte.to_ascii_lowercase())
    }
    letters(name).eq(letters(field))
}

/// Fields a consumer may never send on: the model and project come from
/// the path and the account, and `enabledCreditTypes` would spend the
/// owner's Google One AI credits.
const ENVELOPE_FIELDS: [&str; 7] = [
    "model",
    "project",
    "enabledCreditTypes",
    "requestId",
    "userAgent",
    "requestType",
    "stream",
];

/// The Cloud Code body for a consumer's Gemini API `body`, billed to
/// `project`. The consumer's body becomes the inner `request`, minus the
/// envelope fields, the credit fields, and `safetySettings`, which the app
/// does not send. `countTokens` takes the request alone.
///
/// A body that is not a JSON object is an error.
pub fn upstream_body(
    call: AntigravityCall<'_>,
    body: &[u8],
    project: &str,
) -> Result<Vec<u8>, serde_json::Error> {
    let model = match call {
        AntigravityCall::ListModels => return serde_json::to_vec(&json!({ "project": project })),
        AntigravityCall::Generate { model }
        | AntigravityCall::StreamGenerate { model }
        | AntigravityCall::CountTokens { model } => model,
    };
    let mut request: Object = serde_json::from_slice(body)?;
    request.retain(|name, _| {
        !ENVELOPE_FIELDS.iter().any(|field| same_field(name, field))
            && !same_field(name, "safetySettings")
    });
    if let Some(system) = request.remove("system_instruction") {
        request
            .entry("systemInstruction".to_owned())
            .or_insert(system);
    }
    if matches!(call, AntigravityCall::CountTokens { .. }) {
        request.retain(|name, _| {
            !["toolConfig", "labels", "sessionId", "cachedContent"]
                .iter()
                .any(|field| same_field(name, field))
        });
        return serde_json::to_vec(&json!({ "request": request }));
    }
    if !request.keys().any(|name| same_field(name, "sessionId")) {
        request.insert(
            "sessionId".to_owned(),
            serde_json::value::to_raw_value(&session_id(&request))?,
        );
    }
    let image = model.to_ascii_lowercase().contains("image");
    let id = uuid_v4();
    let envelope = json!({
        "model": model,
        "project": project,
        "request": request,
        "requestId": if image {
            format!("image_gen/{}/{id}/12", Utc::now().timestamp_millis())
        } else {
            format!("agent-{id}")
        },
        "userAgent": "antigravity",
        "requestType": if image { "image_gen" } else { "agent" },
    });
    serde_json::to_vec(&envelope)
}

/// A session id that stays the same for one conversation, as the app
/// derives it: the hash of the first user turn's first text, so that the
/// upstream cache follows the conversation. Random when there is no text.
fn session_id(request: &Object) -> String {
    #[derive(Deserialize)]
    struct Content {
        role: Option<String>,
        #[serde(default)]
        parts: Vec<Part>,
    }
    #[derive(Deserialize)]
    struct Part {
        text: Option<String>,
    }

    let first_text = request
        .get("contents")
        .and_then(|contents| serde_json::from_str::<Vec<Content>>(contents.get()).ok())
        .and_then(|contents| {
            contents
                .into_iter()
                .find(|content| content.role.as_deref().is_none_or(|role| role == "user"))
        })
        .and_then(|content| content.parts.into_iter().next()?.text)
        .filter(|text| !text.is_empty());
    let number = match first_text {
        Some(text) => {
            let digest = Sha256::digest(text.as_bytes());
            let mut bytes = [0; 8];
            bytes.copy_from_slice(&digest[..8]);
            i64::from_be_bytes(bytes) & i64::MAX
        }
        None => rand::random_range(0..9_000_000_000_000_000_000),
    };
    format!("-{number}")
}

/// A random version 4 UUID.
fn uuid_v4() -> String {
    let mut bytes: [u8; 16] = rand::random();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// The Gemini API body of a Cloud Code JSON answer: its `response`. A body
/// without one, such as an error or a `countTokens` answer, is `None` and
/// passes as it is.
#[must_use]
pub fn unwrap_document(body: &[u8]) -> Option<Vec<u8>> {
    #[derive(Deserialize)]
    struct Wrapped<'a> {
        #[serde(borrow)]
        response: Option<&'a RawValue>,
    }
    let wrapped: Wrapped<'_> = serde_json::from_slice(body).ok()?;
    wrapped
        .response
        .map(|response| response.get().as_bytes().to_vec())
}

/// Unwraps a Cloud Code event stream into the Gemini API's: the data of
/// each event `{"response": X, "traceId": ...}` becomes `X`. Every other
/// line passes as it is.
#[derive(Default)]
pub struct EventUnwrapper {
    /// The start of a line that has not ended yet.
    pending: Vec<u8>,
}

/// The longest line the unwrapper holds back; a longer one passes as it is.
const MAX_LINE: usize = 32 * 1024 * 1024;

impl EventUnwrapper {
    /// Take the next chunk of the upstream stream and return the bytes to
    /// send on: every complete line, unwrapped.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(chunk.len());
        let mut rest = chunk;
        while let Some(end) = rest.iter().position(|byte| *byte == b'\n') {
            let (line, tail) = rest.split_at(end + 1);
            rest = tail;
            if self.pending.is_empty() {
                unwrap_line(line, &mut out);
            } else {
                self.pending.extend_from_slice(line);
                let line = std::mem::take(&mut self.pending);
                unwrap_line(&line, &mut out);
            }
        }
        self.pending.extend_from_slice(rest);
        if self.pending.len() > MAX_LINE {
            out.append(&mut self.pending);
        }
        out
    }

    /// The end of the stream: whatever line is left, unwrapped.
    pub fn finish(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        let line = std::mem::take(&mut self.pending);
        if !line.is_empty() {
            unwrap_line(&line, &mut out);
        }
        out
    }
}

/// Append `line` to `out`, with the data of a `data:` line unwrapped.
fn unwrap_line(line: &[u8], out: &mut Vec<u8>) {
    let Some(data) = line.strip_prefix(b"data:") else {
        out.extend_from_slice(line);
        return;
    };
    let content = data.trim_ascii();
    let ending = &data[data.trim_ascii_end().len()..];
    match unwrap_document(content) {
        Some(inner) => {
            out.extend_from_slice(b"data: ");
            out.extend_from_slice(&inner);
            out.extend_from_slice(ending);
        }
        None => out.extend_from_slice(line),
    }
}

/// Models that Cloud Code lists for the app's own use.
const INTERNAL_MODELS: [&str; 4] = [
    "chat_20706",
    "chat_23310",
    "gemini-2.5-flash-thinking",
    "gemini-2.5-pro",
];

/// The Gemini API model list for a `v1internal:fetchAvailableModels`
/// answer, whose `models` is an object keyed by model id. Ids are sorted,
/// and the app's internal models are left out. `None` when the answer has
/// no model object.
#[must_use]
pub fn model_list(body: &[u8]) -> Option<Vec<u8>> {
    let answer: Value = serde_json::from_slice(body).ok()?;
    let models = answer.get("models")?.as_object()?;
    let entries: Vec<Value> = models
        .iter()
        .filter(|(id, _)| {
            !INTERNAL_MODELS.contains(&id.as_str())
                && !id.starts_with("tab_")
                && mesh_core::AntigravityCall::from_path(&format!("v1beta/models/{id}:countTokens"))
                    .is_some()
        })
        .map(|(id, info)| model_entry(id, info))
        .collect();
    serde_json::to_vec(&json!({ "models": entries })).ok()
}

fn model_entry(id: &str, info: &Value) -> Value {
    let limit = |name: &str| info.get(name).and_then(fraction).map(|n| n as u64);
    let mut entry = Map::new();
    entry.insert("name".to_owned(), json!(format!("models/{id}")));
    entry.insert("baseModelId".to_owned(), json!(id));
    entry.insert(
        "displayName".to_owned(),
        json!(
            info.get("displayName")
                .and_then(Value::as_str)
                .unwrap_or(id)
        ),
    );
    if let Some(input) = limit("maxTokens") {
        entry.insert("inputTokenLimit".to_owned(), json!(input));
    }
    if let Some(output) = limit("maxOutputTokens") {
        entry.insert("outputTokenLimit".to_owned(), json!(output));
    }
    entry.insert(
        "supportedGenerationMethods".to_owned(),
        json!(["generateContent", "streamGenerateContent", "countTokens"]),
    );
    if id.contains("thinking") || id.starts_with("gemini-3") || id.starts_with("claude") {
        entry.insert("thinking".to_owned(), json!(true));
    }
    Value::Object(entry)
}

#[cfg(test)]
mod tests;
