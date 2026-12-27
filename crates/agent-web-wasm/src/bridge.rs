//! Host-page tool dispatch over the postMessage bridge (D-004/D-015).
//!
//! The iframe cannot touch the host page's DOM, so tools execute on the
//! page: the runtime posts `{kind:"tool:call", id, name, args}` to the
//! parent, and the page's bridge (the bookmarklet) runs the tool's
//! `source` and answers `{kind:"tool:result", id, ok, result}`.
//!
//! Tools that `requiresPermission` first raise a `confirm` event and wait
//! for `agent.reply(id, allow)` (D-010). Tools whose `hosts` globs do not
//! match the page are hidden from the model entirely (D-015).

use std::collections::HashMap;
use std::sync::atomic::AtomicU64;
#[cfg(target_arch = "wasm32")]
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use oi_kit_agent::operation::Emitter;
use oi_kit_agent::tool::ToolProvider;
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock, ErrorData, JsonObject, Tool};
use serde_json::{json, Map, Value};

use crate::glue::store::{Listener, Session};

/// One typed parameter of a tool (D-015). A simple subset on purpose;
/// the runtime composes the model-facing JSON Schema from these.
#[derive(serde::Deserialize, Clone)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolParam {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub required: bool,
}

/// A host-provided tool definition, as pure data (D-015 schema v1).
/// `source` is an async function body with `args` in scope; its awaited
/// completion value is the result.
#[derive(serde::Deserialize, Clone)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub source: String,
    #[serde(default)]
    pub parameters: HashMap<String, ToolParam>,
    /// Hostname globs (`*.atlassian.net`); empty = all hosts.
    #[serde(default)]
    pub hosts: Vec<String>,
    #[serde(default)]
    pub requires_permission: bool,
    /// Seconds; default 30 applied by the page bridge.
    #[serde(default)]
    pub timeout: Option<u64>,
}

/// Validate host tool definitions at start() (D-015): unique, sane names.
pub fn validate_tools(tools: &[ToolDef]) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    for t in tools {
        if t.name.is_empty() || !t.name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            return Err(format!("tool name invalid: {:?}", t.name));
        }
        if !seen.insert(t.name.as_str()) {
            return Err(format!("duplicate tool name: {}", t.name));
        }
    }
    Ok(())
}

/// Hostname glob match: `*` matches any run of characters
/// (`*.atlassian.net`, `app.github.io`, ...). Same semantics as the
/// bookmarklet's bridge-side check.
pub fn host_matches(patterns: &[String], hostname: &str) -> bool {
    patterns.is_empty() || patterns.iter().any(|p| glob_match(p, hostname))
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }
    if !text.starts_with(parts[0]) {
        return false;
    }
    let last = parts[parts.len() - 1];
    if !text.ends_with(last) || text.len() < parts[0].len() + last.len() {
        return false;
    }
    // Middle segments must appear in order, between the fixed ends.
    let mut idx = parts[0].len();
    let end = text.len() - last.len();
    for mid in &parts[1..parts.len() - 1] {
        let Some(found) = text[idx..end].find(mid) else { return false };
        idx += found + mid.len();
    }
    idx <= end
}

/// Pending `confirm` answers: `agent.reply(id, allow)` resolves the wait.
#[derive(Default)]
pub struct Approvals {
    pending: Mutex<HashMap<String, tokio::sync::oneshot::Sender<bool>>>,
}

impl Approvals {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a wait for `id` and return its receiver. If the turn is
    /// cancelled first, the sender drops and the receiver errors.
    pub fn wait(&self, id: &str) -> tokio::sync::oneshot::Receiver<bool> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.pending.lock().unwrap().insert(id.to_owned(), tx);
        rx
    }

    pub fn reply(&self, id: &str, allow: bool) {
        if let Some(tx) = self.pending.lock().unwrap().remove(id) {
            let _ = tx.send(allow);
        }
    }
}

/// Which peer answers the bridge: framed iframe → parent; popup
/// (CSP-blocked iframe fallback) → opener; standalone → none.
#[cfg(any(target_arch = "wasm32", test))]
#[derive(Debug, PartialEq, Eq)]
enum PeerTarget {
    Parent,
    Opener,
    Standalone,
}

/// Pure peer decision mirroring `peer()` in agent-web.js. `parent_is_self`
/// is the Object.is(window.parent, window) identity result (true for a
/// top-level window); `has_opener` is whether window.opener is non-null.
#[cfg(any(target_arch = "wasm32", test))]
fn select_peer(parent_is_self: bool, has_opener: bool) -> PeerTarget {
    if !parent_is_self {
        PeerTarget::Parent
    } else if has_opener {
        PeerTarget::Opener
    } else {
        PeerTarget::Standalone
    }
}

