//! Exact native dimensions and role encodings; never truncate a returned vector.
use super::*;
use memory_protocol::memory::retrieval::ModelSpace;
use sha2::{Digest, Sha256};

pub fn definition(model: &Model, assignment_revision: i64) -> Result<ModelSpace> {
    let dimension = model.parameters.get("dimensions").and_then(Value::as_u64);
    let dimensions =
        usize::try_from(dimension.ok_or(Error::Invalid)?).map_err(|_| Error::Invalid)?;
    let specification = contract(&model.provider)?;
    if model.capability != Capability::Embedding
        || model.model != specification.model
        || model.model_revision != revision(&model.provider)?
        || model.catalog_revision != CATALOG
        || model.parameters.len() != 1
        || !specification.supported_dimensions.contains(&dimensions)
        || assignment_revision < 1
    {
        return Err(Error::Invalid);
    }
    Ok(ModelSpace {
        model: format!("{}:{}", model.provider, model.model),
        revision: model.model_revision.clone(),
        dimensions,
        normalization: "l2.v1".into(),
        query_encoding: specification.query_encoding,
        document_encoding: specification.document_encoding,
        assignment_revision,
    })
}
/// Credential changes are assignment revisions, not new model/encoding claims.
pub fn identity(model: &Model) -> Result<String> {
    let definition = definition(model, 1)?;
    Ok(format!(
        "embedding.v1:{}",
        hex::encode(Sha256::digest(serde_json::to_vec(&(
            &model.provider,
            &model.endpoint,
            &model.region,
            model.placement,
            definition,
        ))?))
    ))
}
pub fn validate(model: &Model, assignment_revision: i64) -> Result<ModelSpace> {
    let space = definition(model, assignment_revision)?;
    if model.space.as_deref() != Some(identity(model)?.as_str()) {
        return Err(Error::Invalid);
    }
    Ok(space)
}
pub fn vector(vector: &mut [f64], dimensions: usize) -> Result<()> {
    if vector.len() != dimensions || vector.iter().any(|v| !v.is_finite()) {
        return Err(Error::Response);
    }
    let norm = vector.iter().map(|v| v * v).sum::<f64>().sqrt();
    if !norm.is_finite() || norm <= f64::EPSILON {
        return Err(Error::Response);
    }
    for value in vector {
        *value /= norm;
    }
    Ok(())
}
