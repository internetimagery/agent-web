// ---------------------------------------------------------------------------
// The `shell` tool (D-027): the first built-in tool. Mirrors PageTools'
// event emission (tool_call → run → tool_result) so the UI shows agent
// shell activity the same way as page tool activity. No confirm gate: the
// tool can only touch the in-browser VFS.
// ---------------------------------------------------------------------------

use std::sync::Arc;

use async_trait::async_trait;
use oi_kit_agent::operation::Emitter;
use oi_kit_agent::tool::ToolProvider;
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock, ErrorData, JsonObject, Tool};
use serde_json::{json, Value};

use super::session::ShellSession;
use crate::glue::store::{Listener, Session};

const SHELL_TOOL_DESCRIPTION: &str = "Run a command line in the agent's in-browser shell. \
The shell sees a small virtual filesystem (builtins: echo, pwd, cd, ls, cat, grep, mkdir, rm, \
write, true, false, source, help, run_js). `>`/`>>`/`<` redirection works over the VFS (e.g. \
`echo hey > file.txt`, `cat < file.txt`). `/tmp` is ephemeral scratch space: fast, roomy, \
and gone on reload — use it for intermediates; other paths persist across turns and \
sessions. `run_js` evaluates JavaScript on the host page (Unix-style: `-c '<code>'`, a \
script file, or stdin); every call asks the user first. `help` lists the builtins, and \
every builtin answers `--help`.";

pub struct ShellTools {
    shell: Arc<ShellSession>,
    emit: Listener,
}

impl ShellTools {
    pub fn new(shell: Arc<ShellSession>, emit: Listener) -> Self {
        Self { shell, emit }
    }

    fn schema() -> JsonObject {
        let schema = json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": "The shell command line to run.",
                },
            },
            "required": ["command"],
        });
        serde_json::from_value(schema).expect("a composed tool schema is an object")
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl ToolProvider<Session> for ShellTools {
    async fn tools(&self, _session: &Session) -> anyhow::Result<Vec<Tool>> {
        Ok(vec![Tool::new(
            "shell",
            SHELL_TOOL_DESCRIPTION.to_owned(),
            Arc::new(Self::schema()),
        )])
    }

    async fn call(
        &self,
        _session: &Session,
        request_id: &str,
        call: CallToolRequestParams,
        _emit: &Emitter,
    ) -> Result<CallToolResult, ErrorData> {
        let args = call.arguments.unwrap_or_default();
        let Some(command) = args.get("command").and_then(|v| v.as_str()) else {
            return Err(ErrorData::invalid_params("missing required parameter `command`", None));
        };

        (self.emit)(json!({
            "type": "tool_call",
            "id": request_id,
            "name": call.name,
            "args": Value::Object(args.clone()),
        }));

        // Awaited, not blocked on (D-035): on wasm this yields to the
        // browser event loop while the command runs, which is what lets a
        // `run_js` builtin's confirm dialog be answered mid-command.
        match self.shell.run(command).await {
            Ok(output) => {
                let text = output.format();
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
