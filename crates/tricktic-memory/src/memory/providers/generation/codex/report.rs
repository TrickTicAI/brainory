//! What a Codex run amounted to, from its event stream. Only event and item
//! types are read as-is. Error text is matched against fixed words and never
//! stored: a recorded failure holds vocabulary and numbers only (EX-19).
use super::*;
use adapters::{Class, Report};

/// Item types a tool-free answer may contain. `error` items are non-fatal
/// notices; anything else means the model reached for a tool.
const PLAIN_ITEMS: &[&str] = &["reasoning", "agent_message", "error"];
/// Words that decide a failure's class, checked in order.
const SIGNS: &[(&str, Class, &[&str])] = &[
    (
        "sign_in_required",
        Class::Credentials,
        &[
            "not logged in",
            "logged out",
            "log in again",
            "sign in again",
            "refresh token",
            "refresh_token",
            "token_expired",
            "token expired",
            "token_invalidated",
            "token was invalidated",
            "invalid_grant",
            "unauthorized",
            "account_deactivated",
        ],
    ),
    (
        "usage_limit",
        Class::Quota,
        &[
            "usage limit",
            "usage_limit",
            "rate limit",
            "rate_limit",
            "too many requests",
            "quota",
        ],
    ),
    (
        "request_refused",
        Class::Rejected,
        &[
            "context window",
            "context_length",
            "invalid_request",
            "invalid schema",
            "invalid_json_schema",
            "model_not_found",
            "does not exist",
            "not supported",
            "unsupported",
        ],
    ),
    (
        "provider_unreachable",
        Class::Unavailable,
        &[
            "overloaded",
            "stream disconnected",
            "connection",
            "timed out",
            "timeout",
            "network",
            "server error",
            "service unavailable",
        ],
    ),
];

fn report(class: Class, subtype: &'static str) -> Report {
    Report {
        class,
        subtype,
        terminal_reason: None,
        api_error: None,
        api_status: None,
        check: None,
        reset_at: None,
    }
}
pub(super) fn unparseable() -> Report {
    report(Class::Unknown, "unparseable")
}
/// A finished turn refused by a local check.
fn check(class: Class, check: &'static str) -> Report {
    Report {
        check: Some(check),
        ..report(class, "turn_completed")
    }
}
/// The stored login was already marked as refused; no run was started.
pub(super) fn lost() -> Report {
    Report {
        check: Some("sign_in_again"),
        ..report(Class::Credentials, "login_lost")
    }
}
/// This run's copy of the login was replaced by a renewal in another run.
pub(super) fn renewed_elsewhere() -> Report {
    Report {
        check: Some("login_renewed"),
        ..report(Class::Unavailable, "login_stale")
    }
}
/// Classifies failure text. A bare HTTP status counts only as its own word.
fn failure(subtype: &'static str, text: &str) -> Report {
    let text = text.to_ascii_lowercase();
    let status = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| word.len() == 3)
        .filter_map(|word| word.parse::<u16>().ok())
        .find(|n| matches!(n, 400 | 401 | 402 | 403 | 413 | 429 | 500..=504));
    let sign = SIGNS
        .iter()
        .find(|(_, _, words)| words.iter().any(|w| text.contains(w)));
    let class = match (sign, status) {
        (Some((_, class, _)), _) => *class,
        (None, Some(401 | 403)) => Class::Credentials,
        (None, Some(402 | 429)) => Class::Quota,
        (None, Some(400 | 413)) => Class::Rejected,
        (None, Some(_)) => Class::Unavailable,
        (None, None) => Class::Unknown,
    };
    Report {
        api_error: sign.map(|(name, _, _)| *name),
        api_status: status,
        ..report(class, subtype)
    }
}
pub(super) fn decode(
    m: &Model,
    input: &Value,
    out: &process::Output,
) -> std::result::Result<adapters::Reply, Report> {
    let (mut started, mut completed, mut tool) = (0u32, 0u32, false);
    let (mut answer, mut failed, mut error) = (None, None, None);
    let mut reset_at = None;
    for line in out.stdout.split(|b| *b == b'\n') {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let event: Value = serde_json::from_slice(line).map_err(|_| unparseable())?;
        // Only typed error metadata, never a timestamp scraped from prose.
        reset_at = event["error"]["resets_at"]
            .as_i64()
            .or_else(|| event["rate_limits"]["primary"]["resets_at"].as_i64())
            .or(reset_at);
        match event["type"].as_str().ok_or_else(unparseable)? {
            "turn.started" => started += 1,
            "turn.completed" => completed += 1,
            "turn.failed" => failed = event["error"]["message"].as_str().map(str::to_owned),
            "error" => error = event["message"].as_str().map(str::to_owned),
            kind if kind.starts_with("item.") => {
                let item = event["item"]["type"].as_str().ok_or_else(unparseable)?;
                tool |= !PLAIN_ITEMS.contains(&item);
                if kind == "item.completed" && item == "agent_message" {
                    answer = event["item"]["text"].as_str().map(str::to_owned);
                }
            }
            _ => {}
        }
    }
    // An interrupted, partial or tool-using run must never become a completed
    // memory judgment.
    if let Some(text) = failed {
        return Err(Report {
            reset_at,
            ..failure("turn_failed", &text)
        });
    }
    if !out.success || completed == 0 {
        return Err(match error {
            Some(text) => Report {
                reset_at,
                ..failure("error", &text)
            },
            None => Report {
                reset_at,
                ..failure(
                    if out.success { "no_turn" } else { "exit" },
                    &String::from_utf8_lossy(&out.stderr),
                )
            },
        });
    }
    if tool {
        return Err(check(Class::Unknown, "tool_use"));
    }
    if started > MAX_TURNS || completed > MAX_TURNS {
        return Err(check(Class::InvalidOutput, "turn_budget"));
    }
    let output = answer
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .map(|output| json!({"output":output}))
        .ok_or_else(|| check(Class::InvalidOutput, "schema"))?;
    response(input, &output).map_err(|_| check(Class::InvalidOutput, "schema"))?;
    Ok(adapters::Reply {
        value: output,
        // The CLI does not name the serving model. It was started for exactly
        // this model with owner configuration and model switching disabled.
        observed_model: m.model.clone(),
        billed_tokens: None,
        observed_revision: REVISION.into(),
        // A subscription is not billed per call and the CLI reports no price.
        // Never claim subscription jobs are unlimited or observed free.
        cost: Cost::Unknown,
    })
}
/// Visible models offered by this login, including newly released model IDs.
pub(super) fn catalog(out: &process::Output) -> std::result::Result<Vec<Value>, Report> {
    if !out.success {
        return Err(failure("exit", &String::from_utf8_lossy(&out.stderr)));
    }
    let v: Value = serde_json::from_slice(&out.stdout).map_err(|_| unparseable())?;
    let listed = v["models"].as_array().ok_or_else(unparseable)?;
    Ok(listed
        .iter()
        .filter(|entry| entry["visibility"] == "list")
        .filter_map(|entry| {
            let slug = entry["slug"].as_str()?;
            let model = model_id(slug).then_some(slug)?;
            let name = entry["display_name"]
                .as_str()
                .filter(|n| n.len() <= 80 && n.chars().all(|c| !c.is_control()))
                .unwrap_or(model);
            Some(json!({"model":model,"name":name,"selection":selection(model)}))
        })
        .collect())
}
