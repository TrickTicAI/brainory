use super::*;

/// Agent-facing tools whose names may appear in the request-timing log.
pub(super) const TIMED_TOOLS: &[&str] = &[
    "recall",
    "remember",
    "correct",
    "forget",
    "memory.mark_useful",
    "memory.request_promotion",
    "memory.promotion_status",
    "memory.execute_promotion",
];

pub(super) fn tool(body: &Value) -> Option<&str> {
    let method = body.get("method")?.as_str()?;
    if method == "tools/call" {
        body.pointer("/params/name")?.as_str()
    } else if [
        "recall",
        "remember",
        "correct",
        "forget",
        "memory.mark_useful",
        "memory.request_promotion",
        "memory.promotion_status",
        "memory.execute_promotion",
    ]
    .contains(&method)
    {
        Some(method)
    } else {
        None
    }
}
