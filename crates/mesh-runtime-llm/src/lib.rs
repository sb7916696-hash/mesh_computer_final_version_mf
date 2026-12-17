//! LLM service discovery adapter.
//!
//! Probes well-known local LLM serving endpoints (Ollama, llama.cpp) and
//! returns structured information about the running service and its models.

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::{debug, info, warn};

/// Information about a single model exposed by an LLM service.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LlmModelInfo {
    pub model_id: String,
    pub quantization: Option<String>,
    pub context_limit: Option<u64>,
    pub size_bytes: Option<u64>,
}

/// Information about a discovered LLM service.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LlmServiceInfo {
    pub service_name: String,
    pub endpoint: String,
    pub models: Vec<LlmModelInfo>,
    pub version: Option<String>,
}

/// Errors that can occur while probing an LLM service.
#[derive(Debug, Error)]
pub enum LlmProbeError {
    #[error("http request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("invalid response: {0}")]
    Parse(String),
    #[error("service unavailable: {0}")]
    Unavailable(String),
}

/// Probes known LLM service endpoints.
#[derive(Debug, Clone, Default)]
pub struct LlmServiceDetector {
    client: Option<reqwest::Client>,
}

impl LlmServiceDetector {
    pub fn new() -> Self {
        Self {
            client: Some(reqwest::Client::new()),
        }
    }

    fn client(&self) -> reqwest::Client {
        self.client.clone().unwrap_or_else(reqwest::Client::new)
    }

    pub async fn probe_ollama(&self, base_url: &str) -> Result<LlmServiceInfo, LlmProbeError> {
        probe_ollama_with(&self.client(), base_url).await
    }

    pub async fn probe_llama_cpp(&self, base_url: &str) -> Result<LlmServiceInfo, LlmProbeError> {
        probe_llama_cpp_with(&self.client(), base_url).await
    }

    /// Probe both well-known default endpoints, collecting successes.
    pub async fn detect_all(&self) -> Vec<LlmServiceInfo> {
        let mut found = Vec::new();
        for (name, url) in [("ollama", "http://localhost:11434"), ("llama.cpp", "http://localhost:8080")] {
            let res = match name {
                "ollama" => self.probe_ollama(url).await,
                _ => self.probe_llama_cpp(url).await,
            };
            match res {
                Ok(info) => found.push(info),
                Err(e) => debug!("probe {} failed: {}", name, e),
            }
        }
        found
    }
}

fn normalize_base(base_url: &str) -> String {
    base_url.trim_end_matches('/').to_string()
}

/// Free function probe for Ollama.
pub async fn probe_ollama(base_url: &str) -> Result<LlmServiceInfo, LlmProbeError> {
    probe_ollama_with(&reqwest::Client::new(), base_url).await
}

/// Free function probe for llama.cpp.
pub async fn probe_llama_cpp(base_url: &str) -> Result<LlmServiceInfo, LlmProbeError> {
    probe_llama_cpp_with(&reqwest::Client::new(), base_url).await
}

async fn probe_ollama_with(
    client: &reqwest::Client,
    base_url: &str,
) -> Result<LlmServiceInfo, LlmProbeError> {
    let base = normalize_base(base_url);
    info!("probing ollama at {}", base);

    // Health/models endpoint doubles as health check.
    let tags_url = format!("{}/api/tags", base);
    let resp = client.get(&tags_url).send().await?;
    if !resp.status().is_success() {
        return Err(LlmProbeError::Unavailable(format!(
            "ollama returned {}",
            resp.status()
        )));
    }
    let body = resp.text().await?;
    let models = parse_ollama_tags(&body)?;

    // Optional version endpoint.
    let version = match client.get(format!("{}/api/version", base)).send().await {
        Ok(r) if r.status().is_success() => r.text().await.ok().and_then(|t| parse_ollama_version(&t)),
        _ => None,
    };

    Ok(LlmServiceInfo {
        service_name: "ollama".to_string(),
        endpoint: base,
        models,
        version,
    })
}

async fn probe_llama_cpp_with(
    client: &reqwest::Client,
    base_url: &str,
) -> Result<LlmServiceInfo, LlmProbeError> {
    let base = normalize_base(base_url);
    info!("probing llama.cpp at {}", base);

    // Health check.
    let health_url = format!("{}/health", base);
    match client.get(&health_url).send().await {
        Ok(r) if r.status().is_success() => {}
        Ok(r) => warn!("llama.cpp health returned {}", r.status()),
        Err(e) => debug!("llama.cpp health check failed: {}", e),
    }

    let models_url = format!("{}/v1/models", base);
    let resp = client.get(&models_url).send().await?;
    if !resp.status().is_success() {
        return Err(LlmProbeError::Unavailable(format!(
            "llama.cpp returned {}",
            resp.status()
        )));
    }
    let body = resp.text().await?;
    let models = parse_llama_cpp_models(&body)?;

    Ok(LlmServiceInfo {
        service_name: "llama.cpp".to_string(),
        endpoint: base,
        models,
        version: None,
    })
}

