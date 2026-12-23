use std::time::Duration;

use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::json;

use crate::http::error::ApiError;

/// Suggestions for the web app. A project may use any other OpenRouter model id.
pub const SUGGESTED_MODELS: [&str; 3] =
    ["openai/text-embedding-3-small", "openai/text-embedding-3-large", "openai/text-embedding-ada-002"];

const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_MODEL_LENGTH: usize = 100;

/// The one spelling of a model id that is ever stored: trimmed and lower-cased. None when it
/// could not be a model id. Every write to a `model_name` column goes through this.
pub fn normalize_model(model: &str) -> Option<String> {
    let name = model.trim().to_ascii_lowercase();
    let allowed = |byte: u8| byte.is_ascii_alphanumeric() || b"._/:-".contains(&byte);
    (!name.is_empty() && name.len() <= MAX_MODEL_LENGTH && name.bytes().all(allowed)).then_some(name)
}

/// As `normalize_model`, and it must also read `platform/model`. This is for a model someone
/// is choosing. Reads stay tolerant, because an older database may hold a bare name.
pub fn normalize_chosen_model(model: &str) -> Option<String> {
    normalize_model(model).filter(|name| {
        matches!(name.split_once('/'), Some((platform, model))
            if !platform.is_empty() && !model.is_empty() && !model.contains('/'))
    })
}

/// The only way out to OpenRouter.
pub struct Embedder {
    client: reqwest::Client,
    url: String,
}

#[derive(Deserialize)]
struct Answer {
    data: Vec<Embedding>,
}

#[derive(Deserialize)]
struct Embedding {
    embedding: Vec<f64>,
}

impl Embedder {
    pub fn new(base_url: &str) -> Result<Self, String> {
        let client = reqwest::Client::builder().timeout(TIMEOUT).build().map_err(|err| err.to_string())?;
        Ok(Self { client, url: format!("{base_url}/embeddings") })
    }

    /// Embed one piece of text with the caller's own key. `model` is already normalized.
    ///
    /// OpenRouter's own explanation of a failure is logged and never returned: it can carry
    /// account details, and echoing it would let a caller probe someone else's service.
    pub async fn embed(&self, api_key: &str, model: &str, input: &str) -> Result<Vec<f64>, ApiError> {
        let bad_gateway = |message: String| ApiError::new(StatusCode::BAD_GATEWAY, message);
        let unreachable = |err: reqwest::Error| {
            bad_gateway(if err.is_timeout() {
                format!("OpenRouter did not respond within {}s", TIMEOUT.as_secs())
            } else {
                format!("Could not reach OpenRouter: {err}")
            })
        };
        let response = self
            .client
            .post(&self.url)
            .bearer_auth(api_key)
            .json(&json!({ "model": model, "input": input }))
            .send()
            .await
            .map_err(unreachable)?;
        let status = response.status();
        let body = response.bytes().await.map_err(unreachable)?;

        if !status.is_success() {
            eprintln!(
                "[embeddings] OpenRouter returned {} for model {model}: {}",
                status.as_u16(),
                String::from_utf8_lossy(&body)
            );
            // 502 and not 401: the caller's session is fine, it is OpenRouter that refused.
            let key_rejected = matches!(status.as_u16(), 401 | 403);
            let message = if key_rejected {
                "OpenRouter rejected your API key. Check the key saved in your profile."
            } else {
                "OpenRouter could not generate embeddings for this model."
            };
            return Err(ApiError { key_rejected, ..bad_gateway(message.to_owned()) });
        }
        serde_json::from_slice::<Answer>(&body)
            .ok()
            .and_then(|answer| answer.data.into_iter().next())
            .map(|first| first.embedding)
            .ok_or_else(|| bad_gateway("OpenRouter returned an unexpected embeddings response".to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_names_have_one_spelling() {
        assert_eq!(
            normalize_model("  OpenAI/Text-Embedding-3-Small ").as_deref(),
            Some("openai/text-embedding-3-small")
        );
        for bad in ["", "bad model", "โมเดล", &"x".repeat(101)] {
            assert_eq!(normalize_model(bad), None, "{bad}");
        }
        assert!(normalize_chosen_model("openai/text-embedding-3-small").is_some());
        for bad in ["text-embedding-3-small", "a/b/c", "/b", "a/"] {
            assert_eq!(normalize_chosen_model(bad), None, "{bad}");
        }
    }
}
