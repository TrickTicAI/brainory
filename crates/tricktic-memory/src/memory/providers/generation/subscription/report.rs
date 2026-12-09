//! EX-19: why a CLI call failed, from its JSON result. Only fixed-vocabulary
//! fields and numbers are retained. Untyped API errors may also match exact CLI
//! diagnostics; raw result text, errors[] and structured output are never kept.
use super::*;
use adapters::{Class, Report};
mod diagnostic;

const SUBTYPES: &[&str] = &[
    "success",
    "error_during_execution",
    "error_max_turns",
    "error_max_budget_usd",
    "error_max_structured_output_retries",
];
// CLI 2.1.289 terminal reasons.
const TERMINAL: &[&str] = &[
    "blocking_limit",
    "rapid_refill_breaker",
    "prompt_too_long",
    "image_error",
    "model_error",
    "api_error",
    "malformed_tool_use_exhausted",
    "aborted_streaming",
    "aborted_tools",
    "stop_hook_prevented",
    "hook_stopped",
    "tool_deferred",
    "max_turns",
    "background_requested",
    "completed",
    "budget_exhausted",
    "structured_output_retry_exhausted",
    "tool_deferred_unavailable",
    "turn_setup_failed",
];
// CLI 2.1.289 typed API error kinds; new kinds are recorded as `other`.
const API_ERRORS: &[&str] = &[
    "max_output_tokens",
    "dlp_request_denied",
    "claude_code_version_too_old",
    "safety_monitor_blocked",
    "effort_requires_thinking",
    "advisor_incompatible",
    "tool_history_mismatch",
    "autocompact_thrashing",
    "pdf_too_large",
    "pdf_password_protected",
    "media_removed",
    "no_response",
    "tls_untrusted_ca",
    "gateway_content_type",
    "provider_credentials",
    "gateway_signin_required",
    "gateway_session_expired",
    "api_key_auth_disabled",
    "org_disabled_credential",
    "invalid_credential_header",
    "model_requires_usage_credits",
    "long_context_credits_required",
    "consent_unanswered",
    "no_allowed_fallback",
    "model_substitution_disabled",
    "field_not_granted",
];

