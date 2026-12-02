//! `chrome.alarms` API implementation.
//!
//! Permission-gated via `PermissionGate::check_api("alarms")` in [`crate::ApiDispatcher`].
//! Enforces Chrome MV3 limits: 500 alarms per extension and a 30-second minimum delay/period floor.

use crate::{ApiError, ExtensionEvent};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// Chrome MV3 maximum number of active alarms per extension.
pub const MAX_ALARMS_PER_EXTENSION: usize = 500;

/// Chrome MV3 minimum alarm delay / repeat interval in milliseconds (30 seconds).
pub const MIN_ALARM_DELAY_MS: u64 = 30_000;

/// Chrome MV3 minimum alarm period in minutes (0.5 minutes = 30 seconds).
pub const MIN_ALARM_PERIOD_MINUTES: f64 = 0.5;

const MS_PER_MINUTE: f64 = 60_000.0;

/// A scheduled Chrome extension alarm.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Alarm {
    pub name: String,
    #[serde(rename = "scheduledTime")]
    pub scheduled_time_ms: u64,
    #[serde(rename = "periodInMinutes", skip_serializing_if = "Option::is_none")]
    pub period_in_minutes: Option<f64>,
}

/// Per-extension alarm scheduler.
#[derive(Debug, Clone, Default)]
pub struct AlarmManager {
    alarms: BTreeMap<String, Alarm>,
}

impl AlarmManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Create or replace a named alarm using `now_ms` as the current epoch timestamp in milliseconds.
    pub fn create(
        &mut self,
        name: String,
        info: &Map<String, Value>,
        now_ms: u64,
    ) -> Result<Alarm, ApiError> {
        if !self.alarms.contains_key(&name) && self.alarms.len() >= MAX_ALARMS_PER_EXTENSION {
            return Err(ApiError::QuotaExceeded(format!(
                "extension reached maximum alarm limit ({MAX_ALARMS_PER_EXTENSION})"
            )));
        }

        let when = parse_optional_non_negative_f64(info, "when", "alarms.create")?;
        let delay = parse_optional_non_negative_f64(info, "delayInMinutes", "alarms.create")?;
        let period = parse_optional_positive_f64(info, "periodInMinutes", "alarms.create")?;

        if when.is_some() && delay.is_some() {
            return Err(ApiError::InvalidArguments(
                "alarms.create cannot specify both 'when' and 'delayInMinutes'".to_string(),
            ));
        }

        if when.is_none() && delay.is_none() && period.is_none() {
            return Err(ApiError::InvalidArguments(
                "alarms.create requires at least one of 'when', 'delayInMinutes', or 'periodInMinutes'"
                    .to_string(),
            ));
        }

        let clamped_period = period.map(|p| p.max(MIN_ALARM_PERIOD_MINUTES));
        if let Some(p_min) = clamped_period {
            // Validate period fits in u64 ms even when `when` or `delayInMinutes` is also given.
            minutes_to_ms(p_min, "periodInMinutes")?;
        }
        let min_fire_time = now_ms.saturating_add(MIN_ALARM_DELAY_MS);

        let scheduled_time_ms = if let Some(when_ms) = when {
            let target = f64_to_u64_ms(when_ms, "when")?;
            target.max(min_fire_time)
        } else if let Some(delay_min) = delay {
            let delay_ms = minutes_to_ms(delay_min, "delayInMinutes")?.max(MIN_ALARM_DELAY_MS);
            now_ms.saturating_add(delay_ms)
        } else {
            let p_min = clamped_period.unwrap_or(MIN_ALARM_PERIOD_MINUTES);
            let period_ms = minutes_to_ms(p_min, "periodInMinutes")?.max(MIN_ALARM_DELAY_MS);
            now_ms.saturating_add(period_ms)
        };

        let alarm = Alarm {
            name: name.clone(),
            scheduled_time_ms,
            period_in_minutes: clamped_period,
        };
        self.alarms.insert(name, alarm.clone());
        Ok(alarm)
    }

    pub fn get(&self, name: &str) -> Option<&Alarm> {
        self.alarms.get(name)
    }

    pub fn get_all(&self) -> Vec<&Alarm> {
        self.alarms.values().collect()
    }

    pub fn clear(&mut self, name: &str) -> bool {
        self.alarms.remove(name).is_some()
    }

    pub fn clear_all(&mut self) -> bool {
        if self.alarms.is_empty() {
            return false;
        }
        self.alarms.clear();
        true
    }

    /// Fire all alarms due at or before `now_ms`, removing one-shot alarms and advancing
    /// periodic alarms to their next scheduled timestamp strictly after `now_ms`.
    pub fn poll_due(&mut self, ext_id: &str, now_ms: u64) -> Vec<ExtensionEvent> {
        let due_names: Vec<String> = self
            .alarms
            .iter()
            .filter_map(|(name, alarm)| {
                if alarm.scheduled_time_ms <= now_ms {
                    Some(name.clone())
                } else {
                    None
                }
            })
            .collect();

        let mut events = Vec::with_capacity(due_names.len());
        for name in due_names {
            if let Some(mut alarm) = self.alarms.remove(&name) {
                if let Ok(alarm_json) = serde_json::to_value(&alarm) {
                    events.push(ExtensionEvent {
                        ext_id: ext_id.to_string(),
                        event_name: "alarms.onAlarm".to_string(),
                        args: vec![alarm_json],
                    });
                }
                if let Some(period_min) = alarm.period_in_minutes {
                    let period_ms = minutes_to_ms(period_min, "periodInMinutes")
                        .unwrap_or(MIN_ALARM_DELAY_MS)
                        .max(MIN_ALARM_DELAY_MS);
                    let elapsed = now_ms.saturating_sub(alarm.scheduled_time_ms);
                    let steps = (elapsed / period_ms).saturating_add(1);
                    alarm.scheduled_time_ms = alarm
                        .scheduled_time_ms
                        .saturating_add(steps.saturating_mul(period_ms));
                    self.alarms.insert(name, alarm);
                }
            }
        }
        events
    }
}

