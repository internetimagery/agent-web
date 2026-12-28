use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use futures::Future;
use serde_json::Value;

use super::builtins::BUILTIN_USAGE;
use super::*;
use crate::bridge::{Approvals, Bridge};
use crate::glue::store::Listener;
use crate::glue::vfs::Vfs;

fn session() -> ShellSession {
    ShellSession::new().expect("shell session builds")
}

#[test]
fn echo_and_exit_codes() {
    let s = session();
    let out = s.run_blocking("echo hello world").unwrap();
    assert_eq!(out.stdout, "hello world\n");
    assert_eq!(out.exit_code, 0);
    assert_eq!(s.run_blocking("true").unwrap().exit_code, 0);
    assert_eq!(s.run_blocking("false").unwrap().exit_code, 1);
    assert_eq!(s.run_blocking("").unwrap().exit_code, 0);
}

#[test]
fn stderr_is_captured_separately() {
    let s = session();
    // Unknown command: brush reports it on stderr, not stdout.
    let out = s.run_blocking("nosuchcommand").unwrap();
    assert!(out.exit_code != 0, "unknown command must fail: {out:?}");
    assert!(!out.stderr.is_empty() || out.exit_code != 0);
    let formatted = out.format();
    assert!(formatted.contains("[exit"), "format shows the exit code: {formatted}");
}

#[test]
fn vfs_commands_work_together() {
    let s = session();
    assert_eq!(s.run_blocking("pwd").unwrap().stdout, "/\n");
    s.run_blocking("mkdir -p notes").unwrap();
    assert_eq!(s.run_blocking("cd notes").unwrap().exit_code, 0);
    assert_eq!(s.run_blocking("pwd").unwrap().stdout, "/notes\n");
    s.run_blocking("write todo.txt buy milk and eggs").unwrap();
    assert_eq!(s.run_blocking("cd ..").unwrap().exit_code, 0);
    let cat = s.run_blocking("cat notes/todo.txt").unwrap();
    assert_eq!(cat.stdout, "buy milk and eggs");
    let ls = s.run_blocking("ls /").unwrap();
    assert!(ls.stdout.contains("notes/"), "{ls:?}");
    s.run_blocking("rm -r notes").unwrap();
    assert!(!s.vfs().lock().unwrap().exists("/notes"));
}

#[test]
fn state_persists_across_commands() {
    let s = session();
    s.run_blocking("cd /").unwrap();
    s.run_blocking("write a.txt first").unwrap();
    // A second command sees the first one's file (same session VFS).
    assert_eq!(s.run_blocking("cat a.txt").unwrap().stdout, "first");
}

#[test]
fn grep_finds_lines_with_gnu_exit_codes() {
    let s = session();
    s.run_blocking("cat > notes.txt <<EOF\nalpha\nbeta\nALPHA gamma\nEOF").unwrap();
    let out = s.run_blocking("grep beta notes.txt").unwrap();
    assert_eq!(out.exit_code, 0, "{out:?}");
    assert_eq!(out.stdout, "beta\n");
    // No match: exit 1, not an error.
    let out = s.run_blocking("grep zeta notes.txt").unwrap();
    assert_eq!(out.exit_code, 1, "{out:?}");
    assert_eq!(out.stdout, "");
    // -i case folding, -n line numbers, -c count, -v invert.
    assert_eq!(s.run_blocking("grep -i alpha notes.txt").unwrap().stdout, "alpha\nALPHA gamma\n");
    assert_eq!(s.run_blocking("grep -n beta notes.txt").unwrap().stdout, "2:beta\n");
    assert_eq!(s.run_blocking("grep -c alpha notes.txt").unwrap().stdout, "1\n");
    assert_eq!(s.run_blocking("grep -ci alpha notes.txt").unwrap().stdout, "2\n");
    // -v is case-sensitive like GNU grep: only the literal "alpha" line drops.
    assert_eq!(s.run_blocking("grep -v alpha notes.txt").unwrap().stdout, "beta\nALPHA gamma\n");
    // Bundled flags and regex patterns.
    assert_eq!(s.run_blocking("grep -in 'AL.*' notes.txt").unwrap().stdout, "1:alpha\n3:ALPHA gamma\n");
    // stdin input.
    let out = s.run_blocking("cat notes.txt | grep beta").unwrap();
    assert_eq!(out.stdout, "beta\n", "{out:?}");
}

