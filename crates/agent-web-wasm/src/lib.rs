//! agent-web-wasm — minimal, opinionated JS API for the in-browser agent runtime.
//!
//! The whole surface is (contract: DECISIONS.md D-002/D-003/D-013):
//!
//! ```js
//! const agent = AgentWeb.start({
//!   onEvent,       // required — onEvent(jsonString), one event channel
//!   systemPrompt,  // optional — replaces the default system prompt
//!   tools,         // optional — D-015 tool definitions, as pure data
//!   config,        // optional — opinionated bag (model, baseUrl, apiKey, ...)
//! });
//! agent.send("do the thing");   // -> Promise, resolves when the turn ends
//! agent.stop();                 // cancel the running turn
//! agent.reply(id, allow);       // answer a `confirm` event (tool approval)
//! agent.history();              // -> JSON string: the conversation, lossless
//! agent.loadHistory(json);      // restore a persisted conversation (D-025)
//! agent.shell(command);         // -> Promise<string>: run a command in
//!                               //    the agent's in-browser shell over the
//!                               //    VFS (D-027); a promise because the
//!                               //    shell is event-loop driven (D-035)
//! ```
//!
//! Everything else (provider, session state, the state machine) is
//! opinionated inside this crate on purpose. The host page and the
//! bookmarklet never see oi-kit.
//!
//! First pass (PLAN.md P1): oi-kit's `StateMachine` driven in memory over
//! an in-memory store, with host tools dispatched to the page over the
//! postMessage bridge. Provider (P2a): wasm builds speak OpenAI-wire over
//! `fetch` (`glue::openai_provider`, default = the fake server, D-022);
//! host builds keep the scripted fake so tests need no network.

use std::sync::{Arc, Mutex};

use js_sys::Function;
use wasm_bindgen::prelude::*;

mod bridge;
mod glue;

pub use bridge::{ToolDef, ToolParam};
use bridge::{Approvals, Bridge, PageTools};
#[cfg(target_arch = "wasm32")]
use glue::openai_provider::{OpenAiProvider, DEFAULT_BASE_URL};
#[cfg(not(target_arch = "wasm32"))]
use glue::provider::FakeProvider;
use glue::shell::{PageAccess, ShellSession, ShellTools};
use glue::store::{Listener, Runtime, SendSync, Session, Store, Effect};

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::inference::InferenceRunner;
use oi_kit_agent::machine::{SessionLoader, StateMachine, Step};
use oi_kit_agent::operation::{Emitter, Operation, RunStatus};
use oi_kit_agent::tool::ToolOperation;
use oi_kit_provider_types::base::Provider;
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::model::ModelConfig;
use serde_json::json;
use tokio_util::sync::CancellationToken;

/// Passes a turn may take before the loop calls it broken. Each model call
/// or tool batch is one pass.
const MAX_PASSES: usize = 200;

const DEFAULT_SYSTEM_PROMPT: &str = "You are agent-web, an assistant running in the \
user's browser. You can use the provided tools to read and act on the page. You also \
have a `shell` tool: a small in-browser shell over a virtual filesystem that persists \
across turns (builtins: echo, pwd, cd, ls, cat, mkdir, rm, write, grep, true, false, \
source, help, run_js; `>`/`>>`/`<` redirection works over the VFS, e.g. \
`echo hey > file.txt`). \
Scratch space lives in `/tmp`: it is not persisted and disappears on reload. \
Playbooks may live in `/skills` as markdown files — read them with `cat`, search \
them with `grep -r`, and write new ones with `write` or `cat > /skills/name.md`. \
Use the shell to \
take notes, stage text, and run multi-step commands. The shell's `run_js` builtin \
evaluates JavaScript on the host page (`run_js -c '1+1'`, a script file, or stdin); \
every call asks the user first, so only use it when the page itself must act. \
`help` lists the builtins and every builtin answers `--help`. \
Be concise. When a tool's result \
matters, quote the parts you relied on.";