// ---- Parsing helpers (pure, unit-testable) ----

#[derive(Deserialize)]
struct OllamaTagsResponse {
    #[serde(default)]
    models: Vec<OllamaTagModel>,
}

#[derive(Deserialize)]
struct OllamaTagModel {
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    details: Option<OllamaModelDetails>,
}

#[derive(Deserialize)]
struct OllamaModelDetails {
    #[serde(default)]
    quantization_level: Option<String>,
    #[serde(default)]
    context_length: Option<u64>,
}

pub fn parse_ollama_tags(json: &str) -> Result<Vec<LlmModelInfo>, LlmProbeError> {
    let parsed: OllamaTagsResponse = serde_json::from_str(json)
        .map_err(|e| LlmProbeError::Parse(format!("ollama tags: {}", e)))?;
    let mut out = Vec::new();
    for m in parsed.models {
        let id = m
            .model
            .or(m.name)
            .unwrap_or_else(|| "unknown".to_string());
        let details = m.details.unwrap_or(OllamaModelDetails {
            quantization_level: None,
            context_length: None,
        });
        out.push(LlmModelInfo {
            model_id: id,
            quantization: details.quantization_level,
            context_limit: details.context_length,
            size_bytes: m.size,
        });
    }
    Ok(out)
}

pub fn parse_ollama_version(json: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct V {
        version: Option<String>,
    }
    serde_json::from_str::<V>(json).ok().and_then(|v| v.version)
}

#[derive(Deserialize)]
struct OpenAiModelsResponse {
    #[serde(default)]
    data: Vec<OpenAiModel>,
}

#[derive(Deserialize)]
struct OpenAiModel {
    id: String,
    #[serde(default)]
    // llama.cpp sometimes includes these extra fields
    meta: Option<serde_json::Value>,
}

pub fn parse_llama_cpp_models(json: &str) -> Result<Vec<LlmModelInfo>, LlmProbeError> {
    let parsed: OpenAiModelsResponse = serde_json::from_str(json)
        .map_err(|e| LlmProbeError::Parse(format!("llama.cpp models: {}", e)))?;
    let mut out = Vec::new();
    for m in parsed.data {
        // Best-effort extraction of optional fields from meta if present.
        let (quantization, context_limit, size_bytes) = if let Some(meta) = &m.meta {
            (
                meta.get("quantization").and_then(|v| v.as_str()).map(|s| s.to_string()),
                meta.get("context_limit").and_then(|v| v.as_u64()),
                meta.get("size_bytes").and_then(|v| v.as_u64()),
            )
        } else {
            (None, None, None)
        };
        out.push(LlmModelInfo {
            model_id: m.id,
            quantization,
            context_limit,
            size_bytes,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ollama_tags_basic() {
        let json = r#"{
            "models": [
                {
                    "name": "llama3:latest",
                    "model": "llama3:latest",
                    "size": 4661224676,
                    "details": {
                        "quantization_level": "Q4_0",
                        "context_length": 8192
                    }
                },
                {
                    "name": "mistral:7b",
                    "size": 4109865159
                }
            ]
        }"#;
        let models = parse_ollama_tags(json).unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].model_id, "llama3:latest");
        assert_eq!(models[0].quantization.as_deref(), Some("Q4_0"));
        assert_eq!(models[0].context_limit, Some(8192));
        assert_eq!(models[0].size_bytes, Some(4661224676));
        assert_eq!(models[1].model_id, "mistral:7b");
        assert!(models[1].quantization.is_none());
    }

    #[test]
    fn parse_ollama_tags_invalid() {
        assert!(parse_ollama_tags("not json").is_err());
    }

    #[test]
    fn parse_ollama_version_basic() {
        assert_eq!(
            parse_ollama_version(r#"{"version":"0.3.10"}"#),
            Some("0.3.10".to_string())
        );
        assert!(parse_ollama_version("{}").is_none());
        assert!(parse_ollama_version("garbage").is_none());
    }

    #[test]
    fn parse_llama_cpp_models_basic() {
        let json = r#"{
            "object": "list",
            "data": [
                {"id": "gpt-3.5-turbo", "object": "model"},
                {"id": "local-model", "object": "model", "meta": {"quantization": "Q4_K_M", "context_limit": 4096, "size_bytes": 1234}}
            ]
        }"#;
        let models = parse_llama_cpp_models(json).unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].model_id, "gpt-3.5-turbo");
        assert!(models[0].quantization.is_none());
        assert_eq!(models[1].quantization.as_deref(), Some("Q4_K_M"));
        assert_eq!(models[1].context_limit, Some(4096));
        assert_eq!(models[1].size_bytes, Some(1234));
    }

    #[test]
    fn parse_llama_cpp_models_invalid() {
        assert!(parse_llama_cpp_models("not json").is_err());
        assert!(parse_llama_cpp_models("{bad}").is_err());
    }

    #[test]
    fn normalize_base_strips_slash() {
        assert_eq!(normalize_base("http://localhost:11434/"), "http://localhost:11434");
    }
}
