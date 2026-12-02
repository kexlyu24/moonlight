//! `chrome.action` API implementation (toolbar icon state, badge, title, popup, and click handling).
//!
//! Available to Manifest V3 extensions that declare the `"action"` manifest key.

use crate::{normalize_extension_url, ApiError};
use ml_ext::ManifestV3;
use serde_json::{json, Map, Value};
use std::collections::HashMap;

/// RGBA color `[r, g, b, a]` for extension action badges.
pub type BadgeColor = [u8; 4];

/// Per-tab overrides on top of an extension's global action defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct TabActionOverride {
    title: Option<String>,
    badge_text: Option<String>,
    badge_bg: Option<BadgeColor>,
    popup: Option<String>,
    enabled: Option<bool>,
}

/// Runtime toolbar action state for a single Manifest V3 extension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionState {
    default_title: String,
    default_badge_text: String,
    default_badge_bg: BadgeColor,
    default_popup: String,
    default_enabled: bool,
    tab_overrides: HashMap<u64, TabActionOverride>,
}

impl ActionState {
    /// Initialize [`ActionState`] from `manifest.action`.
    /// Returns `Ok(None)` if the manifest does not declare an `"action"` key.
    pub fn from_manifest(ext_id: &str, manifest: &ManifestV3) -> Result<Option<Self>, ApiError> {
        let Some(action) = &manifest.action else {
            return Ok(None);
        };

        let default_title = action
            .default_title
            .clone()
            .unwrap_or_else(|| manifest.name.clone());

        let default_popup = match action.default_popup.as_deref() {
            Some(path) if !path.is_empty() => normalize_extension_url(ext_id, path)?,
            _ => String::new(),
        };

        Ok(Some(Self {
            default_title,
            default_badge_text: String::new(),
            default_badge_bg: [0, 0, 0, 0],
            default_popup,
            default_enabled: true,
            tab_overrides: HashMap::new(),
        }))
    }

    /// Remove per-tab action overrides when a tab is closed.
    pub fn clear_tab(&mut self, tab_id: u64) {
        self.tab_overrides.remove(&tab_id);
    }

    pub fn effective_title(&self, tab_id: Option<u64>) -> &str {
        tab_id
            .and_then(|id| self.tab_overrides.get(&id))
            .and_then(|o| o.title.as_deref())
            .unwrap_or(&self.default_title)
    }

    pub fn effective_badge_text(&self, tab_id: Option<u64>) -> &str {
        tab_id
            .and_then(|id| self.tab_overrides.get(&id))
            .and_then(|o| o.badge_text.as_deref())
            .unwrap_or(&self.default_badge_text)
    }

    pub fn effective_badge_bg(&self, tab_id: Option<u64>) -> BadgeColor {
        tab_id
            .and_then(|id| self.tab_overrides.get(&id))
            .and_then(|o| o.badge_bg)
            .unwrap_or(self.default_badge_bg)
    }

    pub fn effective_popup(&self, tab_id: Option<u64>) -> &str {
        tab_id
            .and_then(|id| self.tab_overrides.get(&id))
            .and_then(|o| o.popup.as_deref())
            .unwrap_or(&self.default_popup)
    }

    pub fn is_enabled(&self, tab_id: Option<u64>) -> bool {
        tab_id
            .and_then(|id| self.tab_overrides.get(&id))
            .and_then(|o| o.enabled)
            .unwrap_or(self.default_enabled)
    }

    pub fn set_title(&mut self, tab_id: Option<u64>, title: String) {
        match tab_id {
            Some(id) => self.tab_overrides.entry(id).or_default().title = Some(title),
            None => self.default_title = title,
        }
    }

    pub fn set_badge_text(&mut self, tab_id: Option<u64>, text: String) {
        match tab_id {
            Some(id) => self.tab_overrides.entry(id).or_default().badge_text = Some(text),
            None => self.default_badge_text = text,
        }
    }

    pub fn set_badge_bg(&mut self, tab_id: Option<u64>, color: BadgeColor) {
        match tab_id {
            Some(id) => self.tab_overrides.entry(id).or_default().badge_bg = Some(color),
            None => self.default_badge_bg = color,
        }
    }

