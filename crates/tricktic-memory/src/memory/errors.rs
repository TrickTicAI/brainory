//! Public, static explanations. Never interpolate submitted or upstream text.
pub(super) fn message(code: &str) -> &'static str {
    match code {
        "secret_prohibited" => "Memory was not saved: the secret detector found credential-like material. Remove credential values or use named references, then submit again. If the text contains only ordinary prose, report a false positive.",
        "invalid_request" => "Memory rejected the request format or a field value. Check the tool schema and required fields before submitting again.",
        "capability_denied" => "The current credential does not permit this memory operation. Check its scope and permissions; retrying unchanged will not help.",
        "policy_denied" => "The current memory policy does not permit this operation. Check the scope and memory controls before submitting again.",
        "policy_changed" | "revision_conflict" => "Memory changed since this request was prepared. Read the current state before submitting again.",
        "not_found" => "The requested memory was not found in the permitted scope. Check its ID and scope.",
        "rate_limited" => "Memory is rate limited. Wait before retrying.",
        "request_timeout" | "provider_timeout" => "The memory operation timed out. Retrying may help.",
        "provider_unavailable" | "unavailable" => "Memory or its provider is temporarily unavailable. Retrying may help.",
        _ => "Memory request could not be completed. Use the reason code and request ID to investigate.",
    }
}

pub(super) fn retryable(code: &str) -> bool {
    matches!(
        code,
        "request_timeout"
            | "provider_timeout"
            | "provider_unavailable"
            | "unavailable"
            | "rate_limited"
            | "internal"
    )
}
