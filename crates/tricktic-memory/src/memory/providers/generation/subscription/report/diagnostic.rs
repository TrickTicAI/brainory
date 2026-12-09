//! Content-free fallback for CLI errors without a typed kind or HTTP status.
//! Match entire known CLI messages (or a strict HTTP prefix), never arbitrary
//! substrings from model output. No raw text, suffix, hash or error code escapes.
use serde_json::Value;

pub(super) fn tag(value: &Value) -> Option<&'static str> {
    if value["is_error"] != true
        || value["terminal_reason"] != "api_error"
        || !value["api_error"].is_null()
        || !value["api_error_status"].is_null()
    {
        return None;
    }
    let Some(text) = value["result"].as_str() else {
        return Some("cli_api_error_no_text");
    };
    // These messages are emitted by the pinned CLI's error formatter. Match
    // exact strings so an echoed prompt containing them cannot be mistaken for
    // a transport diagnosis. Unknown messages remain explicitly unclassified.
    Some(match text {
        "Output blocked by content filtering policy" => "cli_content_filter",
        "Prompt is too long" => "cli_prompt_too_long",
        "Credit balance is too low" => "cli_credit_balance",
        "Connection error." | "Unable to connect to API. Check your internet connection" => {
            "cli_connection_error"
        }
        "Request timed out." => "cli_request_timeout",
        "" => "cli_api_error_empty_text",
        _ => http_tag(text).unwrap_or(if value["api_error_code"].is_string() {
            "cli_api_error_untyped_code"
        } else {
            "cli_api_error_unclassified"
        }),
    })
}

fn http_tag(text: &str) -> Option<&'static str> {
    let rest = text.strip_prefix("API Error: ")?;
    let status = rest.as_bytes().get(..3)?;
    if rest.as_bytes().get(3).is_some_and(|b| *b != b' ') || !status.iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    // Preserve only a fixed status category, never the provider's body. This
    // does not populate api_status: that field remains authoritative CLI data.
    Some(match status {
        b"400" => "cli_http_400",
        b"401" => "cli_http_401",
        b"403" => "cli_http_403",
        b"404" => "cli_http_404",
        b"413" => "cli_http_413",
        b"429" => "cli_http_429",
        b"500" => "cli_http_500",
        b"502" => "cli_http_502",
        b"503" => "cli_http_503",
        b"504" => "cli_http_504",
        b"529" => "cli_http_529",
        _ => "cli_http_other",
    })
}