/// The system prompt as an oi-kit operation (D-013: the host may replace it).
pub struct SystemPromptOp(pub String);

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl Operation<Session, Effect> for SystemPromptOp {
    fn name(&self) -> &'static str {
        "system_prompt"
    }

    async fn prompt_parts(
        &self,
        _session: &Session,
        _conversation: &Conversation,
    ) -> Result<Vec<(String, String)>> {
        Ok(vec![("system".into(), self.0.clone())])
    }
}

/// Build the opinionated `ModelConfig` from the host's `config` bag.
/// Only `model` is read in the first pass; everything else keeps oi-kit's
/// off defaults.
fn model_config(config: &Option<serde_json::Value>) -> ModelConfig {
    let model_name = config
        .as_ref()
        .and_then(|c| c.get("model"))
        .and_then(|m| m.as_str())
        .unwrap_or("fake-model")
        .to_owned();
    ModelConfig {
        model_name,
        context_limit: None,
        temperature: None,
        max_tokens: None,
        toolshim: false,
        toolshim_model: None,
        request_params: None,
        reasoning: None,
        supports_vision: None,
        request_headers: None,
    }
}

/// Everything one `Agent` owns.
struct Inner {
    store: Arc<Store>,
    provider: Arc<dyn Provider>,
    system_prompt: String,
    tools: Vec<ToolDef>,
    bridge: Arc<Bridge>,
    approvals: Arc<Approvals>,
    model: ModelConfig,
    /// The brush shell + VFS (D-027), behind the built-in `shell` tool.
    shell: Arc<ShellSession>,
    busy: Mutex<bool>,
    cancel: Mutex<Option<CancellationToken>>,
}

/// One turn, driven to its end in memory. Assembly mirrors durable-oi's
/// `glue/turn.rs`: system prompt, then tools, then inference last.
async fn run_turn(inner: &Arc<Inner>, text: &str) -> Result<()> {
    {
        let mut busy = inner.busy.lock().unwrap();
        if *busy {
            anyhow::bail!("a turn is already running");
        }
        *busy = true;
    }
    let outcome = run_turn_inner(inner, text).await;
    *inner.busy.lock().unwrap() = false;
    *inner.cancel.lock().unwrap() = None;
    match outcome {
        Ok(()) => Ok(()),
        Err(error) => {
            inner.store.emit(json!({"type": "turn_error", "error": error.to_string()}));
            Err(error)
        }
    }
}

async fn run_turn_inner(inner: &Arc<Inner>, text: &str) -> Result<()> {
    let cancel = CancellationToken::new();
    *inner.cancel.lock().unwrap() = Some(cancel.clone());

    inner.store.push_user(text);
    inner.store.emit(json!({"type": "turn_started"}));

    // Machine assembly: system prompt, tools, inference last. The built-in
    // `shell` tool (D-027) is always offered; a host page tool named
    // `shell` wins instead (oi-kit bails on duplicate tool names across
    // providers, so the host is never shadowed).
    let mut steps: Vec<Step<Session, Effect>> = Vec::new();
    steps.push(Step::Operation(Arc::new(SystemPromptOp(inner.system_prompt.clone()))));
    let emit: Listener = {
        // The store's listener, for tool_call/tool_result/confirm events.
        let store = inner.store.clone();
        Arc::new(move |event: serde_json::Value| store.emit(event))
    };
    let mut tool_op = ToolOperation::<Session>::new();
    let host_has_shell = inner.tools.iter().any(|def| def.name == "shell");
    if !host_has_shell {
        tool_op = tool_op.with_provider(Arc::new(ShellTools::new(
            inner.shell.clone(),
            emit.clone(),
        )));
    }
    if !inner.tools.is_empty() {
        let page_tools = PageTools::new(
            inner.tools.clone(),
            inner.bridge.clone(),
            inner.approvals.clone(),
            emit,
        );
        tool_op = tool_op.with_provider(Arc::new(page_tools));
    }
    steps.push(Step::Operation(Arc::new(tool_op)));
    steps.push(Step::Inference(Arc::new(InferenceRunner::<Session, Effect>::new(
        inner.provider.clone(),
        inner.model.clone(),
    ))));
    let machine = StateMachine::new(steps, cancel.clone());

    let runtime = Runtime(inner.store.clone());
    // oi-kit's own event channel; this crate reports through the store's
    // listener instead, so the receiver is dropped.
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let emit = Emitter::new(tx, cancel.clone());

    let mut passes = 0;
    let mut stopped = false;
    loop {
        passes += 1;
        if passes > MAX_PASSES {
            anyhow::bail!("the turn took more than {MAX_PASSES} passes");
        }
        let session = runtime.load("session").await?;
        let mut step = machine.step(&session, &emit).await?;
        let applied = step.applied_step;
        machine.apply(&runtime, &session, &mut step.effects, &emit).await?;
        match step.status {
            RunStatus::Continuing => {
                // Nothing applied and nothing to save: the machine has no
                // work left; do not spin.
                if applied.is_none() && step.effects.is_empty() {
                    break;
                }
            }
            RunStatus::Yielded => break,
            RunStatus::Cancelled => {
                stopped = true;
                break;
            }
        }
    }
    // Answers what a Stop interrupted and saves what the interrupted step held.
    machine.finalize(&runtime, "session", &emit).await?;

    inner.store.emit(json!({"type": "turn_done", "stopped": stopped}));
    Ok(())
}

