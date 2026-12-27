//! P2a: the OpenAI-compatible HTTP provider (D-022/D-013).
//!
//! Same assembly as `FakeProvider` — oi-kit's `openai` format helpers build
//! the request and parse the response — but the answer comes from a real
//! `fetch` to `{base_url}/chat/completions` instead of the scripted fake.
//! Non-streaming for now (`stream: false`); SSE deltas are P2b.
//!
//! The default base URL points at `make fake-provider` (scripts/
//! fake_openai.py), so the whole loop — inference, tool calls, usage — is
//! testable without keys or network. Settings UI (D-023) is deferred;
//! `config.baseUrl` / `config.model` / `config.apiKey` from D-013 already
//! override.

use async_trait::async_trait;
use oi_kit_provider_types::base::{stream_from_single_message, MessageStream, Provider};
use oi_kit_provider_types::errors::ProviderError;
use oi_kit_provider_types::formats::openai;
use oi_kit_provider_types::images::ImageFormat;
use oi_kit_provider_types::model::ModelConfig;
use oi_kit_provider_types::conversation::token_usage::ProviderUsage;
use rmcp::model::Tool;
use serde_json::Value;

use super::auth;

/// Dev default: the fake OpenAI server (`make fake-provider`, D-022).
pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:8790/v1";

pub struct OpenAiProvider {
    pub base_url: String,
    api_key: Option<String>,
}

impl OpenAiProvider {
    pub fn new(base_url: impl Into<String>, api_key: Option<String>) -> Self {
        Self {
            base_url: base_url.into(),
            api_key: auth::normalize_api_key(api_key.as_deref()),
        }
    }
}

fn execution(error: impl std::fmt::Display) -> ProviderError {
    ProviderError::ExecutionError(error.to_string())
}

/// Extract a concise message from a rejected fetch JsValue: the JS Error's
/// `name`/`message` when available (via Reflect, without stack), or a
/// plain string fallback. Never includes headers or key material.
fn fetch_rejection_message(error: &wasm_bindgen::JsValue) -> String {
    let field = |key: &str| {
        js_sys::Reflect::get(error, &wasm_bindgen::JsValue::from_str(key))
            .ok()
            .and_then(|value| value.as_string())
    };
    let name = field("name");
    let message = field("message");
    let fallback = error.as_string();
    super::fetch_error::format_fetch_error(name.as_deref(), message.as_deref(), fallback.as_deref())
}

/// POST the request body to `{base_url}/chat/completions`, return the body
/// text. This module is wasm32-only (glue/mod.rs); host tests drive
/// `FakeProvider` instead.
async fn http_post(
    base_url: &str,
    api_key: Option<&str>,
    body: &str,
) -> Result<String, ProviderError> {
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;

    let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
    let headers = web_sys::Headers::new().map_err(|e| execution(format!("headers: {e:?}")))?;
    headers
        .set("Content-Type", "application/json")
        .map_err(|e| execution(format!("header set: {e:?}")))?;
    if let Some(authorization) = auth::bearer_header(api_key) {
        // Keep errors generic: never echo the key or header value.
        headers
            .set(auth::AUTHORIZATION_HEADER, &authorization)
            .map_err(|_| execution("failed to set Authorization header"))?;
    }

    let opts = web_sys::RequestInit::new();
    // Non-deprecated setters (web-sys 0.3.107).
    opts.set_method("POST");
    opts.set_headers(&headers);
    opts.set_body_opt_str(Some(body));

    let request = web_sys::Request::new_with_str_and_init(&url, &opts)
        .map_err(|e| execution(format!("request: {e:?}")))?;

    let window = web_sys::window().ok_or_else(|| execution("no window"))?;
    let resp_value = JsFuture::from(window.fetch_with_request(&request))
        .await
        .map_err(|e| execution(fetch_rejection_message(&e)))?;
    let resp: web_sys::Response = resp_value
        .dyn_into()
        .map_err(|_| execution("fetch did not return a Response"))?;

    // web-sys 0.3.107: Response::text() returns Result<Promise, JsValue>.
    let text_promise = resp.text().map_err(|e| execution(format!("text(): {e:?}")))?;
    let text = JsFuture::from(text_promise)
        .await
        .map_err(|e| execution(format!("body read: {e:?}")))?
        .as_string()
        .unwrap_or_default();

    if !resp.ok() {
        let snippet: String = text.chars().take(300).collect();
        return Err(execution(format!("HTTP {}: {}", resp.status(), snippet)));
    }
    Ok(text)
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl Provider for OpenAiProvider {
    fn get_name(&self) -> &str {
        "openai-compatible"
    }

    async fn stream(
        &self,
        model_config: &ModelConfig,
        system: &str,
        messages: &[oi_kit_provider_types::conversation::message::Message],
        tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        let request = openai::create_request(
            model_config,
            system,
            messages,
            tools,
            &ImageFormat::OpenAi,
            false, // non-streaming; SSE deltas are P2b
        )
        .map_err(execution)?;

        let body = serde_json::to_string(&request).map_err(execution)?;
        let text = http_post(&self.base_url, self.api_key.as_deref(), &body).await?;
        let response: Value =
            serde_json::from_str(&text).map_err(|e| execution(format!("bad JSON response: {e}")))?;

        // Provider-shaped errors ({"error": {...}}) surface as ProviderError.
        if let Some(error) = response.get("error") {
            let message = error.get("message").and_then(Value::as_str).unwrap_or("unknown error");
            return Err(execution(message));
        }

        let message = openai::response_to_message(&response).map_err(execution)?;
        let usage = openai::get_usage(&response);
        let model = response["model"].as_str().unwrap_or(&model_config.model_name).to_owned();
        Ok(stream_from_single_message(message, ProviderUsage::new(model, usage)))
    }
}