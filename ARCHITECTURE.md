# agent-web Architecture

High-level design walkthrough with ASCII diagrams.

## 1. The Big Picture

```
┌─────────────────────────────────────────────────────────────────┐
│ Host Page (any website)                                         │
│                                                                 │
│  ┌───────────────────────────────────────────────────────────┐  │
│  │ Bookmarklet (injected JS)                                 │  │
│  │  - Creates iframe                                         │  │
│  │  - Installs postMessage listener                          │  │
│  │  - Runs page tools (run_js, web_fetch, ...)               │  │
│  └───────────────────────────────────────────────────────────┘  │
│                           │                                     │
│                           │ postMessage bridge                  │
│                           │ (D-004)                             │
│                           ▼                                     │
│  ┌───────────────────────────────────────────────────────────┐  │
│  │ Same-origin iframe (HOST/app.html)                         │  │
│  │                                                           │  │
│  │  ┌─────────────────────────────────────────────────────┐  │  │
│  │  │ agent-web.wasm                                     │  │  │
│  │  │  - Agent loop (oi-kit)                             │  │  │
│  │  │  - Shell + VFS (brush-core)                        │  │  │
│  │  │  - Event emitter → postMessage → host              │  │  │
│  │  └─────────────────────────────────────────────────────┘  │  │
│  │                                                           │  │
│  │  ┌─────────────────────────────────────────────────────┐  │  │
│  │  │ UI (static/agent-web.js)                           │  │  │
│  │  │  - Conversation display                            │  │  │
│  │  │  - Terminal pane (broker.shell)                    │  │  │
│  │  │  - Settings, approvals dialog                      │  │  │
│  │  └─────────────────────────────────────────────────────┘  │  │
│  └───────────────────────────────────────────────────────────┘  │
└─────────────────────────────────────────────────────────────────┘
```

**Key insight**: The iframe is same-origin (served from our host), so its `localStorage` is shared across every site. The host page never sees our code; we never touch its DOM except through the bridge.

## 2. Event-Loop Shell (D-035)

The shell is **event-loop driven**, not blocked-on. This is what makes `run_js` approvals possible:

```
User types: run_js -c 'alert(1)'
           │
           ▼
┌──────────────────────────────────────────────────────────────┐
│ ShellSession::run(command) → async fn                        │
│                                                              │
│  1. Busy flag check (rejects nesting)                        │
│  2. RunGuard created (Drop clears busy + slots)              │
│  3. VFS_SLOT + PAGE_SLOT bound to thread-locals              │
│  4. brush::run_string(command).await                         │
│     │                                                        │
│     └─→ Builtin::execute (run_js)                            │
│         │                                                    │
│         ├─→ Gather code: -c / file / stdin                   │
│         ├─→ Emit confirm event ──────────────────┐           │
│         │                                        │           │
│         │  ┌─────────────────────────────────────┘           │
│         │  │ User sees dialog: "Allow run_js?"               │
│         │  │ Clicks "Allow"                                  │
│         │  │                                                 │
│         │  ▼                                                 │
│         │ agent.reply(id, true)                              │
│         │  │                                                 │
│         │  └─→ Approvals::reply(id, true)                    │
│         │      │                                             │
│         │      └─→ oneshot::Sender.send(true)                │
│         │          │                                         │
│         └──────────┘                                         │
│              │                                               │
│              ▼                                               │
│         decision.await → Ok(true)                            │
│              │                                               │
│              ▼                                               │
│         Bridge::call_tool("run_js", {code})                  │
│              │                                               │
│              └─→ postMessage to host page                    │
│                  │                                           │
│                  └─→ Host runs: await (0, eval)(args.code)   │
│                      │                                       │
│                      └─→ postMessage back: {result}          │
│                          │                                   │
│                          ▼                                   │
│         Write result to stdout / stderr                      │
│         Return ExecutionResult::new(0)                       │
│                                                              │
│  5. RunGuard::drop (cleanup)                                 │
│     - save_vfs()                                             │
│     - clear_vfs_slot()                                       │
│     - clear_page_slot()                                      │
│     - busy = false                                           │
└──────────────────────────────────────────────────────────────┘
```

**Why this matters**: The old synchronous `block_on` design would **park the thread** waiting for the user's click. On wasm, that means the browser event loop never runs → the click never arrives → deadlock. The event-loop design **yields** at every `.await`, so the browser can process the click while the future is parked.

## 3. Task Spawning (wasm vs native)

brush-core spawns tasks for pipelines, command substitution, and subshells. Where those tasks run depends on the platform:

