//! Blocking HTTP client with LangChain-style provider conventions.
//!
//! ## Provider resolution
//!
//! The active provider is resolved fresh on every call:
//!
//! 1. If `LLM_PROVIDER` is set (case-insensitive: `openai`, `azure` /
//!    `azure_openai`, `anthropic` / `claude`) it wins.
//! 2. Otherwise auto-detect from which provider's env vars are present:
//!    `AZURE_OPENAI_ENDPOINT` → Azure, `ANTHROPIC_API_KEY` → Anthropic,
//!    `OPENAI_API_KEY` → OpenAI.
//! 3. Fallback: OpenAI with model `gpt-5.2` (call will fail with a clear
//!    "OPENAI_API_KEY not set" if no key is in the postmaster environment).
//!
//! ## Per-provider env vars (LangChain conventions)
//!
//! ### OpenAI
//! - `OPENAI_API_KEY`   (required)
//! - `OPENAI_BASE_URL`  (optional; default `https://api.openai.com/v1`)
//! - `OPENAI_MODEL`     (optional; default `gpt-5.2`)
//!
//! ### Azure OpenAI
//! - `AZURE_OPENAI_ENDPOINT`       (required; e.g. `https://my-res.openai.azure.com`)
//! - `AZURE_OPENAI_DEPLOYMENT`     (required; the deployment name)
//! - `AZURE_OPENAI_API_VERSION`    (optional; default `2025-04-01-preview`)
//! - `AZURE_OPENAI_API_KEY`        (one of either auth path)
//! - `AZURE_OPENAI_AD_TOKEN`       (alternative: a pre-acquired bearer token,
//!                                  e.g. from `az account get-access-token
//!                                  --resource https://cognitiveservices.azure.com/.default`)
//!
//! ### Anthropic
//! - `ANTHROPIC_API_KEY`   (required)
//! - `ANTHROPIC_BASE_URL`  (optional; default `https://api.anthropic.com/v1`)
//! - `ANTHROPIC_MODEL`     (optional; default `claude-sonnet-4-20250514`)
//!
//! ### Cross-provider
//! - `LLM_MAX_TOKENS` (optional; default `1024`)

use std::time::Duration;

const DEFAULT_OPENAI_MODEL: &str = "gpt-5.2";
const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
const DEFAULT_ANTHROPIC_MODEL: &str = "claude-sonnet-4-20250514";
const DEFAULT_ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com/v1";
const DEFAULT_AZURE_API_VERSION: &str = "2025-04-01-preview";
const DEFAULT_MAX_TOKENS: u32 = 1024;
const HTTP_TIMEOUT: Duration = Duration::from_secs(55);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    OpenAi,
    AzureOpenAi,
    Anthropic,
}

impl Provider {
    /// Resolve provider per the rules in the module doc comment.
    pub fn resolve() -> Self {
        if let Ok(name) = std::env::var("LLM_PROVIDER") {
            match name.to_ascii_lowercase().as_str() {
                "openai" | "oai" => return Self::OpenAi,
                "azure" | "azure_openai" | "azureopenai" | "aoai" => {
                    return Self::AzureOpenAi
                }
                "anthropic" | "claude" => return Self::Anthropic,
                _ => {} // fall through to auto-detect
            }
        }
        if std::env::var("AZURE_OPENAI_ENDPOINT").is_ok() {
            return Self::AzureOpenAi;
        }
        if std::env::var("ANTHROPIC_API_KEY").is_ok() {
            return Self::Anthropic;
        }
        if std::env::var("OPENAI_API_KEY").is_ok() {
            return Self::OpenAi;
        }
        Self::OpenAi
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::AzureOpenAi => "azure_openai",
            Self::Anthropic => "anthropic",
        }
    }
}

pub fn call_llm(prompt: &str) -> Result<String, String> {
    let provider = Provider::resolve();
    let max_tokens = env_u32("LLM_MAX_TOKENS").unwrap_or(DEFAULT_MAX_TOKENS);

    let client = reqwest::blocking::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .build()
        .map_err(|e| format!("[{}] reqwest client build failed: {e}", provider.name()))?;

    match provider {
        Provider::OpenAi => call_openai(&client, prompt, max_tokens),
        Provider::AzureOpenAi => call_azure_openai(&client, prompt, max_tokens),
        Provider::Anthropic => call_anthropic(&client, prompt, max_tokens),
    }
}

fn env_u32(key: &str) -> Option<u32> {
    std::env::var(key).ok().and_then(|s| s.parse().ok())
}

// ── OpenAI ───────────────────────────────────────────────────────────────

fn call_openai(
    client: &reqwest::blocking::Client,
    prompt: &str,
    max_tokens: u32,
) -> Result<String, String> {
    let api_key = std::env::var("OPENAI_API_KEY")
        .map_err(|_| "[openai] OPENAI_API_KEY not set".to_string())?;
    let base = std::env::var("OPENAI_BASE_URL")
        .unwrap_or_else(|_| DEFAULT_OPENAI_BASE_URL.to_string());
    let model = std::env::var("OPENAI_MODEL")
        .unwrap_or_else(|_| DEFAULT_OPENAI_MODEL.to_string());

    let url = format!("{}/responses", base.trim_end_matches('/'));
    let body = serde_json::json!({
        "model": model,
        "input": prompt,
        "max_output_tokens": max_tokens,
    });

    let resp = client
        .post(&url)
        .bearer_auth(&api_key)
        .json(&body)
        .send()
        .map_err(|e| format!("[openai] HTTP send failed: {e}"))?;

    let status = resp.status();
    let text = resp.text().unwrap_or_default();
    if !status.is_success() {
        return Err(format!("[openai] HTTP {status}: {text}"));
    }
    parse_openai_response("openai", &text)
}