/// Settle a JS promise exactly once from a Rust result: `Ok` resolves with
/// `on_ok(value)`, `Err` rejects with the error's `Display` string — the
/// single rejection shape the JS layer knows how to render. `send` and
/// `shell` both drive their async work through this, so the settle path
/// (and the error format) live in one place and a future cannot forget a
/// branch and leave the promise hanging.
fn settle_promise<T, E>(
    resolve: Function,
    reject: Function,
    result: Result<T, E>,
    on_ok: impl FnOnce(T) -> JsValue,
) where
    E: std::fmt::Display,
{
    match result {
        Ok(value) => {
            let _ = resolve.call1(&JsValue::NULL, &on_ok(value));
        }
        Err(error) => {
            let _ = reject.call1(&JsValue::NULL, &JsValue::from_str(&error.to_string()));
        }
    }
}

/// A running agent.
#[wasm_bindgen]
pub struct Agent {
    inner: Arc<Inner>,
}

#[wasm_bindgen]
impl Agent {
    /// Send a user message and run one turn. The returned promise resolves
    /// when the turn ends (done, stopped, or rejected on error).
    pub fn send(&self, text: &str) -> js_sys::Promise {
        js_sys::Promise::new(&mut move |resolve, reject| {
            let inner = self.inner.clone();
            let text = text.to_owned();
            let finish = move |result: Result<()>| {
                settle_promise(resolve, reject, result, |_| JsValue::NULL)
            };
            #[cfg(target_arch = "wasm32")]
            wasm_bindgen_futures::spawn_local(async move { finish(run_turn(&inner, &text).await) });
            // Host target (cargo check / tests): no browser event loop, so
            // the turn is driven inline.
            #[cfg(not(target_arch = "wasm32"))]
            finish(futures::executor::block_on(run_turn(&inner, &text)));
        })
    }

    /// Cancel the running turn, if any.
    pub fn stop(&self) {
        if let Some(cancel) = self.inner.cancel.lock().unwrap().as_ref() {
            cancel.cancel();
        }
    }

    /// Answer a `confirm` event (D-010): allow or deny a tool call.
    pub fn reply(&self, id: &str, allow: bool) {
        self.inner.approvals.reply(id, allow);
    }

    /// The conversation as a JSON string (D-025): lossless `Vec<Message>`
    /// serialization the JS layer persists per conversation and feeds
    /// back via `load_history` when one is opened.
    pub fn history(&self) -> String {
        self.inner.store.conversation_json().to_string()
    }

    /// Replace the in-memory conversation with a persisted one (D-025:
    /// opening a conversation). Refuses while a turn is running. The
    /// history goes through oi-kit's `fix_conversation` first, so state
    /// left by a crashed tab (dangling tool requests, empty messages)
    /// is repaired before the model ever sees it.
    #[wasm_bindgen(js_name = loadHistory)]
    pub fn load_history(&self, json: &str) -> Result<(), JsValue> {
        self.load_history_inner(json).map_err(|e| JsValue::from_str(&e.to_string()))
    }

