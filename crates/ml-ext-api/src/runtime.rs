//! `chrome.runtime` API implementation.
//!
//! Always available to registered Manifest V3 extensions without requiring
//! additional manifest permissions.

use crate::{ApiError, ExtensionEvent};
use ml_ext::ManifestV3;
use serde_json::{json, Value};

/// Normalize an extension-relative resource path into a safe `chrome-extension://<ext_id>/<path>` URL.
///
/// Rejects invalid extension IDs, ASCII control characters (including tab/CR/LF/NUL),
/// backslashes, scheme injection (`:` in the path portion), and literal or percent-encoded
/// path traversal / separators (`..`, `%2e`, `%2f`, `%5c`, `%00`).
pub fn normalize_extension_url(ext_id: &str, raw_path: &str) -> Result<String, ApiError> {
    if ext_id.is_empty()
        || !ext_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(ApiError::InvalidArguments(format!(
            "invalid extension id: '{ext_id}'"
        )));
    }

    if raw_path.chars().any(char::is_control) || raw_path.contains('\\') {
        return Err(ApiError::InvalidArguments(format!(
            "unsafe extension resource path: '{raw_path}'"
        )));
    }

    // Split optional ?query or #fragment before normalizing path segments.
    let split_idx = raw_path.find(['?', '#']).unwrap_or(raw_path.len());
    let (path_part, suffix) = raw_path.split_at(split_idx);

    if path_part.contains(':') {
        return Err(ApiError::InvalidArguments(format!(
            "extension resource path must be relative: '{raw_path}'"
        )));
    }

    let lower_path = path_part.to_ascii_lowercase();
    if lower_path.contains("%2e")
        || lower_path.contains("%2f")
        || lower_path.contains("%5c")
        || lower_path.contains("%00")
    {
        return Err(ApiError::InvalidArguments(format!(
            "percent-encoded traversal or separator is not allowed in chrome.runtime.getURL: '{raw_path}'"
        )));
    }

    let mut segments: Vec<&str> = Vec::new();
    for seg in path_part.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(ApiError::InvalidArguments(format!(
                "path traversal is not allowed in chrome.runtime.getURL: '{raw_path}'"
            )));
        }
        segments.push(seg);
    }

    let normalized_path = segments.join("/");
    Ok(format!(
        "chrome-extension://{ext_id}/{normalized_path}{suffix}"
    ))
}

pub(crate) fn handle_runtime_call(
    ext_id: &str,
    ctx_id: u64,
    manifest: &ManifestV3,
    method: &str,
    args: &Value,
) -> Result<(Value, Vec<ExtensionEvent>), ApiError> {
    match method {
        "getId" => {
            ensure_no_extra_args(args, "runtime.getId")?;
            Ok((Value::String(ext_id.to_string()), Vec::new()))
        }
        "getManifest" => {
            ensure_no_extra_args(args, "runtime.getManifest")?;
            let value = serde_json::to_value(manifest).map_err(|e| {
                ApiError::InvalidArguments(format!("failed to serialize manifest: {e}"))
            })?;
            Ok((value, Vec::new()))
        }
        "getURL" => {
            let path = args
                .as_array()
                .and_then(|arr| arr.first())
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    ApiError::InvalidArguments(
                        "runtime.getURL expects a single string path argument".to_string(),
                    )
                })?;
            let url = normalize_extension_url(ext_id, path)?;
            Ok((Value::String(url), Vec::new()))
        }
        "sendMessage" => {
            let arr = args.as_array().ok_or_else(|| {
                ApiError::InvalidArguments(
                    "runtime.sendMessage expects an argument array".to_string(),
                )
            })?;
            let message = arr.first().cloned().ok_or_else(|| {
                ApiError::InvalidArguments(
                    "runtime.sendMessage requires a message payload".to_string(),
                )
            })?;
            let sender = json!({
                "id": ext_id,
                "contextId": ctx_id,
            });
            let event = ExtensionEvent {
                ext_id: ext_id.to_string(),
                event_name: "runtime.onMessage".to_string(),
                args: vec![message, sender],
            };
            Ok((Value::Null, vec![event]))
        }
        _ => Err(ApiError::UnknownApi(format!("runtime.{method}"))),
    }
}

