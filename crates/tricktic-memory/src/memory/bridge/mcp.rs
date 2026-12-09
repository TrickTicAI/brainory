use super::*;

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
pub(super) fn filter(body: &mut Value, scope: &Scope, read_only: bool) {
    if let Some(tools) = body.as_array_mut() {
        tools.retain(|t| {
            t.get("name").and_then(Value::as_str).is_some_and(|n| {
                scope.capabilities.iter().any(|c| c == n) && (!read_only || n == "recall")
            })
        });
    } else if let Some(map) = body.as_object_mut() {
        for key in ["tools", "result"] {
            if let Some(value) = map.get_mut(key) {
                filter(value, scope, read_only);
            }
        }
    }
}
pub(super) fn sanitize(body: &mut Value) -> Result<(), Failure> {
    if body.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(Failure::upstream());
    }
    if let Some(error) = body.get_mut("error") {
        let code = error
            .get("code")
            .and_then(Value::as_i64)
            .filter(|c| {
                matches!(
                    c,
                    -32700 | -32600 | -32601 | -32602 | -32603 | -32099..=-32000
                )
            })
            .ok_or_else(Failure::upstream)?;
        *error = json!({"code":code,"message":"Memory operation failed"});
    }
    Ok(())
}
pub(super) fn failure(f: Failure, id: Value) -> Response {
    let code = match f.code {
        "method_not_found" => -32601,
        "invalid_request" => -32602,
        _ => -32000,
    };
    (StatusCode::OK,Json(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":"Memory operation failed","data":{"code":f.code,"request_id":f.request_id}}}))).into_response()
}