fn known(v: &Value, vocabulary: &[&'static str]) -> Option<&'static str> {
    let s = v.as_str()?;
    Some(
        vocabulary
            .iter()
            .copied()
            .find(|k| *k == s)
            .unwrap_or("other"),
    )
}
fn class(
    subtype: &str,
    terminal: Option<&str>,
    api_error: Option<&str>,
    status: Option<u16>,
) -> Class {
    match (subtype, terminal, api_error, status) {
        ("error_max_structured_output_retries" | "error_max_turns", ..)
        | (_, Some("structured_output_retry_exhausted" | "max_turns"), ..)
        | (_, _, Some("max_output_tokens"), _) => Class::InvalidOutput,
        ("error_max_budget_usd", ..)
        | (_, Some("budget_exhausted" | "blocking_limit" | "rapid_refill_breaker"), ..)
        | (_, _, Some("model_requires_usage_credits" | "long_context_credits_required"), _)
        | (.., Some(402 | 429)) => Class::Quota,
        (
            _,
            _,
            Some(
                "provider_credentials"
                | "api_key_auth_disabled"
                | "org_disabled_credential"
                | "invalid_credential_header",
            ),
            _,
        )
        | (.., Some(401 | 403)) => Class::Credentials,
        (_, Some("prompt_too_long"), ..) | (.., Some(400 | 413)) => Class::Rejected,
        (_, Some("turn_setup_failed"), ..) | (.., Some(500..=599)) => Class::Unavailable,
        _ => Class::Unknown,
    }
}
/// A result the CLI reported as failed (or a nonzero exit).
pub(super) fn result(bytes: &[u8]) -> Report {
    let Ok(v) = serde_json::from_slice::<Value>(bytes) else {
        return unparseable();
    };
    if v["type"] != "result" {
        return Report {
            subtype: "not_result",
            ..unparseable()
        };
    }
    let subtype = known(&v["subtype"], SUBTYPES).unwrap_or("missing");
    let terminal_reason = known(&v["terminal_reason"], TERMINAL);
    let api_error = known(&v["api_error"], API_ERRORS);
    let api_status = v["api_error_status"]
        .as_u64()
        .and_then(|n| u16::try_from(n).ok());
    Report {
        class: class(subtype, terminal_reason, api_error, api_status),
        subtype,
        terminal_reason,
        api_error,
        api_status,
        // A diagnostic tag is evidence, not authority to retry or reclassify
        // an uncertain call. Keep class/status and all scheduling unchanged.
        check: diagnostic::tag(&v),
        reset_at: v["resets_at"]
            .as_i64()
            .or_else(|| v["rate_limit_info"]["resetsAt"].as_i64()),
    }
}
/// A successful result refused by a local check.
pub(super) fn check(bytes: &[u8], class: Class, check: &'static str) -> Report {
    Report {
        class,
        check: Some(check),
        ..result(bytes)
    }
}
pub(super) fn unparseable() -> Report {
    Report {
        class: Class::Unknown,
        subtype: "unparseable",
        terminal_reason: None,
        api_error: None,
        api_status: None,
        check: None,
        reset_at: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mem159_untyped_api_diagnostics_are_bounded_and_do_not_reclassify() {
        for (text, tag) in [
            (
                "Output blocked by content filtering policy",
                "cli_content_filter",
            ),
            ("Prompt is too long", "cli_prompt_too_long"),
            ("Credit balance is too low", "cli_credit_balance"),
            ("Connection error.", "cli_connection_error"),
            (
                "Unable to connect to API. Check your internet connection",
                "cli_connection_error",
            ),
            ("Request timed out.", "cli_request_timeout"),
            ("API Error: 400 synthetic-private-body", "cli_http_400"),
            ("API Error: 429 synthetic-private-body", "cli_http_429"),
            ("API Error: 529 synthetic-private-body", "cli_http_529"),
            ("API Error: 499 synthetic-private-body", "cli_http_other"),
            ("", "cli_api_error_empty_text"),
            (
                "API Error: 4290 synthetic-private-body",
                "cli_api_error_unclassified",
            ),
            (
                "API Error: 40 synthetic-private-body",
                "cli_api_error_unclassified",
            ),
            (
                "API Error: 💥 synthetic-private-body",
                "cli_api_error_unclassified",
            ),
            (
                "synthetic-private-body: Output blocked by content filtering policy",
                "cli_api_error_unclassified",
            ),
        ] {
            let value = json!({"type":"result","subtype":"success","is_error":true,
                "terminal_reason":"api_error","result":text,"errors":["synthetic-private-body"]});
            let report = result(&serde_json::to_vec(&value).unwrap());
            assert_eq!(
                (report.class, report.check, report.api_status),
                (Class::Unknown, Some(tag), None)
            );
            let recorded = serde_json::to_string(&report).unwrap();
            assert!(!recorded.contains("synthetic-private-body"));
            assert!(recorded.len() < 512);
        }
        let mut value = json!({"type":"result","subtype":"success","is_error":true,
            "terminal_reason":"api_error","api_error_code":"synthetic-private-code"});
        assert_eq!(
            result(&serde_json::to_vec(&value).unwrap()).check,
            Some("cli_api_error_no_text")
        );
        value["result"] = json!("synthetic-private-body");
        let report = result(&serde_json::to_vec(&value).unwrap());
        assert_eq!(report.check, Some("cli_api_error_untyped_code"));
        assert!(!serde_json::to_string(&report)
            .unwrap()
            .contains("synthetic-private"));
    }

    #[test]
    fn mem159_diagnostics_never_use_successful_or_typed_result_text() {
        let base = json!({"type":"result","subtype":"success","is_error":true,
            "terminal_reason":"api_error","result":"Output blocked by content filtering policy"});
        for (key, value) in [
            ("is_error", json!(false)),
            ("api_error", json!("other")),
            ("api_error_status", json!(429)),
            ("terminal_reason", json!("completed")),
        ] {
            let mut v = base.clone();
            v[key] = value;
            assert_eq!(result(&serde_json::to_vec(&v).unwrap()).check, None);
        }
        // A local schema/model check stays authoritative over a diagnostic tag.
        assert_eq!(
            check(
                &serde_json::to_vec(&base).unwrap(),
                Class::InvalidOutput,
                "schema"
            )
            .check,
            Some("schema")
        );
    }

    #[test]
    fn subscription_limits_keep_typed_resets_without_retaining_error_text() {
        for status in [402, 429] {
            let v = json!({"type":"result","subtype":"error_during_execution","api_error_status":status,"rate_limit_info":{"resetsAt":4102444800_i64},"errors":["private provider details"]});
            let report = result(&serde_json::to_vec(&v).unwrap());
            assert_eq!(report.class, Class::Quota);
            assert_eq!(report.reset_at, Some(4102444800));
            assert!(!serde_json::to_string(&report).unwrap().contains("private"));
        }
        let v = json!({"type":"result","subtype":"error_during_execution","terminal_reason":"blocking_limit","resets_at":4102444800_i64});
        let report = result(&serde_json::to_vec(&v).unwrap());
        assert_eq!(report.class, Class::Quota);
        assert_eq!(report.reset_at, Some(4102444800));
    }
}