```
┌─────────────────────────────────────────────────────────────┐
│ Native (tests, cargo check)                                 │
│                                                             │
│  ShellSession::run_blocking(cmd)                            │
│    │                                                        │
│    └─→ rt.block_on(run(cmd))                                │
│        │                                                    │
│        └─→ brush spawns pipeline stage                      │
│            │                                                │
│            └─→ SessionTaskSpawner::spawn(future)            │
│                │                                            │
│                └─→ tokio::spawn(future)                     │
│                    (runs on rt's worker thread)             │
└─────────────────────────────────────────────────────────────┘

┌─────────────────────────────────────────────────────────────┐
│ Wasm (production)                                           │
│                                                             │
│  Agent::shell(cmd) → Promise                                │
│    │                                                        │
│    └─→ spawn_local(async { run(cmd).await })                │
│        │                                                    │
│        └─→ brush spawns pipeline stage                      │
│            │                                                │
│            └─→ SessionTaskSpawner::spawn(future)            │
│                │                                            │
│                ├─→ wasm_bindgen_futures::spawn_local(fut)   │
│                │   (browser event loop drives it)           │
│                │                                            │
│                └─→ oneshot::channel() bridges result back   │
│                    (TaskHandle::from_future(rx.await))      │
└─────────────────────────────────────────────────────────────┘
```

**Why two spawners**: On wasm, there's no tokio runtime to hand tasks to. `spawn_local` gives them to the browser's event loop; a oneshot channel bridges the result back (the receiver is `Send + Sync`, which `TaskHandle::from_future` requires). On native, `tokio::spawn` inside `block_on`'s context just works.

## 4. Thread-Local Slots: VFS + Page Access

brush's builtins can't hold state (the `BuiltinStates` registry is private, `Registration::of` is const). The seam: **thread-local slots**, bound for the duration of a command.

```
ShellSession::run(cmd)
  │
  ├─→ set_vfs_slot(&self.vfs)
  │   (Arc<Mutex<Vfs>> → thread-local)
  │
  ├─→ set_page_slot(&self.page)  [if bound]
  │   (PageAccess { bridge, approvals, emit } → thread-local)
  │
  └─→ brush runs command
      │
      ├─→ Builtin::execute
      │   │
      │   └─→ with_vfs(|vfs| vfs.read("file.txt"))
      │       │
      │       └─→ VFS_SLOT.with(|slot| slot.borrow().clone())
      │
      └─→ RunJs::execute
          │
          └─→ PAGE_SLOT.with(|slot| slot.borrow().clone())
              │
              └─→ page.approvals.wait(id)
              │   page.emit(confirm event)
              │   decision.await
              │   page.bridge.call_tool("run_js", args)
              │
              └─→ (all through the bound PageAccess)

RunGuard::drop
  ├─→ save_vfs()
  ├─→ clear_vfs_slot()
  ├─→ clear_page_slot()
  └─→ busy = false
```

**Why thread-locals**: One shell per thread is the design. The busy flag prevents nesting. The guard's `Drop` ensures cleanup happens even if the future is cancelled mid-command (which the old synchronous design couldn't experience).

## 5. The `run_js` Builtin (D-036)

Unix-style semantics, per-call approval:

```
run_js [-c <code>] [file]
run_js < file
echo 'code' | run_js

┌────────────────────────────────────────────────────────────┐
│ ParseArgs::parse                                           │
│  - --help / -h → UsageError::help(usage text) → exit 2    │
│  - -c <code>   → code snippet                             │
│  - <file>      → read from VFS                            │
│  - (none)      → read stdin                               │
└────────────────────────────────────────────────────────────┘
         │
         ▼
┌────────────────────────────────────────────────────────────┐
│ Builtin::execute                                           │
│  1. Gather code (snippet / file / stdin)                   │
│  2. Check PAGE_SLOT (fail cleanly if absent)               │
│  3. Emit confirm event (name: "run_js", args: {code})      │
│  4. Await approval (Approvals::wait → oneshot)             │
│  5. If denied → stderr + exit 1                            │
│  6. Bridge::call_tool("run_js", {code})                    │
│  7. Write result to stdout / stderr                        │
│  8. Return exit code                                       │
└────────────────────────────────────────────────────────────┘
         │
         ▼
┌────────────────────────────────────────────────────────────┐
│ Host page (bookmarklet)                                    │
│  - Receives postMessage: {kind: "tool:call", name, args}  │
│  - Looks up tool "run_js" in DEFAULT_TOOLS                 │
│  - Runs: return await (0, eval)(args.code)                 │
│  - Posts back: {kind: "tool:result", ok, result}           │
└────────────────────────────────────────────────────────────┘
```

**Approval flow**: The confirm event goes through the same `Approvals` map as page tools (D-034: per-call, nothing remembered). The user sees the same trust dialog, with the tool's description from the bookmarklet's `DEFAULT_TOOLS`.

## 6. Help System

One usage table drives three surfaces:

```
┌────────────────────────────────────────────────────────────┐
│ BUILTIN_USAGE: &[(&str, &str)]                             │
│  (name, usage text)                                        │
│                                                            │
│  Used by:                                                  │
│   1. ParseArgs::content() → shell's help system            │
│   2. `help` builtin → lists all / shows one                │
│   3. `--help` / `-h` → UsageError::help(text) → exit 2     │
└────────────────────────────────────────────────────────────┘
         │
         ├─→ help
         │   └─→ "builtins (run `help <name>` for details):"
         │       "  cat [path...] — print files..."
         │       "  grep [-i -n...] — search..."
         │       ...
         │
         ├─→ help run_js
         │   └─→ "run_js — evaluate JavaScript on the host page"
         │       "run_js -c '<code>'   evaluate a code snippet"
         │       "run_js <file>        evaluate a script file"
         │       ...
         │
         └─→ run_js --help
             └─→ (same text, but via UsageError::help)
                 stdout, exit 2 (brush's InvalidUsage convention)
```