/// In-flight page tool calls: id -> the waiter for the page's answer.
pub struct Bridge {
    // Only the wasm32 dispatch path reads these; the host-target stub
    // never talks to a page.
    #[allow(dead_code)]
    pending: Mutex<HashMap<String, tokio::sync::oneshot::Sender<Result<String, String>>>>,
    #[allow(dead_code)]
    next_id: AtomicU64,
}

impl Bridge {
    pub fn new() -> Self {
        Self { pending: Mutex::new(HashMap::new()), next_id: AtomicU64::new(1) }
    }

    /// Ask the page to run `name` with `args`; resolves with the tool's
    /// completion value as a string.
    #[cfg(target_arch = "wasm32")]
    pub async fn call_tool(&self, name: &str, args: &JsonObject) -> Result<String, String> {
        use serde::Serialize;
        use wasm_bindgen::JsCast;
        let id = format!("tc-{}", self.next_id.fetch_add(1, Ordering::Relaxed));
        let message = json!({
            "source": "agent-web",
            "kind": "tool:call",
            "id": id,
            "name": name,
            "args": Value::Object(args.clone()),
        });
        // postMessage delivers structured-clone data: the bookmarklet
        // reads `.source`, `.kind`, etc. off `event.data`, so send plain
        // JS objects recursively (including nested args), never ES Maps
        // or a JSON string. json_compatible also emits null for missing.
        let payload = message
            .serialize(&serde_wasm_bindgen::Serializer::json_compatible())
            .map_err(|e| format!("tool:call serialization failed: {e}"))?;
        let window = web_sys::window().ok_or_else(|| "no window".to_string())?;
        // targetOrigin "*": the payload is tool args the page already owns,
        // and the page bridge checks OUR origin before answering. Tightening
        // this needs the deployment origin at runtime (P5).
        //
        // Peer selection mirrors agent-web.js: framed → parent; popup
        // (CSP-blocked iframe fallback) → opener; standalone → none.
        // `parent()` returns self for a top-level window, so compare
        // object identity (Object.is) to tell "framed" from "top-level":
        // same object means top-level, different means framed.
        let parent = window
            .parent()
            .map_err(|e| format!("no parent window: {e:?}"))?;
        let parent_is_self = parent
            .as_ref()
            .map(|w| js_sys::Object::is(w.as_ref(), window.as_ref()))
            .unwrap_or(true);
        let opener = if parent_is_self {
            // web-sys 0.3.107: opener() is a raw JsValue (null when there is
            // no opener), not Option<Window> — cast after the null check.
            let opener = window.opener().map_err(|e| format!("no opener window: {e:?}"))?;
            if opener.is_object() {
                Some(opener.unchecked_into::<web_sys::Window>())
            } else {
                None
            }
        } else {
            None
        };
        let target = match select_peer(parent_is_self, opener.is_some()) {
            PeerTarget::Parent => parent,
            PeerTarget::Opener => opener,
            PeerTarget::Standalone => None,
        }
        .ok_or_else(|| "no host page (standalone)".to_string())?;
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.pending.lock().unwrap().insert(id.clone(), tx);
        if let Err(e) = target.post_message(&payload, "*") {
            self.pending.lock().unwrap().remove(&id);
            return Err(format!("postMessage failed: {e:?}"));
        }
        rx.await.map_err(|_| "bridge lost the call".to_string())?
    }

    /// Host target (cargo check / tests): no page to talk to.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn call_tool(&self, name: &str, _args: &JsonObject) -> Result<String, String> {
        Err(format!("the page bridge is only available in the browser (tool: {name})"))
    }
}

/// Listen for the page's `tool:result` answers. Called once at start().
#[cfg(target_arch = "wasm32")]
pub fn install_listener(bridge: Arc<Bridge>) {
    use js_sys::Function;
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::JsCast;

    let Some(window) = web_sys::window() else { return };
    let closure = Closure::wrap(Box::new(move |event: web_sys::MessageEvent| {
        // Host replies are JS objects; ignore strings/other payloads safely.
        let raw = event.data();
        if !raw.is_object() {
            return;
        }
        let Ok(data) = serde_wasm_bindgen::from_value::<Value>(raw) else {
            return;
        };
        if !data.is_object() || data["source"] != "agent-web-page" || data["kind"] != "tool:result" {
            return;
        }
        let Some(id) = data["id"].as_str() else { return };
        let ok = data["ok"].as_bool().unwrap_or(false);
        let result = if ok {
            Ok(data["result"].as_str().unwrap_or("").to_owned())
        } else {
            Err(data["result"].as_str().unwrap_or("tool failed").to_owned())
        };
        if let Some(tx) = bridge.pending.lock().unwrap().remove(id) {
            let _ = tx.send(result);
        }
    }) as Box<dyn FnMut(web_sys::MessageEvent)>);
    let callback: &Function = closure.as_js_value().unchecked_ref();
    let _ = window.add_event_listener_with_callback("message", callback);
    closure.forget(); // lives for the page's lifetime; one listener per iframe
}

