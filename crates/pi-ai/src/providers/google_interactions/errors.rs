use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::retry::ProviderRequestError;

const GUIDE: &str = "Learn more: https://ai.dev/connect";
const SIGN_IN: &str = "Run /login to sign in again.";
const MIN_RESET_SECONDS: f64 = 300.0;

pub(super) fn classify(mut error: ProviderRequestError, model_id: &str) -> ProviderRequestError {
    let Some(status) = error.status else { return error };
    let body = error.body.as_deref().unwrap_or_default().trim();
    let json = parse(body);
    let message = json["message"].as_str().unwrap_or(body);
    let details = json["details"].as_array().into_iter().flatten();
    let typed = |kind: &str| details.clone().find(|detail| detail["@type"].as_str().is_some_and(|v| v.ends_with(kind)));
    let reason = typed("google.rpc.ErrorInfo").and_then(|info| info["reason"].as_str());
    let violations = typed("google.rpc.QuotaFailure").and_then(|quota| quota["violations"].as_array());
    let violation = violations.and_then(|list| list.iter().find(|v| is_allowance(v)).or_else(|| list.first()));
    let not_on_plan = || format!("{model_id} is not available on the Google AI Ultra plan. Choose another model.");
    let hint = if status == 429 {
        let delay = error.headers.get("retry-after").and_then(|value| finite_number(value)).filter(|n| *n >= 0.0);
        rate_limit_hint(message, violation, delay, not_on_plan)
    } else {
        other_hint(status, message, reason, not_on_plan)
    };
    if status == 429 && hint.is_some() {
        error.headers.insert("x-should-retry".into(), "false".into());
    }
    error.message = [Some(status.to_string()), (!message.is_empty()).then(|| message.to_string()), hint]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
    error
}

fn parse(body: &str) -> Value {
    let raw = if body.starts_with(['[', '{']) {
        body
    } else {
        body.lines().find_map(|line| line.strip_prefix("data:").map(str::trim)).unwrap_or_default()
    };
    let value = serde_json::from_str::<Value>(raw).unwrap_or_default();
    match value {
        Value::Array(items) => items.into_iter().next().and_then(take_error).unwrap_or_default(),
        value => take_error(value).unwrap_or_default(),
    }
}

fn take_error(value: Value) -> Option<Value> {
    let Value::Object(mut fields) = value else { return None };
    fields.remove("error")
}

fn finite_number(value: &str) -> Option<f64> {
    value.trim().parse::<f64>().ok().filter(|n| n.is_finite())
}

fn is_allowance(violation: &Value) -> bool {
    violation["quotaId"]
        .as_str()
        .is_some_and(|id| ["Month", "Per30Days", "Week", "PerDay"].iter().any(|part| id.contains(part)))
}

fn rate_limit_hint(
    message: &str,
    violation: Option<&Value>,
    retry_after: Option<f64>,
    not_on_plan: impl FnOnce() -> String,
) -> Option<String> {
    static ALLOWANCE: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"(?i)reached (?:your monthly|today's) .*?(?:allowance|limit)").ok());
    static SANITIZED: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r"(?i)rate limit exceeded(?: for model \S+)? \((?:limit: (\d+) )?(?:tokens|requests|usage|allowance) per (?:month|day)\)").ok()
    });
    let explained = ALLOWANCE.as_ref().is_some_and(|regex| regex.is_match(message));
    let sanitized = SANITIZED.as_ref().and_then(|regex| regex.captures(message));
    let quota = violation
        .map(|v| &v["quotaValue"])
        .and_then(|value| value.as_f64().or_else(|| value.as_str().and_then(finite_number)));
    let upgrade_only =
        message.contains("Please upgrade your tier") && !message.contains("Please retry in") && retry_after.is_none();
    if sanitized.as_ref().and_then(|captures| captures.get(1)).is_some_and(|limit| limit.as_str() == "0")
        || (!explained && (quota == Some(0.0) || upgrade_only))
    {
        return Some(not_on_plan());
    }
    let reset = retry_after.filter(|seconds| *seconds >= MIN_RESET_SECONDS).map(format_duration);
    if !(explained || sanitized.is_some() || violation.is_some_and(is_allowance) || reset.is_some()) {
        return None;
    }
    Some(if explained {
        reset.map_or_else(|| GUIDE.into(), |reset| format!("Resets in {reset}. {GUIDE}"))
    } else {
        let reset = reset.map_or_else(String::new, |reset| format!(" (resets in {reset})"));
        format!("Monthly Google AI Ultra allowance reached{reset}. Use a Gemini API key until then. {GUIDE}")
    })
}

fn other_hint(
    status: u16,
    message: &str,
    reason: Option<&str>,
    not_on_plan: impl FnOnce() -> String,
) -> Option<String> {
    let message = message.to_ascii_lowercase();
    let hint = match status {
        400 if [
            "not supported for per-user quota",
            "isn't supported for this request",
            "aren't supported for this request",
        ]
        .iter()
        .any(|part| message.contains(part)) =>
        {
            return Some(not_on_plan());
        }
        401 => SIGN_IN,
        403 if reason == Some("ACCESS_TOKEN_SCOPE_INSUFFICIENT")
            || message.contains("insufficient authentication scopes") =>
        {
            SIGN_IN
        }
        403 if reason == Some("SERVICE_DISABLED") || message.contains("oauth client is not authorized") => {
            "The Google AI Ultra plan is currently unavailable in Pi."
        }
        402 | 403 => {
            "Your Google account does not have an eligible Google AI Ultra plan. Upgrade at https://ai.dev/ultra, or use a Gemini API key."
        }
        _ => return None,
    };
    Some(hint.into())
}

fn format_duration(seconds: f64) -> String {
    let minutes = (seconds / 60.0).ceil() as u64;
    let (days, hours, minutes) = (minutes / (24 * 60), (minutes / 60) % 24, minutes % 60);
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{minutes}m")
    }
}
