//! The in-memory conversation store: goose's messages behind oi-kit's
//! `MachineSession` / `SessionLoader` / `EffectHandler` trio.
//!
//! Every appended message and every usage record becomes an event on the
//! host callback, so the harness sees the conversation as it forms.
//! Persistence (localStorage, D-005) lands in a later phase; the shape here
//! is what that phase will serialize.

use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::inference::InferenceEffect;
use oi_kit_agent::machine::{EffectHandler, MachineSession, SessionLoader};
use oi_kit_agent::operation::{Emitter, MachineEffect};
use oi_kit_provider_types::conversation::message::Message;
use oi_kit_provider_types::conversation::token_usage::ProviderUsage;
use oi_kit_provider_types::conversation::Conversation;
use serde_json::{json, Value};

/// Display text for a stored message. Besides regular Text blocks, oi-kit
/// records provider failures as `MessageContentBlock::Error`; surface those
/// too so a failed model call is visible instead of ending the turn silently.
fn message_text(message: &Message) -> String {
    message
        .content
        .iter()
        .filter_map(|block| {
            block
                .as_text()
                .map(str::to_owned)
                .or_else(|| block.as_error().map(|error| error.message.clone()))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Lets a non-Send value (a JS `Function`) live inside `Arc` structures.
/// Safety: wasm32 is single-threaded, so no data race is possible; on host
/// targets this crate is only ever driven from one thread (tests/checks).
pub struct SendSync<T: ?Sized>(pub T);
unsafe impl<T: ?Sized> Send for SendSync<T> {}
unsafe impl<T: ?Sized> Sync for SendSync<T> {}

/// Host event sink: called with one JSON value per event.
pub type Listener = Arc<dyn Fn(Value) + Send + Sync>;

/// The session the machine steps: the one conversation, in memory.
#[derive(Clone)]
pub struct Session {
    id: String,
    conversation: Conversation,
}

impl Session {
    pub fn new(id: &str, conversation: Conversation) -> Self {
        Self { id: id.to_owned(), conversation }
    }
}

impl MachineSession for Session {
    fn id(&self) -> &str {
        &self.id
    }

    fn conversation(&self) -> Option<&Conversation> {
        Some(&self.conversation)
    }
}

/// What a step of the machine wants done to the store.
pub enum Effect {
    Append(Message),
    Usage(Box<ProviderUsage>),
}

impl From<Message> for Effect {
    fn from(message: Message) -> Self {
        Effect::Append(message)
    }
}

impl MachineEffect for Effect {
    fn ensure_message_ids(&mut self) {
        if let Effect::Append(message) = self {
            if message.id.is_none() {
                *message = std::mem::replace(message, Message::user()).with_generated_id_if_missing();
            }
        }
    }
}

impl InferenceEffect for Effect {
    fn record_usage(usage: ProviderUsage) -> Self {
        Effect::Usage(Box::new(usage))
    }
}

pub struct Store {
    conversation: Mutex<Conversation>,
    listener: Listener,
}

impl Store {
    pub fn new(listener: Listener) -> Self {
        Self { conversation: Mutex::new(Conversation::empty()), listener }
    }

    /// The user's message starts the turn; the host already displays it,
    /// so no event is emitted here.
    pub fn push_user(&self, text: &str) {
        self.conversation.lock().unwrap().push(Message::user().with_text(text));
    }

    /// Replace the whole conversation (D-025: switching conversations).
    pub fn reset(&self, conversation: Conversation) {
        *self.conversation.lock().unwrap() = conversation;
    }

    /// The conversation as a JSON value — `Conversation` is a serde
    /// newtype over `Vec<Message>`, so this is lossless (tool requests,
    /// responses and metadata included). The JS layer persists it and
    /// feeds it back through `Store::reset` (via `Agent::loadHistory`).
    ///
    /// `Message` is plain data, so serialization cannot fail; the `[]`
    /// fallback exists only to keep this infallible for callers. Unlike
    /// the VFS — whose empty blob is harmless scratch state — this one is
    /// destructive: the host would persist `[]` over the user's saved
    /// conversation. Revisit this line before adding any field that can
    /// fail to serialize, or propagate the error instead.
    pub fn conversation_json(&self) -> Value {
        serde_json::to_value(&*self.conversation.lock().unwrap())
            .unwrap_or_else(|_| Value::Array(Vec::new()))
    }

    pub fn emit(&self, event: Value) {
        (self.listener)(event);
    }
}

/// The store as oi-kit's machine sees it.
pub struct Runtime(pub Arc<Store>);

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl SessionLoader<Session> for Runtime {
    async fn load(&self, session_id: &str) -> Result<Session> {
        Ok(Session::new(session_id, self.0.conversation.lock().unwrap().clone()))
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl EffectHandler<Session, Effect> for Runtime {
    async fn apply_effects(&self, _session: &Session, effects: &mut [Effect], _emit: &Emitter) -> Result<()> {
        for effect in effects.iter() {
            match effect {
                Effect::Append(message) => {
                    let text = message_text(message);
                    if !text.is_empty() {
                        let role = serde_json::to_value(&message.role)
                            .ok()
                            .and_then(|v| v.as_str().map(String::from))
                            .unwrap_or_else(|| format!("{:?}", message.role));
                        self.0.emit(json!({"type": "message", "role": role, "text": text}));
                    }
                    self.0.conversation.lock().unwrap().push(message.clone());
                }
                Effect::Usage(usage) => {
                    self.0.emit(json!({
                        "type": "usage",
                        "model": usage.model,
                        "input_tokens": usage.usage.input_tokens,
                        "output_tokens": usage.usage.output_tokens,
                    }));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oi_kit_provider_types::conversation::message::{MessageContentBlock, MessageErrorKind};

    #[test]
    fn message_text_surfaces_error_blocks() {
        let message = Message::assistant().with_error(MessageErrorKind::Other, "HTTP 500: boom");
        assert_eq!(message_text(&message), "HTTP 500: boom");
    }

    #[test]
    fn message_text_keeps_text_and_error_blocks_joined() {
        let mut message = Message::assistant().with_text("partial");
        message.content.push(MessageContentBlock::error(
            MessageErrorKind::Authentication,
            "bad key",
        ));
        assert_eq!(message_text(&message), "partial\nbad key");
    }
}
