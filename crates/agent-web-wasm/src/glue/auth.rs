//! Optional provider API key parsing and Authorization header formatting.
//!
//! Pure and host-testable: the wasm provider is the only caller that puts
//! the header on a request, but the present/blank rules live here so host
//! tests cover them without a browser or network. The key is never logged,
//! emitted, or stored in conversation/model configuration.

use serde_json::Value;

pub const AUTHORIZATION_HEADER: &str = "Authorization";

/// Trim a configured key; blank or whitespace-only means "no Authorization
/// header".
pub fn normalize_api_key(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|key| !key.is_empty())
        .map(str::to_owned)
}

/// Read optional `config.apiKey` from the host's config bag.
pub fn api_key_from_config(config: Option<&Value>) -> Option<String> {
    normalize_api_key(
        config
            .and_then(|config| config.get("apiKey"))
            .and_then(Value::as_str),
    )
}

/// The `Authorization` header value for a non-empty key.
pub fn bearer_header(api_key: Option<&str>) -> Option<String> {
    normalize_api_key(api_key).map(|key| format!("Bearer {key}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn config_key_is_optional_and_trimmed() {
        let present = json!({"apiKey": "  sk-test-secret  "});
        assert_eq!(
            api_key_from_config(Some(&present)).as_deref(),
            Some("sk-test-secret")
        );

        let blank = json!({"apiKey": "   \t\n "});
        assert_eq!(api_key_from_config(Some(&blank)), None);

        let absent = json!({"model": "m"});
        assert_eq!(api_key_from_config(Some(&absent)), None);

        let wrong_type = json!({"apiKey": 42});
        assert_eq!(api_key_from_config(Some(&wrong_type)), None);

        assert_eq!(api_key_from_config(None), None);
    }

    #[test]
    fn bearer_header_only_for_a_non_blank_key() {
        assert_eq!(AUTHORIZATION_HEADER, "Authorization");
        assert_eq!(bearer_header(None), None);
        assert_eq!(bearer_header(Some("")), None);
        assert_eq!(bearer_header(Some(" \t ")), None);
        assert_eq!(
            bearer_header(Some("  sk-test-secret  ")).as_deref(),
            Some("Bearer sk-test-secret")
        );
    }

    #[test]
    fn config_helpers_do_not_write_the_key_anywhere_else() {
        // The key is only ever returned to the header builder; normalizing
        // it does not decorate it with debug/error text.
        let key = normalize_api_key(Some("sk-test-secret")).unwrap();
        assert_eq!(key, "sk-test-secret");
        let header = bearer_header(Some(&key)).unwrap();
        assert_eq!(header, "Bearer sk-test-secret");
    }
}