    /// Run one command in the agent's shell (D-027): the interactive
    /// terminal's entry point, and the same shell the `shell` tool drives.
    /// The returned promise resolves with stdout, then stderr, then
    /// `[exit N]` when non-zero — a promise because the shell is
    /// event-loop driven (D-035): a command may wait on the user (the
    /// `run_js` builtin's approval dialog) and must not block the thread.
    pub fn shell(&self, command: &str) -> js_sys::Promise {
        js_sys::Promise::new(&mut move |resolve, reject| {
            let inner = self.inner.clone();
            let command = command.to_owned();
            let finish = move |result: Result<String>| {
                settle_promise(resolve, reject, result, |text| JsValue::from_str(&text))
            };
            #[cfg(target_arch = "wasm32")]
            wasm_bindgen_futures::spawn_local(async move {
                // Settle with the full result (never `?` out): a failed
                // command must reject the promise, not leave it pending.
                let result = inner
                    .shell
                    .run(&command)
                    .await
                    .map(|out| out.format())
                    .map_err(anyhow::Error::msg);
                finish(result);
            });
            // Host target (cargo check / tests): no browser event loop, so
            // the command is driven inline on the session's runtime.
            #[cfg(not(target_arch = "wasm32"))]
            finish(inner.shell.run_blocking(&command).map(|out| out.format()).map_err(anyhow::Error::msg));
        })
    }
}

impl Agent {
    /// The shell path without the wasm-bindgen error type, so host tests
    /// (no JS runtime) can drive it.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn shell_inner(&self, command: &str) -> Result<String> {
        let output = self.inner.shell.run_blocking(command).map_err(anyhow::Error::msg)?;
        Ok(output.format())
    }
    /// The load path without the wasm-bindgen error type, so host tests
    /// (no JS runtime) can drive it.
    pub fn load_history_inner(&self, json: &str) -> Result<()> {
        if *self.inner.busy.lock().unwrap() {
            anyhow::bail!("cannot load history while a turn is running");
        }
        let value: serde_json::Value =
            serde_json::from_str(json).map_err(|e| anyhow::anyhow!("history JSON invalid: {e}"))?;
        let conversation: Conversation = serde_json::from_value(value)
            .map_err(|e| anyhow::anyhow!("history is not a conversation: {e}"))?;
        let (conversation, issues) = oi_kit_provider_types::conversation::fix_conversation(conversation);
        #[cfg(target_arch = "wasm32")]
        for issue in &issues {
            web_sys::console::warn_1(&JsValue::from_str(&format!("history repaired: {issue}")));
        }
        #[cfg(not(target_arch = "wasm32"))]
        let _ = &issues;
        self.inner.store.reset(conversation);
        Ok(())
    }
}

fn opt_string(options: &JsValue, key: &str) -> Option<String> {
    let v = js_sys::Reflect::get(options, &JsValue::from_str(key)).ok()?;
    if v.is_undefined() || v.is_null() {
        return None;
    }
    v.as_string()
}

fn opt_json(options: &JsValue, key: &str) -> Option<serde_json::Value> {
    let v = js_sys::Reflect::get(options, &JsValue::from_str(key)).ok()?;
    if v.is_undefined() || v.is_null() {
        return None;
    }
    serde_wasm_bindgen::from_value(v).ok()
}

fn opt_tools(options: &JsValue) -> Result<Vec<ToolDef>, JsValue> {
    let v = js_sys::Reflect::get(options, &JsValue::from_str("tools"))
        .map_err(|e| JsValue::from_str(&format!("reflect error: {e:?}")))?;
    if v.is_undefined() || v.is_null() {
        return Ok(Vec::new());
    }
    let tools = serde_wasm_bindgen::from_value::<Vec<ToolDef>>(v)
        .map_err(|e| JsValue::from_str(&format!("options.tools invalid: {e}")))?;
    bridge::validate_tools(&tools).map_err(|e| JsValue::from_str(&e))?;
    Ok(tools)
}

