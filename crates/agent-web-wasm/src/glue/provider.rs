//! The first-pass provider: the scripted fake, behind oi-kit's `Provider`
//! trait using oi-kit's own OpenAI chat format (same assembly as
//! durable-oi's `OpenAiChat`, minus the journal). The real provider
//! (OpenRouter or a proxy Worker — D-006, still open) replaces this in P2
//! without touching anything above it.

use async_trait::async_trait;
use oi_kit_provider_types::base::{stream_from_single_message, MessageStream, Provider};
use oi_kit_provider_types::conversation::message::Message;
use oi_kit_provider_types::conversation::token_usage::ProviderUsage;
use oi_kit_provider_types::errors::ProviderError;
use oi_kit_provider_types::formats::openai;
use oi_kit_provider_types::images::ImageFormat;
use oi_kit_provider_types::model::ModelConfig;
use rmcp::model::Tool;
use serde_json::Value;

use super::fake;

pub struct FakeProvider;

impl FakeProvider {
    pub fn new() -> Self {
        Self
    }
}

fn execution(error: impl std::fmt::Display) -> ProviderError {
    ProviderError::ExecutionError(error.to_string())
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl Provider for FakeProvider {
    fn get_name(&self) -> &str {
        "fake"
    }

    async fn stream(
        &self,
        model_config: &ModelConfig,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        let request = openai::create_request(model_config, system, messages, tools, &ImageFormat::OpenAi, false)
            .map_err(execution)?;
        let response: Value = fake::answer(&request);
        let message = openai::response_to_message(&response).map_err(execution)?;
        let usage = openai::get_usage(&response);
        let model = response["model"].as_str().unwrap_or(&model_config.model_name).to_owned();
        Ok(stream_from_single_message(message, ProviderUsage::new(model, usage)))
    }
}