use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// Upstream wire formats KalGateway can speak.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Provider {
    #[serde(rename = "openai")]
    OpenAi,
    #[serde(rename = "anthropic")]
    Anthropic,
    #[serde(rename = "openai_compatible")]
    OpenAiCompatible,
    #[serde(rename = "gemini")]
    Gemini,
    #[serde(rename = "vertex_ai")]
    VertexAi,
    #[serde(rename = "bedrock")]
    Bedrock,
    #[serde(rename = "azure_openai")]
    AzureOpenAi,
    #[serde(rename = "ollama")]
    Ollama,
}

impl Provider {
    pub const ALL: [Provider; 8] = [
        Provider::OpenAi,
        Provider::Anthropic,
        Provider::OpenAiCompatible,
        Provider::Gemini,
        Provider::VertexAi,
        Provider::Bedrock,
        Provider::AzureOpenAi,
        Provider::Ollama,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Provider::OpenAi => "openai",
            Provider::Anthropic => "anthropic",
            Provider::OpenAiCompatible => "openai_compatible",
            Provider::Gemini => "gemini",
            Provider::VertexAi => "vertex_ai",
            Provider::Bedrock => "bedrock",
            Provider::AzureOpenAi => "azure_openai",
            Provider::Ollama => "ollama",
        }
    }

    /// Base URL used when a provider key does not set one. Empty means the
    /// provider key must set it.
    pub const fn default_base_url(self) -> &'static str {
        match self {
            Provider::OpenAi => "https://api.openai.com/v1",
            Provider::Anthropic => "https://api.anthropic.com/v1",
            Provider::OpenAiCompatible => "",
            Provider::Gemini => "https://generativelanguage.googleapis.com/v1beta",
            Provider::VertexAi => "",
            Provider::Bedrock => "",
            Provider::AzureOpenAi => "",
            Provider::Ollama => "http://127.0.0.1:11434",
        }
    }
}

impl fmt::Display for Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Provider {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|provider| provider.as_str() == value)
            .ok_or_else(|| Error::Invalid(format!("unknown provider: {value}")))
    }
}

#[cfg(test)]
mod tests {
    use super::Provider;

    #[test]
    fn providers_round_trip() {
        for provider in Provider::ALL {
            assert_eq!(
                provider.as_str().parse::<Provider>().expect("known"),
                provider
            );
        }
        assert!("nope".parse::<Provider>().is_err());
    }

    #[test]
    fn serde_names_match_the_wire_names() {
        for provider in Provider::ALL {
            let json = serde_json::to_value(provider).expect("serialize");
            assert_eq!(json.as_str(), Some(provider.as_str()), "{provider:?}");
            let parsed: Provider = serde_json::from_value(json).expect("deserialize");
            assert_eq!(parsed, provider);
        }
    }

    #[test]
    fn provider_base_url_defaults() {
        assert!(!Provider::OpenAi.default_base_url().is_empty());
        assert!(!Provider::Anthropic.default_base_url().is_empty());
        assert!(Provider::OpenAiCompatible.default_base_url().is_empty());
    }
}