/// Start the agent runtime. Options (D-013):
/// - `onEvent` (required): `Function` called with one JSON string per event.
/// - `systemPrompt` (optional): replaces the default system prompt.
/// - `tools` (optional): D-015 tool definitions, as pure data.
/// - `config` (optional): opinionated bag (`model`, `baseUrl`, `apiKey`, ...).
#[wasm_bindgen]
pub fn start(options: JsValue) -> Result<Agent, JsValue> {
    let on_event = js_sys::Reflect::get(&options, &JsValue::from_str("onEvent"))
        .map_err(|e| JsValue::from_str(&format!("reflect error: {e:?}")))?;
    let on_event = on_event
        .dyn_into::<Function>()
        .map_err(|_| JsValue::from_str("options.onEvent must be a function"))?;
    let on_event = SendSync(on_event);
    let listener: Listener = Arc::new(move |event: serde_json::Value| {
        let _ = on_event.0.call1(&JsValue::NULL, &JsValue::from_str(&event.to_string()));
    });

    let tools = opt_tools(&options)?;
    let config = opt_json(&options, "config");

    let bridge = Arc::new(Bridge::new());
    bridge::install_listener(bridge.clone());
    let approvals = Arc::new(Approvals::new());

    // P2a: wasm builds talk OpenAI-wire to `config.baseUrl` (default: the
    // fake provider, D-022 — settings UI deferred, D-023). Host builds keep
    // the scripted fake so `cargo test` needs no network.
    #[cfg(target_arch = "wasm32")]
    let base_url = config
        .as_ref()
        .and_then(|c| c.get("baseUrl"))
        .and_then(|b| b.as_str())
        .unwrap_or(DEFAULT_BASE_URL)
        .to_owned();
    #[cfg(target_arch = "wasm32")]
    let api_key = glue::auth::api_key_from_config(config.as_ref());
    #[cfg(target_arch = "wasm32")]
    let provider: Arc<dyn Provider> = Arc::new(OpenAiProvider::new(base_url, api_key));
    #[cfg(not(target_arch = "wasm32"))]
    let provider: Arc<dyn Provider> = Arc::new(FakeProvider::new());

    let shell = Arc::new(ShellSession::new().map_err(|e| JsValue::from_str(&e))?);
    // D-036: the shell's `run_js` builtin asks permission through the same
    // approvals, dispatches through the same bridge, and raises its
    // `confirm` on the same listener as the page tools — one trust model
    // for every way code can reach the page.
    shell.set_page_access(PageAccess {
        bridge: bridge.clone(),
        approvals: approvals.clone(),
        emit: listener.clone(),
    });

    Ok(Agent {
        inner: Arc::new(Inner {
            store: Arc::new(Store::new(listener)),
            provider,
            system_prompt: opt_string(&options, "systemPrompt")
                .unwrap_or_else(|| DEFAULT_SYSTEM_PROMPT.to_owned()),
            tools,
            bridge,
            approvals,
            model: model_config(&config),
            shell,
            busy: Mutex::new(false),
            cancel: Mutex::new(None),
        }),
    })
}

