//! The Gemini API calls that mesh serves for Antigravity, and what each one
//! means for the relay.
//!
//! Consumers speak the public Gemini API (the Antigravity CLI's `genai`
//! gateway protocol): `GET v1beta/models` and
//! `POST v1beta/models/{model}:{method}`. The daemon turns each call into
//! the matching Cloud Code `v1internal:` method of the account it uses, so
//! the model is named in the path, not in the body.

/// A Gemini API call that a consumer may make on the Antigravity route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AntigravityCall<'a> {
    /// `GET v1beta/models`: the models the account may use.
    ListModels,
    /// `POST v1beta/models/{model}:generateContent`.
    Generate { model: &'a str },
    /// `POST v1beta/models/{model}:streamGenerateContent`.
    StreamGenerate { model: &'a str },
    /// `POST v1beta/models/{model}:countTokens`.
    CountTokens { model: &'a str },
}

/// The prefix of every call path.
const MODELS: &str = "v1beta/models";

/// The longest model id accepted in a path.
const MAX_MODEL_LEN: usize = 128;

impl<'a> AntigravityCall<'a> {
    /// The call of a path below the Antigravity route, such as
    /// `/v1beta/models/gemini-3-flash:streamGenerateContent`, with or without
    /// its leading `/` and without a query. `None` for any other path.
    #[must_use]
    pub fn from_path(path: &'a str) -> Option<Self> {
        let rest = path
            .strip_prefix('/')
            .unwrap_or(path)
            .strip_prefix(MODELS)?;
        if rest.is_empty() {
            return Some(Self::ListModels);
        }
        let (model, method) = rest.strip_prefix('/')?.split_once(':')?;
        if !valid_model(model) {
            return None;
        }
        match method {
            "generateContent" => Some(Self::Generate { model }),
            "streamGenerateContent" => Some(Self::StreamGenerate { model }),
            "countTokens" => Some(Self::CountTokens { model }),
            _ => None,
        }
    }

    /// Whether the call is a `GET`. Every other call is a `POST`.
    #[must_use]
    pub const fn is_get(self) -> bool {
        matches!(self, Self::ListModels)
    }

    /// The model named in the path, when the call names one.
    #[must_use]
    pub const fn model(self) -> Option<&'a str> {
        match self {
            Self::ListModels => None,
            Self::Generate { model }
            | Self::StreamGenerate { model }
            | Self::CountTokens { model } => Some(model),
        }
    }

    /// Whether the call generates content, so spends quota and reports
    /// usage.
    #[must_use]
    pub const fn generates(self) -> bool {
        matches!(self, Self::Generate { .. } | Self::StreamGenerate { .. })
    }

    /// The Cloud Code method that serves the call.
    #[must_use]
    pub const fn upstream_method(self) -> &'static str {
        match self {
            Self::ListModels => "fetchAvailableModels",
            Self::Generate { .. } => "generateContent",
            Self::StreamGenerate { .. } => "streamGenerateContent",
            Self::CountTokens { .. } => "countTokens",
        }
    }
}

/// Whether `model` is a model id: ASCII letters, digits, `-`, `.`, `_` and
/// `@`, as in `gemini-3-flash` or `claude-sonnet-4-5@default`.
fn valid_model(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= MAX_MODEL_LEN
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'@'))
        && !matches!(model, "." | "..")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_gemini_api_calls() {
        assert_eq!(
            AntigravityCall::from_path("/v1beta/models"),
            Some(AntigravityCall::ListModels)
        );
        assert_eq!(
            AntigravityCall::from_path("v1beta/models/gemini-3-flash:streamGenerateContent"),
            Some(AntigravityCall::StreamGenerate {
                model: "gemini-3-flash"
            })
        );
        assert_eq!(
            AntigravityCall::from_path("/v1beta/models/claude-sonnet-4-5@default:generateContent"),
            Some(AntigravityCall::Generate {
                model: "claude-sonnet-4-5@default"
            })
        );
        assert_eq!(
            AntigravityCall::from_path("/v1beta/models/m:countTokens"),
            Some(AntigravityCall::CountTokens { model: "m" })
        );
    }

    #[test]
    fn refuses_every_other_path() {
        let long = format!("/v1beta/models/{}:generateContent", "m".repeat(129));
        for path in [
            "",
            "/",
            "/v1beta/models/",
            "/v1beta/models/m",
            "/v1beta/models/m:embedContent",
            "/v1beta/models/m:generateContent/x",
            "/v1beta/models/:generateContent",
            "/v1beta/models/..:generateContent",
            "/v1beta/models/a/b:generateContent",
            "/v1beta/models/a%2Fb:generateContent",
            "/v1beta/models/m:generatecontent",
            "/v1beta/modelsx",
            "/v1/models",
            "/v1internal:generateContent",
            "//v1beta/models",
            long.as_str(),
        ] {
            assert_eq!(AntigravityCall::from_path(path), None, "{path}");
        }
    }

    #[test]
    fn only_generate_calls_spend_and_only_the_list_is_a_get() {
        let list = AntigravityCall::ListModels;
        let generate = AntigravityCall::Generate { model: "m" };
        let stream = AntigravityCall::StreamGenerate { model: "m" };
        let count = AntigravityCall::CountTokens { model: "m" };
        assert!(list.is_get() && !list.generates() && list.model().is_none());
        assert!(generate.generates() && stream.generates() && !count.generates());
        assert!(!generate.is_get() && !count.is_get());
        assert_eq!(count.model(), Some("m"));
        assert_eq!(stream.upstream_method(), "streamGenerateContent");
        assert_eq!(list.upstream_method(), "fetchAvailableModels");
    }
}
