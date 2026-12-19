//! Gemini (Gemini Code Assist through a Google login): OAuth settings, auth
//! headers, the account's Google Cloud project, and the
//! `v1internal:retrieveUserQuota` response.
//!
//! The OAuth client, the project setup, and the quota shape follow
//! google-gemini/gemini-cli (`packages/core/src/code_assist`).

use std::time::Duration;

use chrono::{DateTime, Utc};
use http::HeaderMap;
use http::header::{ACCEPT, USER_AGENT};
use mesh_core::{Provider, Window};
use serde_json::{Value, json};

use crate::oauth::{
    Encoding, Identity, OAuthApp, REQUEST_TIMEOUT, TokenResponse, USER_AGENT as MESH_USER_AGENT,
    read_response,
};
use crate::{Credentials, Endpoints, ProviderError, jwt};

/// gemini-cli's installed-app client. Google does not treat the secret of
/// an installed app as confidential; gemini-cli publishes it in its source.
pub(crate) const APP: OAuthApp = OAuthApp {
    client_id: "681255809395-oo8ft2oprdrnp9e3aqf6av3hmdib135j.apps.googleusercontent.com",
    client_secret: Some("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"),
    scope: "https://www.googleapis.com/auth/cloud-platform \
            https://www.googleapis.com/auth/userinfo.email \
            https://www.googleapis.com/auth/userinfo.profile",
    refresh_scope: None,
    callback_host: "127.0.0.1",
    callback_path: "/oauth2callback",
    manual_redirect_uri: Some("https://codeassist.google.com/authcode"),
    // Without `prompt=consent` Google returns a refresh token only on the
    // first login of this client.
    extra_authorize_params: &[("access_type", "offline"), ("prompt", "consent")],
    exchange_encoding: Encoding::Form,
    refresh_encoding: Encoding::Form,
    exchange_sends_state: false,
};

/// Replace the consumer's credentials with this account's.
pub(crate) fn apply_auth(credentials: &Credentials, headers: &mut HeaderMap) {
    crate::auth::replace_bearer(headers, &credentials.access_token);
}

/// The email from the `id_token`, when the token response has one.
pub(crate) fn identity(tokens: &TokenResponse) -> Identity {
    let email = tokens
        .id_token
        .as_deref()
        .and_then(jwt::payload)
        .and_then(|claims| claims.get("email")?.as_str().map(str::to_owned))
        .filter(|email| !email.is_empty());
    Identity {
        chatgpt_account_id: None,
        email,
    }
}

/// How long one daily quota lasts.
const DAY_MINUTES: u32 = 24 * 60;

/// Read the quota body: `buckets` is a list of per-model daily quotas, each
/// `{"remainingFraction": <0-1>, "resetTime": <RFC 3339>, "modelId": ...}`.
///
/// Mesh windows are account-wide, so this is one `daily` window from the
/// bucket with the most quota left: the account stays usable while any
/// model has quota.
pub(crate) fn parse_usage(body: &Value) -> Vec<Window> {
    let fullest = body
        .get("buckets")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|bucket| {
            let remaining = bucket
                .get("remainingFraction")?
                .as_f64()
                .filter(|value| value.is_finite())?;
            Some((remaining.clamp(0.0, 1.0), bucket))
        })
        .max_by(|(a, _), (b, _)| a.total_cmp(b));
    let Some((remaining, bucket)) = fullest else {
        return Vec::new();
    };
    let resets_at = bucket
        .get("resetTime")
        .and_then(Value::as_str)
        .and_then(|time| DateTime::parse_from_rfc3339(time).ok())
        .map(|time| time.with_timezone(&Utc));
    vec![Window {
        id: "daily".to_owned(),
        duration_minutes: Some(DAY_MINUTES),
        used: 1.0 - remaining,
        resets_at,
        limited: remaining <= 0.0,
    }]
}

/// The body of the quota request.
pub(crate) fn usage_body(credentials: &Credentials) -> Result<Value, ProviderError> {
    let project = credentials
        .gemini_project_id
        .as_deref()
        .filter(|project| !project.is_empty())
        .ok_or_else(no_stored_project)?;
    Ok(json!({ "project": project }))
}

fn no_stored_project() -> ProviderError {
    ProviderError::Other(
        "no Google Cloud project is stored for this Gemini account; log in again".to_owned(),
    )
}

/// What the project lookup of a login takes from outside the account.
pub(crate) struct Setup {
    /// The project the user named, used when Google names none.
    pub(crate) env_project: Option<String>,
    /// How often onboarding is polled, and how many polls it gets.
    pub(crate) poll_interval: Duration,
    pub(crate) poll_attempts: u32,
}

impl Setup {
    /// `GOOGLE_CLOUD_PROJECT` (or `GOOGLE_CLOUD_PROJECT_ID`), and polls as
    /// gemini-cli's: every 5 seconds, here bounded to two minutes.
    pub(crate) fn from_env() -> Self {
        Setup {
            env_project: ["GOOGLE_CLOUD_PROJECT", "GOOGLE_CLOUD_PROJECT_ID"]
                .into_iter()
                .filter_map(|name| std::env::var(name).ok())
                .find(|project| !project.is_empty()),
            poll_interval: Duration::from_secs(5),
            poll_attempts: 24,
        }
    }
}