/// Route Rust panics to the browser console. The default
/// wasm32-unknown-unknown panic behaviour traps with no output, which
/// makes every panic look like "unreachable executed" in the JS layer.
///
/// Installed via `#[wasm_bindgen(start)]` so it runs exactly once at
/// module instantiation — before any of our code, and never from inside
/// a function that could itself be running during a panic (calling
/// `set_hook` from a panicking thread panics with "cannot modify the
/// panic hook from a panicking thread", which once masked the real
/// message behind a second trap).
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen(start)]
pub fn install_panic_hook() {
    use std::panic::{set_hook, PanicHookInfo};
    set_hook(Box::new(|info: &PanicHookInfo| {
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "non-string panic payload".to_owned());
        let at = info
            .location()
            .map(|l| format!(" at {}:{}", l.file(), l.line()))
            .unwrap_or_default();
        web_sys::console::error_1(&JsValue::from_str(&format!("panic: {msg}{at}")));
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Collect events from a driven turn.
    fn harness(tools: Vec<ToolDef>) -> (Arc<Inner>, Arc<Mutex<Vec<serde_json::Value>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let collector = events.clone();
        let listener: Listener = Arc::new(move |event: serde_json::Value| {
            collector.lock().unwrap().push(event);
        });
        let inner = harness_with_listener(tools, Arc::new(Approvals::new()), listener);
        (inner, events)
    }

    fn harness_with_listener(
        tools: Vec<ToolDef>,
        approvals: Arc<Approvals>,
        listener: Listener,
    ) -> Arc<Inner> {
        harness_with_provider(
            Arc::new(FakeProvider::new()),
            tools,
            approvals,
            listener,
        )
    }

    fn harness_with_provider(
        provider: Arc<dyn Provider>,
        tools: Vec<ToolDef>,
        approvals: Arc<Approvals>,
        listener: Listener,
    ) -> Arc<Inner> {
        Arc::new(Inner {
            store: Arc::new(Store::new(listener)),
            provider,
            system_prompt: DEFAULT_SYSTEM_PROMPT.to_owned(),
            tools,
            bridge: Arc::new(Bridge::new()),
            approvals,
            model: model_config(&None),
            shell: Arc::new(ShellSession::new().expect("shell session builds")),
            busy: Mutex::new(false),
            cancel: Mutex::new(None),
        })
    }

    struct FailingProvider;

    #[cfg_attr(not(target_arch = "wasm32"), async_trait)]
    #[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
    impl Provider for FailingProvider {
        fn get_name(&self) -> &str {
            "failing"
        }

        async fn stream(
            &self,
            _model_config: &ModelConfig,
            _system: &str,
            _messages: &[oi_kit_provider_types::conversation::message::Message],
            _tools: &[rmcp::model::Tool],
        ) -> std::result::Result<
            oi_kit_provider_types::base::MessageStream,
            oi_kit_provider_types::errors::ProviderError,
        > {
            Err(oi_kit_provider_types::errors::ProviderError::ExecutionError(
                "HTTP 500: provider boom".into(),
            ))
        }
    }

    fn types(events: &[serde_json::Value]) -> Vec<String> {
        events.iter().filter_map(|e| e["type"].as_str().map(String::from)).collect()
    }

    #[test]
    fn turn_runs_end_to_end_with_fake_provider() {
        let (inner, events) = harness(Vec::new());
        futures::executor::block_on(run_turn(&inner, "hello there")).unwrap();
        let events = events.lock().unwrap().clone();
        let seen = types(&events);
        assert_eq!(seen.first().map(String::as_str), Some("turn_started"));
        assert!(seen.contains(&"message".to_string()), "events: {seen:?}");
        assert!(seen.contains(&"usage".to_string()), "events: {seen:?}");
        assert_eq!(seen.last().map(String::as_str), Some("turn_done"));
        let answer = events
            .iter()
            .find(|e| e["type"] == "message")
            .and_then(|e| e["text"].as_str())
            .unwrap_or("");
        assert!(answer.contains("I read"), "fake should quote what it read: {answer}");
        assert!(answer.contains("hello there"));
    }

    #[test]
    fn provider_failure_surfaces_in_message_event_and_finishes_cleanly() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let collector = events.clone();
        let listener: Listener = Arc::new(move |event: serde_json::Value| {
            collector.lock().unwrap().push(event);
        });
        let inner = harness_with_provider(
            Arc::new(FailingProvider),
            Vec::new(),
            Arc::new(Approvals::new()),
            listener,
        );
        futures::executor::block_on(run_turn(&inner, "hello")).unwrap();

        let events = events.lock().unwrap().clone();
        let seen = types(&events);
        assert_eq!(seen.last().map(String::as_str), Some("turn_done"), "events: {seen:?}");
        let surfaced = events
            .iter()
            .find(|e| e["type"] == "message")
            .unwrap_or_else(|| panic!("provider error vanished: {seen:?}"));
        assert_eq!(surfaced["role"], "assistant");
        let text = surfaced["text"].as_str().unwrap_or("");
        assert!(text.contains("provider boom"), "{surfaced}");
        // The error message stays in history, so the failed turn is not lost.
        let history = inner.store.conversation_json().to_string();
        assert!(history.contains("provider boom"), "{history}");
    }

    #[test]
    fn api_key_config_is_optional_and_stays_out_of_model_config() {
        let config = Some(json!({
            "model": "gpt-test",
            "baseUrl": "http://127.0.0.1:8790/v1",
            "apiKey": "  sk-secret  ",
        }));
        assert_eq!(
            glue::auth::api_key_from_config(config.as_ref()).as_deref(),
            Some("sk-secret")
        );
        let serialized = serde_json::to_string(&model_config(&config)).unwrap();
        assert!(!serialized.contains("sk-secret"), "{serialized}");

        let blank = Some(json!({"model": "gpt-test", "apiKey": "   "}));
        let key = glue::auth::api_key_from_config(blank.as_ref());
        assert_eq!(key, None);
        assert_eq!(glue::auth::bearer_header(key.as_deref()), None);
        assert_eq!(
            glue::auth::bearer_header(Some("sk-secret")).as_deref(),
            Some("Bearer sk-secret")
        );
    }

    #[test]
    fn tool_directive_reaches_the_provider_and_comes_back() {
        // The fake model calls [[greet {}]] when `greet` is offered.
        let mut parameters = std::collections::HashMap::new();
        parameters.insert(
            "who".into(),
            ToolParam { kind: "string".into(), description: "who".into(), required: true },
        );
        let greet = ToolDef {
            name: "greet".into(),
            description: "greet someone".into(),
            source: "return `hi ${args.who}`;".into(),
            parameters,
            requires_permission: false,
            timeout: None,
        };
        let (inner, events) = harness(vec![greet]);
        futures::executor::block_on(run_turn(&inner, "call [[greet {\"who\":\"world\"}]]")).unwrap();
        let events = events.lock().unwrap().clone();
        let seen = types(&events);
        assert!(seen.contains(&"tool_call".to_string()), "events: {seen:?}");
        assert!(seen.contains(&"tool_result".to_string()), "events: {seen:?}");
        // On host targets the bridge cannot reach a page, so the call comes
        // back as an error — but it traveled the whole path: model ->
        // ToolOperation -> PageTools -> bridge.
        let result = events.iter().find(|e| e["type"] == "tool_result").unwrap();
        assert_eq!(result["ok"], false);
        assert!(result["result"].as_str().unwrap().contains("browser"));
    }

    /// D-025: a finished turn's conversation serializes, loads back into
    /// a fresh agent (through `fix_conversation`), and the next turn sees
    /// the restored history.
    #[test]
    fn history_round_trips_into_a_fresh_agent() {
        let (inner, _events) = harness(Vec::new());
        let agent = Agent { inner };
        futures::executor::block_on(run_turn(&agent.inner, "the magic word is pineapple")).unwrap();
        let json = agent.history();
        assert!(json.contains("pineapple"), "history should hold the turn: {json}");

        let (inner2, events2) = harness(Vec::new());
        let agent2 = Agent { inner: inner2 };
        agent2.load_history_inner(&json).unwrap();
        futures::executor::block_on(run_turn(&agent2.inner, "and again?")).unwrap();
        let second = agent2.history();
        assert!(second.contains("pineapple"), "restored history must survive: {second}");
        assert!(second.contains("and again?"));
        let events = events2.lock().unwrap().clone();
        assert!(types(&events).contains(&"turn_done".to_string()));
    }

    #[test]
    fn history_rejects_garbage() {
        let (inner, _events) = harness(Vec::new());
        let agent = Agent { inner };
        assert!(agent.load_history_inner("not json").is_err());
        assert!(agent.load_history_inner("{\"nope\": 1}").is_err());
    }

    #[test]
    fn tool_names_validated() {
        let def = |name: &str| ToolDef {
            name: name.into(),
            description: String::new(),
            source: String::new(),
            parameters: Default::default(),
            requires_permission: false,
            timeout: None,
        };
        assert!(bridge::validate_tools(&[def("ok_name-1")]).is_ok());
        assert!(bridge::validate_tools(&[def("ok"), def("ok")]).is_err());
        assert!(bridge::validate_tools(&[def("bad name")]).is_err());
    }

    /// D-027: the terminal's path — `agent.shell` runs commands against
    /// the session VFS, and files persist across commands.
    #[test]
    fn shell_tool_runs_commands() {
        let (inner, _events) = harness(Vec::new());
        let agent = Agent { inner };
        let out = agent.shell_inner("echo hello from the shell").unwrap();
        assert_eq!(out, "hello from the shell\n");
        agent.shell_inner("write note.txt remember me").unwrap();
        assert_eq!(agent.shell_inner("cat note.txt").unwrap(), "remember me");
        let failing = agent.shell_inner("false").unwrap();
        assert!(failing.contains("[exit 1]"), "{failing}");
    }

    /// D-027: a host page tool named `shell` replaces the built-in one
    /// (oi-kit bails on duplicate tool names across providers, so the
    /// built-in must step aside rather than collide).
    #[test]
    fn host_shell_tool_wins_over_builtin() {
        let mut parameters = std::collections::HashMap::new();
        parameters.insert(
            "x".into(),
            ToolParam { kind: "string".into(), description: "x".into(), required: true },
        );
        let shell_def = ToolDef {
            name: "shell".into(),
            description: "host shell".into(),
            source: "return `host`;".into(),
            parameters,
            requires_permission: false,
            timeout: None,
        };
        let (inner, _events) = harness(vec![shell_def]);
        // Collecting tools across providers is where a duplicate would
        // bail; a completed turn proves the built-in stood down.
        futures::executor::block_on(run_turn(&inner, "anything")).unwrap();
    }

    /// D-028 correction: confirm-gated host tools go through agent-web's
    /// `Approvals` oneshot, not oi-kit's MCP-only tokio timer. Driven with
    /// no tokio runtime/time driver, so a future route through tokio time
    /// would panic here.
    #[test]
    fn confirm_gated_host_tool_uses_no_timer() {
        let mut parameters = std::collections::HashMap::new();
        parameters.insert(
            "x".into(),
            ToolParam { kind: "string".into(), description: "x".into(), required: true },
        );
        let gated = ToolDef {
            name: "gated".into(),
            description: "needs approval".into(),
            source: "return args.x;".into(),
            parameters,
            requires_permission: true,
            timeout: None,
        };
        let events = Arc::new(Mutex::new(Vec::new()));
        let approvals = Arc::new(Approvals::new());
        let collector = events.clone();
        let answerer = approvals.clone();
        let listener: Listener = Arc::new(move |event: serde_json::Value| {
            if event["type"] == "confirm" {
                if let Some(id) = event["id"].as_str() {
                    answerer.reply(id, true);
                }
            }
            collector.lock().unwrap().push(event);
        });
        let inner = harness_with_listener(vec![gated], approvals, listener);
        futures::executor::block_on(run_turn(&inner, "call [[gated {\"x\":\"ok\"}]]")).unwrap();

        let events = events.lock().unwrap().clone();
        let seen = types(&events);
        let confirm = events
            .iter()
            .find(|e| e["type"] == "confirm")
            .unwrap_or_else(|| panic!("no confirm event: {seen:?}"));
        assert_eq!(confirm["name"], "gated");
        let result = events
            .iter()
            .find(|e| e["type"] == "tool_result")
            .unwrap_or_else(|| panic!("no tool_result event: {seen:?}"));
        // Host builds have no page bridge: the call gets past the confirm
        // gate and fails at dispatch, proving the approval path completed.
        assert_eq!(result["ok"], false);
        assert!(result["result"].as_str().unwrap_or("").contains("browser"), "{result}");
        assert_eq!(seen.last().map(String::as_str), Some("turn_done"), "events: {seen:?}");
    }
}