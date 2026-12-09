//! Every generation request binds its explicit mode and immutable schema.
use super::*;
pub(super) fn request(value: &Value) -> Result<()> {
    crate::memory::providers::generation::request(value)?;
    Ok(())
}
pub(super) fn response(input: &Value, value: &Value) -> Result<()> {
    crate::memory::providers::generation::response(input, value)
}
// Query expansion is a separate existing extension, not an extraction mode.
pub(super) fn expansion_request(value: &Value) -> Result<()> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        prompt: String,
        schema_revision: String,
    }
    let r: Request = serde_json::from_value(value.clone())?;
    if r.prompt.is_empty() || r.schema_revision.is_empty() || r.schema_revision.len() > 128 {
        return Err(Error::Invalid);
    }
    Ok(())
}
pub(super) fn expansion_response(value: &Value) -> Result<()> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Reply {
        output: Value,
    }
    let r: Reply = serde_json::from_value(value.clone())?;
    if !r.output.is_object() {
        return Err(Error::Invalid);
    }
    Ok(())
}