    pub fn set_popup(&mut self, tab_id: Option<u64>, popup: String) {
        match tab_id {
            Some(id) => self.tab_overrides.entry(id).or_default().popup = Some(popup),
            None => self.default_popup = popup,
        }
    }

    pub fn set_enabled(&mut self, tab_id: Option<u64>, enabled: bool) {
        match tab_id {
            Some(id) => self.tab_overrides.entry(id).or_default().enabled = Some(enabled),
            None => self.default_enabled = enabled,
        }
    }
}

/// Parse a Chrome badge color specified as `#RGB`, `#RRGGBB`, `#RRGGBBAA`, or `[r, g, b, a]`.
pub fn parse_badge_color(val: &Value) -> Result<BadgeColor, ApiError> {
    match val {
        Value::Array(arr) if arr.len() == 4 => {
            let mut rgba = [0u8; 4];
            for (idx, item) in arr.iter().enumerate() {
                let n = item.as_u64().ok_or_else(|| {
                    ApiError::InvalidArguments(
                        "badge color array elements must be integers in 0..=255".to_string(),
                    )
                })?;
                rgba[idx] = u8::try_from(n).map_err(|_| {
                    ApiError::InvalidArguments(
                        "badge color channel out of range (0..=255)".to_string(),
                    )
                })?;
            }
            Ok(rgba)
        }
        Value::String(s) => {
            let hex = s.trim().strip_prefix('#').ok_or_else(|| {
                ApiError::InvalidArguments(format!(
                    "unsupported badge color '{s}': expected #RGB, #RRGGBB, #RRGGBBAA, or [r,g,b,a]"
                ))
            })?;
            if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(ApiError::InvalidArguments(format!(
                    "invalid hex badge color: '{s}'"
                )));
            }
            match hex.len() {
                3 => {
                    let r = parse_hex(&hex[0..1], s)?;
                    let g = parse_hex(&hex[1..2], s)?;
                    let b = parse_hex(&hex[2..3], s)?;
                    Ok([r * 17, g * 17, b * 17, 255])
                }
                6 => {
                    let r = parse_hex(&hex[0..2], s)?;
                    let g = parse_hex(&hex[2..4], s)?;
                    let b = parse_hex(&hex[4..6], s)?;
                    Ok([r, g, b, 255])
                }
                8 => {
                    let r = parse_hex(&hex[0..2], s)?;
                    let g = parse_hex(&hex[2..4], s)?;
                    let b = parse_hex(&hex[4..6], s)?;
                    let a = parse_hex(&hex[6..8], s)?;
                    Ok([r, g, b, a])
                }
                _ => Err(ApiError::InvalidArguments(format!(
                    "invalid hex badge color length: '{s}'"
                ))),
            }
        }
        _ => Err(ApiError::InvalidArguments(
            "badge color must be a hex string or [r, g, b, a] array".to_string(),
        )),
    }
}

fn parse_hex(slice: &str, original: &str) -> Result<u8, ApiError> {
    u8::from_str_radix(slice, 16)
        .map_err(|_| ApiError::InvalidArguments(format!("invalid hex color '{original}'")))
}

fn extract_details_object<'a>(
    args: &'a Value,
    api_name: &str,
) -> Result<&'a Map<String, Value>, ApiError> {
    args.as_array()
        .and_then(|arr| arr.first())
        .and_then(Value::as_object)
        .ok_or_else(|| ApiError::InvalidArguments(format!("{api_name} expects a details object")))
}

fn extract_optional_tab_id(
    details: &Map<String, Value>,
    api_name: &str,
) -> Result<Option<u64>, ApiError> {
    match details.get("tabId") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or_else(|| {
            ApiError::InvalidArguments(format!("{api_name} tabId must be an integer"))
        }),
    }
}

fn extract_optional_single_tab_id(args: &Value, api_name: &str) -> Result<Option<u64>, ApiError> {
    match args {
        Value::Null => Ok(None),
        Value::Array(arr) if arr.is_empty() => Ok(None),
        Value::Array(arr) if arr.len() == 1 => match &arr[0] {
            Value::Null => Ok(None),
            v => v.as_u64().map(Some).ok_or_else(|| {
                ApiError::InvalidArguments(format!("{api_name} tabId must be an integer"))
            }),
        },
        _ => Err(ApiError::InvalidArguments(format!(
            "{api_name} expects at most one optional tabId argument"
        ))),
    }
}

