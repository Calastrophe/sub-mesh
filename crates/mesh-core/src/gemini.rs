//! The Gemini Code Assist methods that mesh relays, and what each one
//! means for the relay: its HTTP verb, whether it generates (so names a
//! model and spends quota), and where its body names the Google Cloud
//! project it bills. The method list follows gemini-cli's
//! `CodeAssistServer`.

/// A Code Assist method that a consumer may call. Methods that change the
/// account, such as `onboardUser` or `setCodeAssistGlobalUserSetting`, are
/// left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GeminiMethod {
    GenerateContent,
    StreamGenerateContent,
    CountTokens,
    LoadCodeAssist,
    ListExperiments,
    RetrieveUserQuota,
    FetchAdminControls,
    RecordCodeAssistMetrics,
    GetCodeAssistGlobalUserSetting,
}

/// The prefix of every Code Assist method path.
const PREFIX: &str = "v1internal:";

/// Where a method's body names the project it bills.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProjectFields {
    /// The top-level member that holds the project id.
    pub top_level: &'static str,
    /// Whether `metadata.duetProject` holds it too.
    pub duet_project: bool,
}

impl GeminiMethod {
    /// Every method, in the order of the enum.
    pub const ALL: [Self; 9] = [
        Self::GenerateContent,
        Self::StreamGenerateContent,
        Self::CountTokens,
        Self::LoadCodeAssist,
        Self::ListExperiments,
        Self::RetrieveUserQuota,
        Self::FetchAdminControls,
        Self::RecordCodeAssistMetrics,
        Self::GetCodeAssistGlobalUserSetting,
    ];

    /// The method of a path below the Gemini route, such as
    /// `/v1internal:generateContent`, with or without its leading `/` and
    /// without a query. `None` for any other path.
    #[must_use]
    pub fn from_path(path: &str) -> Option<Self> {
        let name = path
            .strip_prefix('/')
            .unwrap_or(path)
            .strip_prefix(PREFIX)?;
        Self::ALL.into_iter().find(|method| method.name() == name)
    }

    /// The method name, as in the path after `v1internal:`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::GenerateContent => "generateContent",
            Self::StreamGenerateContent => "streamGenerateContent",
            Self::CountTokens => "countTokens",
            Self::LoadCodeAssist => "loadCodeAssist",
            Self::ListExperiments => "listExperiments",
            Self::RetrieveUserQuota => "retrieveUserQuota",
            Self::FetchAdminControls => "fetchAdminControls",
            Self::RecordCodeAssistMetrics => "recordCodeAssistMetrics",
            Self::GetCodeAssistGlobalUserSetting => "getCodeAssistGlobalUserSetting",
        }
    }

    /// Whether the method is a `GET`. Every other method is a `POST`.
    #[must_use]
    pub const fn is_get(self) -> bool {
        matches!(self, Self::GetCodeAssistGlobalUserSetting)
    }

    /// Whether the method generates content. Only these name a model at the
    /// top level of their body, spend quota, and report usage.
    #[must_use]
    pub const fn generates(self) -> bool {
        matches!(self, Self::GenerateContent | Self::StreamGenerateContent)
    }

    /// Where the method's body names the project, or `None` when it takes
    /// none: `countTokens` names only a model, and the user setting is a
    /// `GET` without a body.
    #[must_use]
    pub const fn project_fields(self) -> Option<ProjectFields> {
        let (top_level, duet_project) = match self {
            Self::GenerateContent
            | Self::StreamGenerateContent
            | Self::RetrieveUserQuota
            | Self::FetchAdminControls
            | Self::RecordCodeAssistMetrics => ("project", false),
            Self::ListExperiments => ("project", true),
            Self::LoadCodeAssist => ("cloudaicompanionProject", true),
            Self::CountTokens | Self::GetCodeAssistGlobalUserSetting => return None,
        };
        Some(ProjectFields {
            top_level,
            duet_project,
        })
    }
}

/// Whether `segment` is a Code Assist method segment, `v1internal:` and a
/// name of ASCII letters, whether or not mesh relays that method.
pub(crate) fn is_method_segment(segment: &str) -> bool {
    segment
        .strip_prefix(PREFIX)
        .is_some_and(|name| !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphabetic()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_only_the_exact_method_paths() {
        for method in GeminiMethod::ALL {
            let path = format!("v1internal:{}", method.name());
            assert_eq!(GeminiMethod::from_path(&path), Some(method));
            assert_eq!(GeminiMethod::from_path(&format!("/{path}")), Some(method));
        }
        for path in [
            "",
            "/v1internal:onboardUser",
            "/v1internal:setCodeAssistGlobalUserSetting",
            "/v1internal:generateContent/x",
            "/v1internal:generatecontent",
            "/v1:generateContent",
            "/x/v1internal:generateContent",
            "//v1internal:generateContent",
        ] {
            assert_eq!(GeminiMethod::from_path(path), None, "{path}");
        }
    }

    #[test]
    fn method_segments_are_v1internal_and_a_word() {
        assert!(is_method_segment("v1internal:onboardUser"));
        for segment in [
            "v1internal:",
            "v1internal:a:b",
            "v1internal:a.b",
            "v1internal:x1",
            "v1:generateContent",
            "https:",
            "evil.example:443",
        ] {
            assert!(!is_method_segment(segment), "{segment}");
        }
    }
}
