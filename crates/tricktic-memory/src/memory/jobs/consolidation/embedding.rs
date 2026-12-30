//! Optional admitted native space. Hashing is an explicit separate mode.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use memory_protocol::memory::providers::embeddings::{Encoded, VectorSpace};
#[derive(Clone)]
pub(super) struct Embedding {
    pub space: VectorSpace,
    pub port: Arc<dyn Model>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Vector {
    pub space: VectorSpace,
    pub native_f64_le: String,
}
impl Embedding {
    pub async fn check(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        r: &Reference,
    ) -> jobs::Result<()> {
        let available:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_embedding_spaces e JOIN memory_embedding_reads s ON s.binding_id=e.binding_id AND s.space_id=e.id WHERE e.id=$1 AND e.binding_id=$2 AND e.state='ready' AND e.assignment_revision=$3 AND e.model_space=$4 AND e.assignment=$5)")
            .bind(self.space.id).bind(r.scope.binding_id).bind(self.space.assignment_revision).bind(json!(self.space.encoding)).bind(json!(self.space.assignment)).fetch_one(&mut **tx).await?;
        if !available {
            return Err(jobs::Error::Unavailable);
        }
        Ok(())
    }
    pub async fn ready(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        r: &Reference,
        s: &source::Snapshot,
    ) -> jobs::Result<()> {
        let missing:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_versions v WHERE v.binding_id=$1 AND v.is_latest AND v.status='active' AND v.payload IS NOT NULL AND v.sensitivity=$2 AND v.payload->'applicability'=$3 AND v.payload#>>'{metadata,source}' IS DISTINCT FROM 'owner_correction' AND v.payload->>'kind' IN ('semantic','note') AND v.payload->>'trust_tier'<>'derived_untrusted' AND v.payload->>'review_status'='approved' AND NOT v.id=ANY($4) AND v.payload->>'deleted_at' IS NULL AND (v.payload->>'valid_from')::timestamptz<=clock_timestamp() AND (v.payload->>'valid_until' IS NULL OR (v.payload->>'valid_until')::timestamptz>clock_timestamp()) AND (v.payload->>'expires_at' IS NULL OR (v.payload->>'expires_at')::timestamptz>clock_timestamp()) AND (v.payload->>'instruction_risk'<>'high' OR v.payload->>'verified_at' IS NOT NULL) AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=v.tenant_id AND e.lineage_id=v.lineage_id) AND NOT EXISTS(SELECT 1 FROM memory_item_sources src WHERE src.tenant_id=v.tenant_id AND src.item_id=v.id AND (src.payload IS NULL OR coalesce(src.payload->>'revoked','false')='true' OR coalesce(src.payload#>>'{metadata,revoked}','false')='true' OR EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=src.tenant_id AND e.source_incarnation=src.incarnation_id))) AND NOT EXISTS(SELECT 1 FROM memory_retrieval_vectors x WHERE x.tenant_id=v.tenant_id AND x.item_id=v.id AND x.item_revision=v.revision AND x.model_space=$5) AND NOT EXISTS(SELECT 1 FROM memory_consolidation_decisions d JOIN memory_write_candidates c ON c.id=d.candidate_id WHERE d.binding_id=v.binding_id AND c.result_id=v.id AND d.payload#>>'{fact,content}'=v.payload->>'content' AND d.payload->'embedding'->'space'=$6))")
            .bind(r.scope.binding_id).bind(&s.sensitivity).bind(json!(s.applicability)).bind(r.sources.iter().map(|s|s.id.clone()).collect::<Vec<_>>()).bind(json!(self.space.encoding)).bind(json!(self.space)).fetch_one(&mut **tx).await?;
        if missing {
            return Err(jobs::Error::Unavailable);
        }
        Ok(())
    }
    pub async fn encode(
        &self,
        ctx: &Context,
        f: &wire::Fact,
    ) -> std::result::Result<Vector, registry::Failure> {
        let output=ctx.model(self.port.as_ref(),"memory.embedding",&json!({"texts":[f.content],"purpose":"document","dimensions":self.space.encoding.dimensions})).await?;
        let mut reply: Encoded =
            serde_json::from_value(output).map_err(|_| registry::Failure::Permanent)?;
        if Some(reply.space.as_str()) != self.space.assignment.space.as_deref()
            || reply.vectors.len() != 1
        {
            return Err(registry::Failure::Permanent);
        }
        let mut values = reply.vectors.remove(0);
        crate::memory::providers::embeddings::space::vector(
            &mut values,
            self.space.encoding.dimensions,
        )
        .map_err(|_| registry::Failure::Permanent)?;
        Ok(Vector {
            space: self.space.clone(),
            native_f64_le: STANDARD.encode(
                values
                    .iter()
                    .flat_map(|v| v.to_le_bytes())
                    .collect::<Vec<_>>(),
            ),
        })
    }
}
impl Vector {
    pub fn values(&self) -> jobs::Result<Vec<f64>> {
        let bytes = STANDARD
            .decode(&self.native_f64_le)
            .map_err(|_| jobs::Error::Invalid)?;
        if bytes.len() != self.space.encoding.dimensions * 8
            || !(1..=4096).contains(&self.space.encoding.dimensions)
        {
            return Err(jobs::Error::Invalid);
        }
        let mut values = bytes
            .chunks_exact(8)
            .map(|c| f64::from_le_bytes(c.try_into().expect("eight bytes")))
            .collect::<Vec<_>>();
        crate::memory::providers::embeddings::space::vector(
            &mut values,
            self.space.encoding.dimensions,
        )
        .map_err(|_| jobs::Error::Invalid)?;
        Ok(values)
    }
    pub fn similarity(&self, values: &[f64]) -> jobs::Result<f64> {
        let v = self.values()?;
        let mut other = values.to_vec();
        crate::memory::providers::embeddings::space::vector(&mut other, v.len())
            .map_err(|_| jobs::Error::Invalid)?;
        Ok(v.iter()
            .zip(other)
            .map(|(a, b)| a * b)
            .sum::<f64>()
            .clamp(0.0, 1.0))
    }
}
impl Consolidation {
    /// Composition must select an already approved read space and its exact
    /// provider handle. A missing/stale vector never switches to hashing.
    pub fn with_embeddings(
        mut self,
        space: VectorSpace,
        port: Arc<dyn Model>,
    ) -> jobs::Result<Self> {
        let expected = crate::memory::providers::embeddings::space::validate(
            &space.assignment,
            space.assignment_revision,
        )
        .map_err(|_| jobs::Error::Invalid)?;
        if expected != space.encoding {
            return Err(jobs::Error::Invalid);
        }
        self.embedding = Some(Embedding { space, port });
        Ok(self)
    }
}