fn parse_optional_non_negative_f64(
    obj: &Map<String, Value>,
    field: &str,
    api_name: &str,
) -> Result<Option<f64>, ApiError> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let n = v.as_f64().ok_or_else(|| {
                ApiError::InvalidArguments(format!("{api_name} '{field}' must be a number"))
            })?;
            if !n.is_finite() || n < 0.0 {
                return Err(ApiError::InvalidArguments(format!(
                    "{api_name} '{field}' must be a finite non-negative number"
                )));
            }
            Ok(Some(n))
        }
    }
}

fn parse_optional_positive_f64(
    obj: &Map<String, Value>,
    field: &str,
    api_name: &str,
) -> Result<Option<f64>, ApiError> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let n = v.as_f64().ok_or_else(|| {
                ApiError::InvalidArguments(format!("{api_name} '{field}' must be a number"))
            })?;
            if !n.is_finite() || n <= 0.0 {
                return Err(ApiError::InvalidArguments(format!(
                    "{api_name} '{field}' must be a finite positive number"
                )));
            }
            Ok(Some(n))
        }
    }
}

fn f64_to_u64_ms(val: f64, field: &str) -> Result<u64, ApiError> {
    if !val.is_finite() || val < 0.0 || val > (u64::MAX as f64) {
        return Err(ApiError::InvalidArguments(format!(
            "alarm '{field}' timestamp is out of range"
        )));
    }
    Ok(val.round() as u64)
}

fn minutes_to_ms(minutes: f64, field: &str) -> Result<u64, ApiError> {
    let ms = minutes * MS_PER_MINUTE;
    f64_to_u64_ms(ms, field)
}