fn ensure_no_extra_args(args: &Value, api_name: &str) -> Result<(), ApiError> {
    match args {
        Value::Null => Ok(()),
        Value::Array(arr) if arr.is_empty() => Ok(()),
        _ => Err(ApiError::InvalidArguments(format!(
            "{api_name} takes no arguments"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ml_ext::parse_manifest;

    const SAMPLE_MANIFEST: &str = r#"{
        "manifest_version": 3,
        "name": "Runtime Test Ext",
        "version": "1.0.0",
        "permissions": []
    }"#;

    #[test]
    fn test_normalize_extension_url_valid_paths() {
        let ext_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        assert_eq!(
            normalize_extension_url(ext_id, "popup/index.html").expect("valid relative path"),
            format!("chrome-extension://{ext_id}/popup/index.html")
        );
        assert_eq!(
            normalize_extension_url(ext_id, "/icons/icon48.png").expect("leading slash"),
            format!("chrome-extension://{ext_id}/icons/icon48.png")
        );
        assert_eq!(
            normalize_extension_url(ext_id, "./options.html?tab=general#top")
                .expect("query and fragment"),
            format!("chrome-extension://{ext_id}/options.html?tab=general#top")
        );
        assert_eq!(
            normalize_extension_url(ext_id, "").expect("empty path"),
            format!("chrome-extension://{ext_id}/")
        );
    }

    #[test]
    fn test_normalize_extension_url_rejects_traversal_and_schemes() {
        let ext_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let bad_paths = [
            "../secret.json",
            "/a/../../b.js",
            ".\t./secret.json",
            ".\n./secret.json",
            ".\r./secret.json",
            "%2e%2e/secret.json",
            "%2E%2E/secret.json",
            "a%2f..%2fb.js",
            "a%5cb.js",
            "a%00b.js",
            "https://evil.example/payload.js",
            "javascript:alert(1)",
            "dir\\file.js",
            "foo\0bar.js",
        ];
        for bad in bad_paths {
            assert!(
                matches!(
                    normalize_extension_url(ext_id, bad),
                    Err(ApiError::InvalidArguments(_))
                ),
                "path '{bad}' should be rejected"
            );
        }

        for bad_id in ["", "good@evil.com", "abc%2fdef", "bad\nid", "a/b"] {
            assert!(
                matches!(
                    normalize_extension_url(bad_id, "popup.html"),
                    Err(ApiError::InvalidArguments(_))
                ),
                "ext_id '{bad_id}' should be rejected"
            );
        }
    }

    #[test]
    fn test_handle_runtime_get_id_manifest_and_send_message() {
        let manifest = parse_manifest(SAMPLE_MANIFEST).expect("valid manifest");
        let ext_id = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

        let (id_val, id_events) =
            handle_runtime_call(ext_id, 7, &manifest, "getId", &json!([])).expect("getId");
        assert_eq!(id_val, json!(ext_id));
        assert!(id_events.is_empty());

        let (manifest_val, manifest_events) =
            handle_runtime_call(ext_id, 7, &manifest, "getManifest", &json!([]))
                .expect("getManifest");
        assert_eq!(manifest_val["name"], json!("Runtime Test Ext"));
        assert_eq!(manifest_val["manifest_version"], json!(3));
        assert!(manifest_events.is_empty());

        let (msg_val, msg_events) = handle_runtime_call(
            ext_id,
            7,
            &manifest,
            "sendMessage",
            &json!([{ "action": "ping" }]),
        )
        .expect("sendMessage");
        assert_eq!(msg_val, Value::Null);
        assert_eq!(msg_events.len(), 1);
        assert_eq!(msg_events[0].ext_id, ext_id);
        assert_eq!(msg_events[0].event_name, "runtime.onMessage");
        assert_eq!(msg_events[0].args[0], json!({ "action": "ping" }));
        assert_eq!(
            msg_events[0].args[1],
            json!({ "id": ext_id, "contextId": 7 })
        );
    }
}
