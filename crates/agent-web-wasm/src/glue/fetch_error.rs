//! Concise user-facing text for browser `fetch` rejections.
//!
//! Pure and host-testable: `openai_provider` extracts the JS Error's
//! `name`/`message` (or a plain-string rejection) and passes them here,
//! so wasm stack traces and `JsValue` debug output never leak into the
//! conversation or events.

const MAX_DETAIL_CHARS: usize = 200;

/// Format a rejected `fetch` concisely from the JS Error's `name` and
/// `message` (or a plain-string `fallback`). Includes base URL / CORS
/// guidance; never stacks, request headers, or key material.
pub fn format_fetch_error(
    name: Option<&str>,
    message: Option<&str>,
    fallback: Option<&str>,
) -> String {
    let detail = match (clean(name), clean(message)) {
        (Some(name), Some(message)) if name == message => name,
        (Some(name), Some(message)) => format!("{name}: {message}"),
        (Some(name), None) => name,
        (None, Some(message)) => message,
        (None, None) => clean(fallback).unwrap_or_else(|| "unknown error".to_owned()),
    };
    format!(
        "fetch failed: {detail}. Check the base URL and that the provider allows CORS from this page."
    )
}

/// Trim, keep only the first line (no stack frames), and cap length.
fn clean(value: Option<&str>) -> Option<String> {
    let first = value?.trim().lines().next()?.trim();
    if first.is_empty() {
        return None;
    }
    let truncated = first.chars().count() > MAX_DETAIL_CHARS;
    let mut out: String = first.chars().take(MAX_DETAIL_CHARS).collect();
    if truncated {
        out.push_str("...");
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GUIDANCE: &str =
        "Check the base URL and that the provider allows CORS from this page.";

    #[test]
    fn formats_js_error_name_and_message_concisely() {
        let text = format_fetch_error(Some("TypeError"), Some("Failed to fetch"), None);
        assert_eq!(
            text,
            format!("fetch failed: TypeError: Failed to fetch. {GUIDANCE}")
        );
        assert!(!text.contains("wasm-function"));
    }

    #[test]
    fn dedupes_identical_name_and_message() {
        let text = format_fetch_error(Some("NetworkError"), Some("NetworkError"), None);
        assert_eq!(text, format!("fetch failed: NetworkError. {GUIDANCE}"));
    }

    #[test]
    fn handles_partial_or_missing_fields() {
        assert_eq!(
            format_fetch_error(Some("TypeError"), None, None),
            format!("fetch failed: TypeError. {GUIDANCE}")
        );
        assert_eq!(
            format_fetch_error(None, Some("Failed to fetch"), None),
            format!("fetch failed: Failed to fetch. {GUIDANCE}")
        );
        assert_eq!(
            format_fetch_error(None, None, Some("plain string rejection")),
            format!("fetch failed: plain string rejection. {GUIDANCE}")
        );
        assert_eq!(
            format_fetch_error(None, None, Some("   ")),
            format!("fetch failed: unknown error. {GUIDANCE}")
        );
    }

    #[test]
    fn first_line_only_and_length_capped() {
        let long = format!(
            "Failed to fetch\n at _wbgfetch (agent_web_wasm_bg.wasm:1)\n{}",
            "x".repeat(500)
        );
        let text = format_fetch_error(Some("TypeError"), Some(&long), None);
        assert!(text.contains("TypeError: Failed to fetch."));
        assert!(!text.contains("wasm"), "{text}");
        assert!(!text.contains("x".repeat(300).as_str()), "{text}");

        let huge = "y".repeat(500);
        let capped = format_fetch_error(Some(&huge), None, None);
        assert!(capped.contains(&format!("{}...", "y".repeat(MAX_DETAIL_CHARS))));
        assert!(!capped.contains(&"y".repeat(MAX_DETAIL_CHARS + 1)));
    }
}