const PROJECT_HINT: &str = "set GOOGLE_CLOUD_PROJECT to your Google Cloud project id \
     (needed for Workspace and Standard tier accounts) and log in again";

/// Find the Google Cloud project that Code Assist bills this account's
/// requests to, onboarding the account first when it never used Code
/// Assist. Follows gemini-cli's `setupUser`: the user's project is sent
/// along, and the project Google answers with wins over it.
pub(crate) async fn discover_project(
    client: &reqwest::Client,
    endpoints: &Endpoints,
    credentials: &Credentials,
    setup: &Setup,
) -> Result<String, ProviderError> {
    let env_project = setup.env_project.as_deref();
    if let Some(project) = env_project
        && project.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(ProviderError::Other(format!(
            "GOOGLE_CLOUD_PROJECT must be a project id such as \"my-project-123\", \
             not the project number {project:?}"
        )));
    }
    let call = Call {
        client,
        endpoints,
        credentials,
    };
    let mut metadata = json!({
        "ideType": "IDE_UNSPECIFIED",
        "platform": "PLATFORM_UNSPECIFIED",
        "pluginType": "GEMINI",
    });
    let mut load = json!({ "metadata": metadata });
    if let Some(project) = env_project {
        load["cloudaicompanionProject"] = json!(project);
        load["metadata"]["duetProject"] = json!(project);
    }
    let loaded = call.post("loadCodeAssist", &load).await?;
    let no_project = || missing_project(&loaded);

    if loaded
        .get("currentTier")
        .is_some_and(|tier| !tier.is_null())
    {
        return project_id(loaded.get("cloudaicompanionProject"))
            .or_else(|| env_project.map(str::to_owned))
            .ok_or_else(no_project);
    }

    let tier = loaded
        .get("allowedTiers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|tier| tier.get("isDefault").and_then(Value::as_bool) == Some(true))
        .and_then(|tier| tier.get("id")?.as_str())
        .unwrap_or("legacy-tier");
    let mut onboard = json!({ "tierId": tier });
    // The free tier has its own managed project.
    if let Some(project) = env_project.filter(|_| tier != "free-tier") {
        onboard["cloudaicompanionProject"] = json!(project);
        metadata["duetProject"] = json!(project);
    }
    onboard["metadata"] = metadata;

    let mut operation = call.post("onboardUser", &onboard).await?;
    let mut polls = 0;
    let malformed_operation =
        || ProviderError::Other("malformed Gemini Code Assist onboarding operation".to_owned());
    loop {
        if operation.get("error").is_some() {
            return Err(ProviderError::Other(
                "Gemini Code Assist onboarding failed".to_owned(),
            ));
        }
        match operation.get("done") {
            Some(Value::Bool(true)) => {
                let response = operation
                    .get("response")
                    .and_then(Value::as_object)
                    .ok_or_else(malformed_operation)?;
                return project_id(response.get("cloudaicompanionProject"))
                    .or_else(|| env_project.map(str::to_owned))
                    .ok_or_else(no_project);
            }
            None | Some(Value::Bool(false)) if operation.get("response").is_none() => {}
            _ => return Err(malformed_operation()),
        }
        let name = operation
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.trim().is_empty())
            .ok_or_else(malformed_operation)?;
        if polls == setup.poll_attempts {
            return Err(ProviderError::Other(
                "timed out waiting for Gemini Code Assist onboarding to finish".to_owned(),
            ));
        }
        polls += 1;
        tokio::time::sleep(setup.poll_interval).await;
        operation = call.get(&format!("v1internal/{name}")).await?;
    }
}

/// A project given as a string or as `{"id": ...}`.
fn project_id(value: Option<&Value>) -> Option<String> {
    let value = value?;
    value
        .as_str()
        .or_else(|| value.get("id")?.as_str())
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

/// The error for an account whose project cannot be found, with Google's
/// reasons when it named ineligible tiers.
fn missing_project(loaded: &Value) -> ProviderError {
    let reasons: Vec<&str> = loaded
        .get("ineligibleTiers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|tier| tier.get("reasonMessage")?.as_str())
        .collect();
    let reasons = if reasons.is_empty() {
        String::new()
    } else {
        format!(" ({})", reasons.join(", "))
    };
    ProviderError::Other(format!(
        "Gemini Code Assist named no Google Cloud project for this account{reasons}; \
         {PROJECT_HINT}"
    ))
}

/// Requests to Code Assist methods with the account's token.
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
        self.send(self.client.post(url).json(body)).await
    }

    async fn get(&self, path: &str) -> Result<Value, ProviderError> {
        let url = self.endpoints.upstream_url(path)?;
        self.send(self.client.get(url)).await
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> Result<Value, ProviderError> {
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, http::HeaderValue::from_static("application/json"));
        headers.insert(USER_AGENT, http::HeaderValue::from_static(MESH_USER_AGENT));
        crate::apply_auth(Provider::Gemini, self.credentials, &mut headers);
        let response = request
            .headers(headers)
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        let status = response.status();
        if !status.is_success() {
            return Err(ProviderError::Status {
                status: status.as_u16(),
                body: "Gemini Code Assist setup request failed".to_owned(),
            });
        }
        let body = read_response(response).await?;
        Ok(serde_json::from_slice(&body)?)
    }
}

#[cfg(test)]
mod tests;
