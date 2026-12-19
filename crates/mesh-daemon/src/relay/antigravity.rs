//! The Antigravity side of the relay: a consumer's Gemini API call becomes
//! a Cloud Code request billed to the account's project, and Cloud Code's
//! answer becomes the Gemini API's.

use axum::body::Body;
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures_util::StreamExt;
use http::StatusCode;
use http::header::{CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, HeaderValue};
use mesh_core::AntigravityCall;
use mesh_providers::Credentials;
use mesh_providers::antigravity::{self, EventUnwrapper};

use super::identity_encoded;

/// Largest non-streamed answer the daemon rewrites.
const ANSWER_LIMIT: usize = 64 * 1024 * 1024;

/// The Cloud Code body for `call`, billed to the account's project. The
/// error is the refusal of a body that cannot be rewritten, or of an
/// account without a stored project.
pub(super) fn upstream_body(
    call: AntigravityCall<'_>,
    headers: &HeaderMap,
    body: &Bytes,
    credentials: &Credentials,
) -> Result<Bytes, (StatusCode, &'static str)> {
    let Ok(project) = antigravity::stored_project(credentials) else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "no Cloud Code project is stored for this Antigravity account; log in again\n",
        ));
    };
    if !call.is_get() && !identity_encoded(headers) {
        return Err((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "an Antigravity request body must not be compressed\n",
        ));
    }
    antigravity::upstream_body(call, body, project)
        .map(Bytes::from)
        .map_err(|_| {
            (
                StatusCode::BAD_REQUEST,
                "the Gemini API request body is not a JSON object\n",
            )
        })
}

/// The Gemini API answer to `call` for Cloud Code's `response`. A stream is
/// unwrapped event by event, a JSON answer as a whole, and the model list
/// is rebuilt. Failures and `countTokens` answers pass as they are.
pub(super) async fn answer(call: AntigravityCall<'_>, response: Response) -> Response {
    if !response.status().is_success() || matches!(call, AntigravityCall::CountTokens { .. }) {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    if let AntigravityCall::StreamGenerate { .. } = call {
        let state = (body.into_data_stream(), EventUnwrapper::default(), false);
        let stream =
            futures_util::stream::unfold(state, |(mut upstream, mut unwrapper, done)| async move {
                if done {
                    return None;
                }
                loop {
                    match upstream.next().await {
                        Some(Ok(chunk)) => {
                            let out = unwrapper.push(&chunk);
                            if !out.is_empty() {
                                return Some((Ok(Bytes::from(out)), (upstream, unwrapper, false)));
                            }
                        }
                        Some(Err(error)) => return Some((Err(error), (upstream, unwrapper, true))),
                        None => {
                            let out = unwrapper.finish();
                            return (!out.is_empty())
                                .then(|| (Ok(Bytes::from(out)), (upstream, unwrapper, true)));
                        }
                    }
                }
            });
        return Response::from_parts(parts, Body::from_stream(stream));
    }
    let Ok(bytes) = axum::body::to_bytes(body, ANSWER_LIMIT).await else {
        tracing::warn!("Antigravity answer too large or cut off");
        return (StatusCode::BAD_GATEWAY, "upstream answer unreadable\n").into_response();
    };
    let rewritten = match call {
        AntigravityCall::ListModels => antigravity::model_list(&bytes),
        _ => antigravity::unwrap_document(&bytes),
    };
    let Some(body) = rewritten else {
        if matches!(call, AntigravityCall::ListModels) {
            tracing::warn!("Antigravity sent an unreadable model list");
            return (StatusCode::BAD_GATEWAY, "upstream model list unreadable\n").into_response();
        }
        return Response::from_parts(parts, Body::from(bytes));
    };
    parts.headers.remove(CONTENT_LENGTH);
    parts
        .headers
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    Response::from_parts(parts, Body::from(body))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn text(response: Response) -> String {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    fn upstream(status: StatusCode, body: &'static str) -> Response {
        let mut response = Response::new(Body::from(body));
        *response.status_mut() = status;
        response
    }

    #[tokio::test]
    async fn answers_are_unwrapped_by_call() {
        let wrapped = r#"{"response":{"candidates":[]},"traceId":"t"}"#;
        let generate = AntigravityCall::Generate { model: "m" };
        assert_eq!(
            text(answer(generate, upstream(StatusCode::OK, wrapped)).await).await,
            r#"{"candidates":[]}"#
        );
        let stream = AntigravityCall::StreamGenerate { model: "m" };
        let events = "data: {\"response\":{\"a\":1}}\r\n\r\ndata: {\"response\":{\"b\":2}}\r\n\r\n";
        assert_eq!(
            text(answer(stream, upstream(StatusCode::OK, events)).await).await,
            "data: {\"a\":1}\r\n\r\ndata: {\"b\":2}\r\n\r\n"
        );
        let failure = r#"{"error":{"code":429}}"#;
        let refused = answer(generate, upstream(StatusCode::TOO_MANY_REQUESTS, failure)).await;
        assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(text(refused).await, failure);
        let count = AntigravityCall::CountTokens { model: "m" };
        assert_eq!(
            text(answer(count, upstream(StatusCode::OK, r#"{"totalTokens":4}"#)).await).await,
            r#"{"totalTokens":4}"#
        );
    }

    #[tokio::test]
    async fn the_model_list_is_rebuilt_or_refused() {
        let list = answer(
            AntigravityCall::ListModels,
            upstream(StatusCode::OK, r#"{"models":{"gemini-3-flash":{}}}"#),
        )
        .await;
        assert_eq!(list.headers()[CONTENT_TYPE], "application/json");
        assert!(
            text(list)
                .await
                .contains(r#""name":"models/gemini-3-flash""#)
        );
        let unreadable = answer(AntigravityCall::ListModels, upstream(StatusCode::OK, "{}")).await;
        assert_eq!(unreadable.status(), StatusCode::BAD_GATEWAY);
    }
}