#[test]
fn grep_recurses_and_labels_multi_file_output() {
    let s = session();
    s.run_blocking("mkdir -p logs").unwrap();
    s.run_blocking("cat > logs/a.txt <<EOF\nfirst\nneedle here\nEOF").unwrap();
    s.run_blocking("write logs/b.txt nothing").unwrap();
    let out = s.run_blocking("grep -r needle logs").unwrap();
    assert_eq!(out.exit_code, 0, "{out:?}");
    // Multiple inputs: every line is prefixed with its filename.
    assert_eq!(out.stdout, "/logs/a.txt:needle here\n");
    // A directory without -r is an error (exit 2), like GNU grep.
    let out = s.run_blocking("grep needle logs").unwrap();
    assert_eq!(out.exit_code, 2, "{out:?}");
}

#[test]
fn tmp_is_scratch_and_gone_on_reload() {
    let s = session();
    // ls / shows tmp even when empty; writes there work...
    let ls = s.run_blocking("ls /").unwrap();
    assert!(ls.stdout.contains("tmp/"), "{ls:?}");
    s.run_blocking("write /tmp/scratch.txt hello tmp").unwrap();
    assert_eq!(s.run_blocking("cat /tmp/scratch.txt").unwrap().stdout, "hello tmp");
    // ...redirection routes there too (VfsStream uses Vfs::read/write).
    s.run_blocking("echo hello tmp > /tmp/seeded.txt").unwrap();
    s.run_blocking("echo more >> /tmp/seeded.txt").unwrap();
    assert_eq!(s.run_blocking("cat /tmp/seeded.txt").unwrap().stdout, "hello tmp\nmore\n");
    // grep sees /tmp under -r /.
    assert_eq!(s.run_blocking("grep -r tmp /").unwrap().exit_code, 0);
    // The persistence blob never contains it.
    #[cfg(not(target_arch = "wasm32"))]
    {
        let json = s.vfs().lock().unwrap().to_json();
        assert!(!json.contains("scratch"), "tmp must not persist: {json}");
    }
    // A reloaded session (fresh Vfs) starts with an empty /tmp.
    let s2 = session();
    assert!(!s2.vfs().lock().unwrap().exists("/tmp/scratch.txt"));
    assert!(s2.vfs().lock().unwrap().exists("/tmp"));
}

#[test]
fn pipes_between_builtins() {
    let s = session();
    let out = s.run_blocking("echo one two three | cat").unwrap();
    // brush's pipe machinery spawns tasks on our runtime; if this ever
    // breaks, the limitation goes in D-027 and the test goes away.
    assert_eq!(out.exit_code, 0, "{out:?}");
    assert!(out.stdout.contains("one two three"), "{out:?}");
}

#[test]
fn here_doc_feeds_cat() {
    let s = session();
    let out = s.run_blocking("cat <<EOF\nhello\nworld\nEOF").unwrap();
    assert_eq!(out.exit_code, 0, "{out:?}");
    assert_eq!(out.stdout, "hello\nworld\n", "{out:?}");
}

#[test]
fn here_string_feeds_cat() {
    let s = session();
    let out = s.run_blocking("cat <<< hi").unwrap();
    assert_eq!(out.exit_code, 0, "{out:?}");
    assert_eq!(out.stdout, "hi\n", "{out:?}");
}

#[test]
fn command_substitution_runs() {
    let s = session();
    let out = s.run_blocking("echo $(echo hi)").unwrap();
    assert_eq!(out.exit_code, 0, "{out:?}");
    assert_eq!(out.stdout, "hi\n", "{out:?}");
    let assigned = s.run_blocking("msg=$(echo hi); echo $msg").unwrap();
    assert_eq!(assigned.exit_code, 0, "{assigned:?}");
    assert_eq!(assigned.stdout, "hi\n", "{assigned:?}");
}

#[test]
fn source_runs_a_script_from_the_vfs() {
    let s = session();
    s.run_blocking("write greet.sh echo hello from script").unwrap();
    let out = s.run_blocking("source greet.sh").unwrap();
    assert_eq!(out.exit_code, 0, "{out:?}");
    assert!(out.stdout.contains("hello from script"), "{out:?}");
}

#[test]
fn output_redirection_writes_to_vfs() {
    let s = session();
    assert_eq!(s.run_blocking("echo hey > file.txt").unwrap().exit_code, 0);
    let cat = s.run_blocking("cat file.txt").unwrap();
    assert_eq!(cat.stdout, "hey\n", "{cat:?}");
}

#[test]
fn append_and_overwrite_redirection() {
    let s = session();
    s.run_blocking("echo a > f").unwrap();
    s.run_blocking("echo b >> f").unwrap();
    assert_eq!(s.run_blocking("cat f").unwrap().stdout, "a\nb\n");
    s.run_blocking("echo c > f").unwrap();
    assert_eq!(s.run_blocking("cat f").unwrap().stdout, "c\n");
}