#[cfg(not(target_arch = "wasm32"))]
pub fn install_listener(_bridge: Arc<Bridge>) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_selection_matches_js_bridge() {
        // Framed iframe (parent differs from self): parent wins even if
        // an opener were present, matching agent-web.js `peer()`.
        assert_eq!(select_peer(false, false), PeerTarget::Parent);
        assert_eq!(select_peer(false, true), PeerTarget::Parent);
        // Popup fallback (parent is self, opener exists): opener.
        assert_eq!(select_peer(true, true), PeerTarget::Opener);
        // Standalone (parent is self, no opener): no host page.
        assert_eq!(select_peer(true, false), PeerTarget::Standalone);
    }
}

/// The host's tools behind oi-kit's `ToolProvider`: schemas composed from
/// the D-015 parameter map, execution routed to the page over the bridge,
/// permission gates via `confirm` events.
pub struct PageTools {
    defs: Vec<ToolDef>,
    page_hostname: Option<String>,
    bridge: Arc<Bridge>,
    approvals: Arc<Approvals>,
    emit: Listener,
}

impl PageTools {
    pub fn new(
        defs: Vec<ToolDef>,
        page_hostname: Option<String>,
        bridge: Arc<Bridge>,
        approvals: Arc<Approvals>,
        emit: Listener,
    ) -> Self {
        Self { defs, page_hostname, bridge, approvals, emit }
    }

    /// The model-facing JSON Schema for one tool definition.
    fn schema(def: &ToolDef) -> JsonObject {
        let mut properties = Map::new();
        let mut required = Vec::new();
        for (name, param) in &def.parameters {
            properties.insert(
                name.clone(),
                json!({"type": param.kind, "description": param.description}),
            );
            if param.required {
                required.push(name.clone());
            }
        }
        let schema = json!({"type": "object", "properties": properties, "required": required});
        serde_json::from_value(schema).expect("a composed tool schema is an object")
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl ToolProvider<Session> for PageTools {
    async fn tools(&self, _session: &Session) -> anyhow::Result<Vec<Tool>> {
        Ok(self
            .defs
            .iter()
            // Hosts the tool cannot run on are hidden from the model (D-015).
            .filter(|def| {
                match &self.page_hostname {
                    Some(hostname) => host_matches(&def.hosts, hostname),
                    // No page context (standalone): tools with host limits stay hidden.
                    None => def.hosts.is_empty(),
                }
            })
            .map(|def| Tool::new(def.name.clone(), def.description.clone(), Arc::new(Self::schema(def))))
            .collect())
    }

    async fn call(
        &self,
        _session: &Session,
        request_id: &str,
        call: CallToolRequestParams,
        _emit: &Emitter,
    ) -> Result<CallToolResult, ErrorData> {
        let Some(def) = self.defs.iter().find(|def| def.name == call.name) else {
            return Err(ErrorData::invalid_params(format!("no tool named {}", call.name), None));
        };
        let args = call.arguments.unwrap_or_default();
        for (name, param) in &def.parameters {
            if param.required && !args.contains_key(name) {
                return Err(ErrorData::invalid_params(format!("missing required parameter `{name}`"), None));
            }
        }

        (self.emit)(json!({
            "type": "tool_call",
            "id": request_id,
            "name": call.name,
            "args": Value::Object(args.clone()),
        }));

        if def.requires_permission {
            // Register the waiter before emitting `confirm` so a listener
            // that replies synchronously to the event is not lost.
            let decision = self.approvals.wait(request_id);
            (self.emit)(json!({
                "type": "confirm",
                "id": request_id,
                "name": call.name,
                "args": Value::Object(args.clone()),
                "prompt": format!("Allow `{}` to run on this page?", call.name),
            }));
            let allowed = decision.await.unwrap_or(false);
            if !allowed {
                return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                    "the user denied `{}`", call.name
                ))]));
            }
        }

        match self.bridge.call_tool(&call.name, &args).await {
            Ok(text) => {
                (self.emit)(json!({"type": "tool_result", "id": request_id, "ok": true, "result": text}));
                Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
            }
            Err(error) => {
                (self.emit)(json!({"type": "tool_result", "id": request_id, "ok": false, "result": error}));
                Ok(CallToolResult::error(vec![ContentBlock::text(error)]))
            }
        }
    }
}