// ── Azure OpenAI ─────────────────────────────────────────────────────────

fn call_azure_openai(
    client: &reqwest::blocking::Client,
    prompt: &str,
    max_tokens: u32,
) -> Result<String, String> {
    let endpoint = std::env::var("AZURE_OPENAI_ENDPOINT")
        .map_err(|_| "[azure_openai] AZURE_OPENAI_ENDPOINT not set".to_string())?;
    let endpoint = endpoint.trim_end_matches('/').to_string();
    let deployment = std::env::var("AZURE_OPENAI_DEPLOYMENT")
        .or_else(|_| std::env::var("AZURE_OPENAI_MODEL"))
        .map_err(|_| {
            "[azure_openai] AZURE_OPENAI_DEPLOYMENT (or AZURE_OPENAI_MODEL) not set".to_string()
        })?;
    let api_version = std::env::var("AZURE_OPENAI_API_VERSION")
        .unwrap_or_else(|_| DEFAULT_AZURE_API_VERSION.to_string());

    // Auth: AAD bearer token takes precedence if both are set.
    let ad_token = std::env::var("AZURE_OPENAI_AD_TOKEN").ok();
    let api_key = std::env::var("AZURE_OPENAI_API_KEY").ok();
    if ad_token.is_none() && api_key.is_none() {
        return Err("[azure_openai] need AZURE_OPENAI_AD_TOKEN or AZURE_OPENAI_API_KEY".into());
    }

    let url = format!("{endpoint}/openai/responses?api-version={api_version}");
    let body = serde_json::json!({
        "model": deployment,
        "input": prompt,
        "max_output_tokens": max_tokens,
    });

    let mut req = client.post(&url).json(&body);
    if let Some(token) = ad_token {
        req = req.bearer_auth(token);
    } else if let Some(key) = api_key {
        req = req.header("api-key", key);
    }

    let resp = req
        .send()
        .map_err(|e| format!("[azure_openai] HTTP send failed: {e}"))?;
    let status = resp.status();
    let text = resp.text().unwrap_or_default();
    if !status.is_success() {
        return Err(format!("[azure_openai] HTTP {status}: {text}"));
    }
    parse_openai_response("azure_openai", &text)
}

/// Parse an OpenAI-style Responses-API JSON body, returning the concatenated
/// text. Handles both the convenience `output_text` field and the structured
/// `output[].content[].text` form.
fn parse_openai_response(provider: &str, body: &str) -> Result<String, String> {
    let v: serde_json::Value = serde_json::from_str(body)
        .map_err(|e| format!("[{provider}] response JSON parse failed: {e}; body: {body}"))?;

    if let Some(s) = v.get("output_text").and_then(|x| x.as_str()) {
        return Ok(s.to_string());
    }

    let mut out = String::new();
    if let Some(items) = v.get("output").and_then(|o| o.as_array()) {
        for item in items {
            if let Some(content) = item.get("content").and_then(|c| c.as_array()) {
                for block in content {
                    if let Some(t) = block.get("text").and_then(|t| t.as_str()) {
                        out.push_str(t);
                    }
                }
            }
        }
    }

    if out.is_empty() {
        return Err(format!("[{provider}] response had no text content: {body}"));
    }
    Ok(out)
}

// ── Anthropic ────────────────────────────────────────────────────────────

fn call_anthropic(
    client: &reqwest::blocking::Client,
    prompt: &str,
    max_tokens: u32,
) -> Result<String, String> {
    let api_key = std::env::var("ANTHROPIC_API_KEY")
        .map_err(|_| "[anthropic] ANTHROPIC_API_KEY not set".to_string())?;
    let base = std::env::var("ANTHROPIC_BASE_URL")
        .unwrap_or_else(|_| DEFAULT_ANTHROPIC_BASE_URL.to_string());
    let model = std::env::var("ANTHROPIC_MODEL")
        .unwrap_or_else(|_| DEFAULT_ANTHROPIC_MODEL.to_string());

    let url = format!("{}/messages", base.trim_end_matches('/'));
    let body = serde_json::json!({
        "model": model,
        "max_tokens": max_tokens,
        "messages": [ { "role": "user", "content": prompt } ],
    });

    let resp = client
        .post(&url)
        .header("x-api-key", &api_key)
        .header("anthropic-version", "2023-06-01")
        .json(&body)
        .send()
        .map_err(|e| format!("[anthropic] HTTP send failed: {e}"))?;

    let status = resp.status();
    let text = resp.text().unwrap_or_default();
    if !status.is_success() {
        return Err(format!("[anthropic] HTTP {status}: {text}"));
    }

    let v: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| format!("[anthropic] response JSON parse failed: {e}; body: {text}"))?;

    let mut out = String::new();
    if let Some(items) = v.get("content").and_then(|c| c.as_array()) {
        for item in items {
            if item.get("type").and_then(|t| t.as_str()) == Some("text") {
                if let Some(t) = item.get("text").and_then(|t| t.as_str()) {
                    out.push_str(t);
                }
            }
        }
    }

    if out.is_empty() {
        return Err(format!("[anthropic] response had no text: {text}"));
    }
    Ok(out)
}