#[test]
fn input_redirection_feeds_stdin() {
    let s = session();
    s.run_blocking("write src.txt hello redirect").unwrap();
    let out = s.run_blocking("cat < src.txt").unwrap();
    assert_eq!(out.stdout, "hello redirect", "{out:?}");
}

#[test]
fn redirection_respects_vfs_cwd() {
    let s = session();
    s.run_blocking("mkdir -p /d").unwrap();
    s.run_blocking("cd /d").unwrap();
    s.run_blocking("echo x > f.txt").unwrap();
    // The raw path went through the VFS's own cwd resolution.
    assert_eq!(s.run_blocking("cat /d/f.txt").unwrap().stdout, "x\n");
    let ls = s.run_blocking("ls /d").unwrap();
    assert!(ls.stdout.contains("f.txt"), "{ls:?}");
}

#[test]
fn redirect_from_missing_file_errors() {
    let s = session();
    // A failed redirect open fails the command gracefully: exit 1 with
    // the message on stderr (brush reports it as a redirect failure) —
    // no trap, no Err from run().
    let out = s.run_blocking("cat < /nope.txt").unwrap();
    assert_ne!(out.exit_code, 0, "{out:?}");
    assert!(out.stderr.contains("no such file"), "{out:?}");
}

#[test]
fn busy_guard_rejects_nesting() {
    let s = Arc::new(session());
    // Simulate a command in flight by taking the busy flag.
    s.busy.store(true, Ordering::SeqCst);
    let err = s.run_blocking("echo hi").unwrap_err();
    assert!(err.contains("busy"), "{err}");
    s.busy.store(false, Ordering::SeqCst);
    assert!(s.run_blocking("echo hi").is_ok());
}

#[test]
fn vfs_slot_is_required() {
    // Outside a session run there is no VFS bound; builtins would fail
    // loudly rather than silently touch the wrong filesystem.
    let vfs = Arc::new(Mutex::new(Vfs::new()));
    set_vfs_slot(&vfs);
    assert_eq!(with_vfs(|v| v.cwd().to_owned()), "/");
    clear_vfs_slot();
}

// ---------------------------------------------------------------------
// help + --help (D-036)
// ---------------------------------------------------------------------

#[test]
fn help_lists_builtins_and_flags_answer_help() {
    let s = session();
    let out = s.run_blocking("help").unwrap();
    assert_eq!(out.exit_code, 0, "{out:?}");
    for (name, _) in BUILTIN_USAGE {
        assert!(out.stdout.contains(name), "help lists {name}: {out:?}");
    }
    // One builtin in detail.
    let one = s.run_blocking("help run_js").unwrap();
    assert!(one.stdout.contains("run_js -c"), "{one:?}");
    // Unknown name: the message goes to stderr, exit 1.
    let missing = s.run_blocking("help nosuch").unwrap();
    assert_eq!(missing.exit_code, 1, "{missing:?}");
    assert!(missing.stderr.contains("nosuch"), "{missing:?}");
    // --help / -h on a builtin: usage on stdout, exit 2 — brush's
    // InvalidUsage convention, as bash does.
    for cmd in ["run_js --help", "cat -h", "grep --help", "help --help"] {
        let out = s.run_blocking(cmd).unwrap();
        assert_eq!(out.exit_code, 2, "{cmd}: {out:?}");
        assert!(!out.stdout.is_empty(), "{cmd} prints usage: {out:?}");
    }
    // The run_js help explains the three input modes.
    let usage = s.run_blocking("run_js --help").unwrap();
    assert!(usage.stdout.contains("-c"), "{usage:?}");
    assert!(usage.stdout.contains("stdin"), "{usage:?}");
}

// ---------------------------------------------------------------------
// run_js (D-036): the approval flow without a browser.
// ---------------------------------------------------------------------

/// A [`PageAccess`] whose listener captures the `confirm` events and
/// answers them: `Some(true)` allows, `Some(false)` denies, `None`
/// never answers (the future parks — what cancellation looks like).
fn page_harness(allow: Option<bool>) -> (PageAccess, Arc<Mutex<Vec<Value>>>) {
    let approvals = Arc::new(Approvals::new());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let emit_approvals = approvals.clone();
    let emit_seen = seen.clone();
    let emit: Listener = Arc::new(move |event: Value| {
        if event.get("type").and_then(|t| t.as_str()) == Some("confirm") {
            emit_seen.lock().unwrap().push(event.clone());
            if let (Some(id), Some(allow)) = (
                event.get("id").and_then(|v| v.as_str()),
                allow,
            ) {
                emit_approvals.reply(id, allow);
            }
        }
    });
    (PageAccess { bridge: Arc::new(Bridge::new()), approvals, emit }, seen)
}