pub(crate) fn handle_alarms_call(
    alarms: &mut AlarmManager,
    method: &str,
    args: &Value,
    now_ms: u64,
) -> Result<Value, ApiError> {
    let arr = match args {
        Value::Null => &[][..],
        Value::Array(items) => items.as_slice(),
        _ => {
            return Err(ApiError::InvalidArguments(format!(
                "alarms.{method} expects an argument array"
            )));
        }
    };

    match method {
        "create" => {
            // Supports both create(alarmInfo) and create(name, alarmInfo)
            let (name, info_val) = match arr {
                [info] => (String::new(), info),
                [Value::String(name), info] => (name.clone(), info),
                [Value::Null, info] => (String::new(), info),
                _ => {
                    return Err(ApiError::InvalidArguments(
                        "alarms.create expects (alarmInfo) or (name, alarmInfo)".to_string(),
                    ));
                }
            };
            let info = info_val.as_object().ok_or_else(|| {
                ApiError::InvalidArguments("alarms.create alarmInfo must be an object".to_string())
            })?;
            alarms.create(name, info, now_ms)?;
            Ok(Value::Null)
        }
        "get" => {
            let name = match arr {
                [] | [Value::Null] => "",
                [Value::String(s)] => s.as_str(),
                _ => {
                    return Err(ApiError::InvalidArguments(
                        "alarms.get expects an optional alarm name string".to_string(),
                    ));
                }
            };
            match alarms.get(name) {
                Some(alarm) => serde_json::to_value(alarm)
                    .map_err(|e| ApiError::InvalidArguments(format!("serialize alarm: {e}"))),
                None => Ok(Value::Null),
            }
        }
        "getAll" => {
            if !arr.is_empty() {
                return Err(ApiError::InvalidArguments(
                    "alarms.getAll takes no arguments".to_string(),
                ));
            }
            serde_json::to_value(alarms.get_all())
                .map_err(|e| ApiError::InvalidArguments(format!("serialize alarms: {e}")))
        }
        "clear" => {
            let name = match arr {
                [] | [Value::Null] => "",
                [Value::String(s)] => s.as_str(),
                _ => {
                    return Err(ApiError::InvalidArguments(
                        "alarms.clear expects an optional alarm name string".to_string(),
                    ));
                }
            };
            Ok(Value::Bool(alarms.clear(name)))
        }
        "clearAll" => {
            if !arr.is_empty() {
                return Err(ApiError::InvalidArguments(
                    "alarms.clearAll takes no arguments".to_string(),
                ));
            }
            Ok(Value::Bool(alarms.clear_all()))
        }
        _ => Err(ApiError::UnknownApi(format!("alarms.{method}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_oneshot_and_periodic_alarms_with_30s_floor() {
        let mut mgr = AlarmManager::new();
        let ext_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let t0 = 1_000_000u64;

        // Delay shorter than 30s clamps to 30_000 ms floor
        handle_alarms_call(
            &mut mgr,
            "create",
            &json!(["short", { "delayInMinutes": 0.1 }]),
            t0,
        )
        .expect("create short alarm");
        let short = mgr.get("short").expect("alarm exists");
        assert_eq!(short.scheduled_time_ms, t0 + MIN_ALARM_DELAY_MS);
        assert_eq!(short.period_in_minutes, None);

        // Periodic alarm every 1 minute
        handle_alarms_call(
            &mut mgr,
            "create",
            &json!(["heartbeat", { "periodInMinutes": 1.0 }]),
            t0,
        )
        .expect("create periodic");

        // Nothing due before t0 + 30s
        assert!(mgr.poll_due(ext_id, t0 + 29_999).is_empty());

        // At t0 + 30s, only "short" fires and is removed
        let ev1 = mgr.poll_due(ext_id, t0 + 30_000);
        assert_eq!(ev1.len(), 1);
        assert_eq!(ev1[0].event_name, "alarms.onAlarm");
        assert_eq!(ev1[0].args[0]["name"], json!("short"));
        assert!(mgr.get("short").is_none());

        // At t0 + 60s, "heartbeat" fires and reschedules to t0 + 120s
        let ev2 = mgr.poll_due(ext_id, t0 + 60_000);
        assert_eq!(ev2.len(), 1);
        assert_eq!(ev2[0].args[0]["name"], json!("heartbeat"));
        let rescheduled = mgr.get("heartbeat").expect("periodic remains");
        assert_eq!(rescheduled.scheduled_time_ms, t0 + 120_000);
    }

    #[test]
    fn test_alarm_validation_and_500_cap() {
        let mut mgr = AlarmManager::new();
        let t0 = 10_000u64;

        // Invalid combos & negative values
        assert!(matches!(
            handle_alarms_call(&mut mgr, "create", &json!([{}]), t0),
            Err(ApiError::InvalidArguments(_))
        ));
        assert!(matches!(
            handle_alarms_call(
                &mut mgr,
                "create",
                &json!([{ "when": 50_000, "delayInMinutes": 1.0 }]),
                t0
            ),
            Err(ApiError::InvalidArguments(_))
        ));
        assert!(matches!(
            handle_alarms_call(&mut mgr, "create", &json!([{ "delayInMinutes": -1.0 }]), t0),
            Err(ApiError::InvalidArguments(_))
        ));
        assert!(matches!(
            handle_alarms_call(&mut mgr, "create", &json!([{ "periodInMinutes": 0.0 }]), t0),
            Err(ApiError::InvalidArguments(_))
        ));
        assert!(matches!(
            handle_alarms_call(
                &mut mgr,
                "create",
                &json!([{ "delayInMinutes": 1.0, "periodInMinutes": 1e308 }]),
                t0
            ),
            Err(ApiError::InvalidArguments(_))
        ));

        // Fill up to 500 alarms
        for i in 0..MAX_ALARMS_PER_EXTENSION {
            handle_alarms_call(
                &mut mgr,
                "create",
                &json!([format!("a{i}"), { "delayInMinutes": 1.0 }]),
                t0,
            )
            .expect("within 500 cap");
        }

        // Updating an existing alarm name succeeds even at 500
        handle_alarms_call(
            &mut mgr,
            "create",
            &json!(["a0", { "delayInMinutes": 2.0 }]),
            t0,
        )
        .expect("update existing alarm");

        // 501st distinct alarm fails with QuotaExceeded
        assert!(matches!(
            handle_alarms_call(
                &mut mgr,
                "create",
                &json!(["overflow", { "delayInMinutes": 1.0 }]),
                t0
            ),
            Err(ApiError::QuotaExceeded(_))
        ));

        assert_eq!(
            handle_alarms_call(&mut mgr, "clearAll", &json!([]), t0).expect("clearAll"),
            json!(true)
        );
        assert_eq!(
            handle_alarms_call(&mut mgr, "clearAll", &json!([]), t0).expect("clearAll empty"),
            json!(false)
        );
    }
}