**Why one table**: The three surfaces can never drift apart. brush's `invoke()` already handles the `UsageError::help` → stdout + exit 2 path; we just feed it the text.

## 7. Persistence Model

```
┌────────────────────────────────────────────────────────────┐
│ VFS (virtual filesystem)                                   │
│                                                            │
│  Persistent paths:                                         │
│   /notes.txt, /skills/*.md, /anything-else                 │
│   → Saved to localStorage on every command (RunGuard::drop)│
│   → Loaded on ShellSession::new()                          │
│                                                            │
│  Ephemeral paths:                                          │
│   /tmp/*                                                   │
│   → Never persisted (D-033)                                │
│   → Gone on reload                                         │
│   → Fast scratch space for intermediates                   │
└────────────────────────────────────────────────────────────┘
         │
         ├─→ write notes.txt "hello"
         │   └─→ Vfs::write("/notes.txt", "hello")
         │       └─→ (on guard drop) save_vfs() → localStorage
         │
         ├─→ echo scratch > /tmp/a.txt
         │   └─→ Vfs::write("/tmp/a.txt", "scratch\n")
         │       └─→ (on guard drop) save_vfs() → skips /tmp/*
         │
         └─→ Reload page
             └─→ ShellSession::new()
                 └─→ load_vfs() → localStorage (no /tmp/*)
```

**Why /tmp is ephemeral**: It's scratch space. The agent uses it for intermediates (`grep` output, staged text). Persisting it would bloat localStorage and confuse the "workspace" mental model. D-033: `/tmp` is like `/tmp` on Unix — gone on reboot.

## 8. The Approval Dialog (D-034)

Per-call, nothing remembered:

```
User: "run run_js -c 'alert(1)'"
      │
      ▼
Agent calls shell tool
      │
      ▼
Shell runs: run_js -c 'alert(1)'
      │
      ▼
run_js builtin emits: {type: "confirm", id: "runjs-1", name: "run_js", args: {code: "alert(1)"}}
      │
      ▼
UI shows dialog:
  ┌────────────────────────────────────────┐
  │ Allow run_js to run JavaScript?        │
  │                                        │
  │ "Run arbitrary JavaScript on the page  │
  │  and return its result."               │
  │                                        │
  │ [Allow]  [Deny]                        │
  └────────────────────────────────────────┘
      │
      ├─→ User clicks "Allow"
      │   └─→ agent.reply("runjs-1", true)
      │       └─→ Approvals::reply → oneshot.send(true)
      │           └─→ decision.await → Ok(true)
      │               └─→ Dispatch to page
      │
      └─→ User clicks "Deny"
          └─→ agent.reply("runjs-1", false)
              └─→ Approvals::reply → oneshot.send(false)
                  └─→ decision.await → Ok(false)
                      └─→ stderr: "denied", exit 1
```

**Why per-call**: D-034 peeled back the old "remember this tool" model. Every call asks. This is simpler, safer, and matches the user's mental model ("I'm allowing this one action, not granting permanent power").

## 9. Terminal Pane

The human sees the same shell the agent uses:

```
┌────────────────────────────────────────────────────────────┐
│ app.html terminal pane                                     │
│                                                            │
│  User types: ls /tmp                                       │
│      │                                                     │
│      └─→ broker.shell("ls /tmp")                           │
│          │                                                 │
│          └─→ agent.shell("ls /tmp") → Promise<string>      │
│              │                                             │
│              └─→ ShellSession::run("ls /tmp").await         │
│                  │                                         │
│                  └─→ (same shell, same VFS, same slots)    │
│                      │                                     │
│                      └─→ Output: "scratch.txt  (42 bytes)" │
│                          │                                 │
│                          └─→ Promise resolves              │
│                              │                             │
│                              └─→ Terminal displays output  │
└────────────────────────────────────────────────────────────┘
```

**Why a Promise**: The shell is event-loop driven (D-035). A command might wait on the user (the `run_js` approval dialog). Returning a `Promise` lets the terminal await without blocking the UI thread.

## 10. Summary: What Changed

**Before** (D-027/D-028):
- Synchronous `block_on` shell
- No `run_js` builtin
- No `--help` / `help` builtin
- Thread parked while waiting for user approval (deadlock on wasm)

**After** (D-035/D-036):
- Event-loop driven shell (async `run`, `RunGuard` cleanup)
- `run_js` builtin with per-call approval, Unix-style args
- `help` builtin + `--help` for every builtin (one usage table)
- Cfg-gated task spawner (wasm: `spawn_local` + oneshot; native: `tokio::spawn`)
- Cancellation-safe (future dropped mid-await → guard cleans up)

**The payoff**: The shell can now interact with the user (approvals) without deadlocking, and the `run_js` builtin bridges the gap between "shell commands" and "page actions" with a clear trust model.