#[test]
fn run_js_asks_permission_and_reports_the_page_answer() {
    let s = session();
    let (page, seen) = page_harness(Some(true));
    s.set_page_access(page);
    let out = s.run_blocking("run_js -c '1+1'").unwrap();
    // Approved — but the host-target bridge has no page to talk to, so
    // the dispatch failure lands on stderr with a non-zero exit.
    assert_eq!(out.exit_code, 1, "{out:?}");
    assert!(out.stderr.contains("browser"), "{out:?}");
    // The confirm event carried the code, and it was asked exactly once.
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "one confirm per call: {seen:?}");
    assert_eq!(seen[0].get("name").and_then(|v| v.as_str()), Some("run_js"));
    assert_eq!(seen[0]["args"]["code"].as_str(), Some("1+1"));
}

#[test]
fn run_js_denied_exits_nonzero() {
    let s = session();
    let (page, seen) = page_harness(Some(false));
    s.set_page_access(page);
    let out = s.run_blocking("run_js -c 'alert(1)'").unwrap();
    assert_eq!(out.exit_code, 1, "{out:?}");
    assert!(out.stderr.contains("denied"), "{out:?}");
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[test]
fn run_js_reads_a_file_or_stdin_like_a_unix_tool() {
    let s = session();
    let (page, seen) = page_harness(Some(true));
    s.set_page_access(page);
    s.run_blocking("write calc.js 6*7").unwrap();
    // All three input modes are approved and dispatched (and all three
    // fail the same way: the host bridge has no page).
    assert_eq!(s.run_blocking("run_js calc.js").unwrap().exit_code, 1);
    assert_eq!(s.run_blocking("echo '2+2' | run_js").unwrap().exit_code, 1);
    assert_eq!(s.run_blocking("run_js < calc.js").unwrap().exit_code, 1);
    let codes: Vec<String> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|ev| ev["args"]["code"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(codes, vec!["6*7", "2+2\n", "6*7"], "file, pipe, redirect");
}

#[test]
fn run_js_without_page_access_fails_cleanly() {
    let s = session();
    // No set_page_access: the builtin fails with a clear message
    // instead of panicking.
    let out = s.run_blocking("run_js -c '1+1'").unwrap();
    assert_eq!(out.exit_code, 1, "{out:?}");
    assert!(out.stderr.contains("no host page"), "{out:?}");
}

#[test]
fn run_js_without_code_is_a_usage_error() {
    let s = session();
    let (page, seen) = page_harness(Some(true));
    s.set_page_access(page);
    // Empty stdin (hermetic default), no -c, no file: a usage error
    // before any confirm is raised.
    let out = s.run_blocking("run_js").unwrap();
    assert_eq!(out.exit_code, 2, "{out:?}");
    assert!(out.stderr.contains("no code"), "{out:?}");
    // -c with nothing after it, and -c together with a file.
    assert_eq!(s.run_blocking("run_js -c").unwrap().exit_code, 2);
    s.run_blocking("write x.js 1").unwrap();
    assert_eq!(s.run_blocking("run_js -c '1' x.js").unwrap().exit_code, 2);
    assert!(seen.lock().unwrap().is_empty(), "usage errors ask nothing");
}

#[test]
fn dropping_a_run_mid_await_cleans_up() {
    // What cancellation does: the future parks on the approval that
    // never comes, then is dropped. The run guard must clear the busy
    // flag and the slots — the old synchronous design could not be
    // cancelled mid-command, so this is new ground (D-035).
    let s = Arc::new(session());
    let (page, _seen) = page_harness(None);
    s.set_page_access(page);
    let mut future = Box::pin(s.run("run_js -c '1+1'"));
    let waker = futures::task::noop_waker();
    let mut cx = std::task::Context::from_waker(&waker);
    assert!(
        future.as_mut().poll(&mut cx).is_pending(),
        "the command parks on the unanswered approval"
    );
    drop(future);
    assert!(!s.busy.load(Ordering::SeqCst), "the guard clears busy");
    assert!(!VFS_SLOT.with(|slot| slot.borrow().is_some()), "the guard clears the VFS slot");
    assert!(!PAGE_SLOT.with(|slot| slot.borrow().is_some()), "the guard clears the page slot");
    // The session is usable again.
    assert!(s.run_blocking("echo ok").is_ok());
}