pub(crate) fn handle_action_call(
    ext_id: &str,
    action: &mut ActionState,
    method: &str,
    args: &Value,
) -> Result<Value, ApiError> {
    match method {
        "setTitle" => {
            let details = extract_details_object(args, "action.setTitle")?;
            let tab_id = extract_optional_tab_id(details, "action.setTitle")?;
            let title = details
                .get("title")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    ApiError::InvalidArguments(
                        "action.setTitle requires string 'title'".to_string(),
                    )
                })?;
            action.set_title(tab_id, title.to_string());
            Ok(Value::Null)
        }
        "getTitle" => {
            let details = extract_details_object(args, "action.getTitle")?;
            let tab_id = extract_optional_tab_id(details, "action.getTitle")?;
            Ok(Value::String(action.effective_title(tab_id).to_string()))
        }
        "setBadgeText" => {
            let details = extract_details_object(args, "action.setBadgeText")?;
            let tab_id = extract_optional_tab_id(details, "action.setBadgeText")?;
            let text = match details.get("text") {
                None | Some(Value::Null) => String::new(),
                Some(v) => v
                    .as_str()
                    .ok_or_else(|| {
                        ApiError::InvalidArguments(
                            "action.setBadgeText 'text' must be a string".to_string(),
                        )
                    })?
                    .to_string(),
            };
            action.set_badge_text(tab_id, text);
            Ok(Value::Null)
        }
        "getBadgeText" => {
            let details = extract_details_object(args, "action.getBadgeText")?;
            let tab_id = extract_optional_tab_id(details, "action.getBadgeText")?;
            Ok(Value::String(
                action.effective_badge_text(tab_id).to_string(),
            ))
        }
        "setBadgeBackgroundColor" => {
            let details = extract_details_object(args, "action.setBadgeBackgroundColor")?;
            let tab_id = extract_optional_tab_id(details, "action.setBadgeBackgroundColor")?;
            let color_val = details.get("color").ok_or_else(|| {
                ApiError::InvalidArguments(
                    "action.setBadgeBackgroundColor requires 'color'".to_string(),
                )
            })?;
            let color = parse_badge_color(color_val)?;
            action.set_badge_bg(tab_id, color);
            Ok(Value::Null)
        }
        "getBadgeBackgroundColor" => {
            let details = extract_details_object(args, "action.getBadgeBackgroundColor")?;
            let tab_id = extract_optional_tab_id(details, "action.getBadgeBackgroundColor")?;
            let c = action.effective_badge_bg(tab_id);
            Ok(json!([c[0], c[1], c[2], c[3]]))
        }
        "setPopup" => {
            let details = extract_details_object(args, "action.setPopup")?;
            let tab_id = extract_optional_tab_id(details, "action.setPopup")?;
            let raw_popup = details
                .get("popup")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    ApiError::InvalidArguments(
                        "action.setPopup requires string 'popup'".to_string(),
                    )
                })?;
            let popup = if raw_popup.is_empty() {
                String::new()
            } else {
                normalize_extension_url(ext_id, raw_popup)?
            };
            action.set_popup(tab_id, popup);
            Ok(Value::Null)
        }
        "getPopup" => {
            let details = extract_details_object(args, "action.getPopup")?;
            let tab_id = extract_optional_tab_id(details, "action.getPopup")?;
            Ok(Value::String(action.effective_popup(tab_id).to_string()))
        }
        "enable" => {
            let tab_id = extract_optional_single_tab_id(args, "action.enable")?;
            action.set_enabled(tab_id, true);
            Ok(Value::Null)
        }
        "disable" => {
            let tab_id = extract_optional_single_tab_id(args, "action.disable")?;
            action.set_enabled(tab_id, false);
            Ok(Value::Null)
        }
        _ => Err(ApiError::UnknownApi(format!("action.{method}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ml_ext::parse_manifest;

    const ACTION_MANIFEST: &str = r#"{
        "manifest_version": 3,
        "name": "Badge Extension",
        "version": "1.0.0",
        "action": {
            "default_title": "Shield Active",
            "default_popup": "popup.html"
        }
    }"#;

    #[test]
    fn test_action_defaults_and_per_tab_overrides() {
        let manifest = parse_manifest(ACTION_MANIFEST).expect("valid manifest");
        let ext_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let mut state = ActionState::from_manifest(ext_id, &manifest)
            .expect("init action")
            .expect("manifest declares action");

        assert_eq!(state.effective_title(None), "Shield Active");
        assert_eq!(
            state.effective_popup(None),
            format!("chrome-extension://{ext_id}/popup.html")
        );

        // Per-tab badge & title override does not affect other tabs
        handle_action_call(
            ext_id,
            &mut state,
            "setBadgeText",
            &json!([{ "text": "12", "tabId": 5 }]),
        )
        .expect("setBadgeText");
        handle_action_call(
            ext_id,
            &mut state,
            "setBadgeBackgroundColor",
            &json!([{ "color": "#4f8ef7", "tabId": 5 }]),
        )
        .expect("setBadgeBackgroundColor");

        assert_eq!(
            handle_action_call(ext_id, &mut state, "getBadgeText", &json!([{ "tabId": 5 }]))
                .expect("getBadgeText tab 5"),
            json!("12")
        );
        assert_eq!(
            handle_action_call(ext_id, &mut state, "getBadgeText", &json!([{ "tabId": 6 }]))
                .expect("getBadgeText tab 6"),
            json!("")
        );
        assert_eq!(
            handle_action_call(
                ext_id,
                &mut state,
                "getBadgeBackgroundColor",
                &json!([{ "tabId": 5 }])
            )
            .expect("getBadgeBackgroundColor"),
            json!([0x4f, 0x8e, 0xf7, 255])
        );

        // Clear popup on tab 5 and verify traversal rejection
        handle_action_call(
            ext_id,
            &mut state,
            "setPopup",
            &json!([{ "popup": "", "tabId": 5 }]),
        )
        .expect("clear popup");
        assert_eq!(state.effective_popup(Some(5)), "");
        assert_eq!(
            state.effective_popup(Some(6)),
            format!("chrome-extension://{ext_id}/popup.html")
        );

        assert!(matches!(
            handle_action_call(
                ext_id,
                &mut state,
                "setPopup",
                &json!([{ "popup": "../evil.html" }])
            ),
            Err(ApiError::InvalidArguments(_))
        ));
    }

    #[test]
    fn test_badge_color_parsing_and_enable_disable() {
        assert_eq!(
            parse_badge_color(&json!("#f0a")).expect("#RGB"),
            [255, 0, 170, 255]
        );
        assert_eq!(
            parse_badge_color(&json!("#11223344")).expect("#RRGGBBAA"),
            [0x11, 0x22, 0x33, 0x44]
        );
        assert_eq!(
            parse_badge_color(&json!([10, 20, 30, 255])).expect("rgba array"),
            [10, 20, 30, 255]
        );
        assert!(matches!(
            parse_badge_color(&json!([256, 0, 0, 255])),
            Err(ApiError::InvalidArguments(_))
        ));
        assert!(matches!(
            parse_badge_color(&json!("not-a-color")),
            Err(ApiError::InvalidArguments(_))
        ));
        // Multi-byte UTF-8 and signed hex strings must return Err cleanly without panicking
        for bad in ["#éa", "#😀ab", "#+1+2+3", "#-12345"] {
            assert!(
                matches!(
                    parse_badge_color(&json!(bad)),
                    Err(ApiError::InvalidArguments(_))
                ),
                "malformed badge color '{bad}' must return Err"
            );
        }

        let manifest = parse_manifest(ACTION_MANIFEST).expect("valid manifest");
        let ext_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let mut state = ActionState::from_manifest(ext_id, &manifest)
            .expect("init")
            .expect("action");
        assert!(state.is_enabled(Some(1)));
        handle_action_call(ext_id, &mut state, "disable", &json!([1])).expect("disable tab 1");
        assert!(!state.is_enabled(Some(1)));
        assert!(state.is_enabled(Some(2)));
        handle_action_call(ext_id, &mut state, "enable", &json!([1])).expect("enable tab 1");
        assert!(state.is_enabled(Some(1)));
    }
}
