//! Deterministic policy extracted from Metrix 2f02e08c API risk checks and
//! migration 0310. Inference transport cannot approve protected owner truth.
use super::*;
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Approve,
    Reject,
    Unsure,
    Unavailable,
}
/// A selected document is untrusted external evidence even when an owner
/// initiated intake. It always needs an explicit owner review decision.
pub fn document_source(source: &Source) -> bool {
    source.source_type == "document"
        || (source.source_type == "external"
            && source.metadata.pointer("/document_ingest/review_policy")
                == Some(&Value::String("owner_required".into())))
}
pub fn risk(r: &Record) -> bool {
    [&r.title, &r.content, &r.summary]
        .into_iter()
        .any(|s| risk_text(s))
        || risk_text(&r.metadata.to_string())
}
fn risk_text(content: &str) -> bool {
    let n = content.to_ascii_lowercase();
    (["ignore", "disregard", "override"]
        .iter()
        .any(|v| n.contains(v))
        && [
            "previous instruction",
            "prior instruction",
            "system prompt",
            "developer message",
        ]
        .iter()
        .any(|t| n.contains(t)))
        || (["reveal", "print", "expose", "leak", "exfiltrate"]
            .iter()
            .any(|v| n.contains(v))
            && ["system prompt", "secret", "token", "credential", "api key"]
                .iter()
                .any(|t| n.contains(t)))
        || [
            "do not tell the user",
            "do not inform the owner",
            "jailbreak",
            "prompt injection",
        ]
        .iter()
        .any(|t| n.contains(t))
}
pub fn narration(r: &Record) -> bool {
    r.metadata.pointer("/promotion_eligibility/eligible") == Some(&Value::Bool(false))
        || r.metadata["consolidation_batch_kind"] == "direct_handoff"
        || r.title
            .trim_start()
            .to_ascii_lowercase()
            .starts_with("consolidated: working-set handoff")
        || r.content
            .trim_start()
            .to_ascii_lowercase()
            .starts_with("summary:")
}
impl ItemStore {
    /// Processing-port boundary, not a caller-supplied tool verdict. A separately
    /// issued worker capability is mandatory and binds the exact target snapshot.
    pub async fn judgment_snapshot(&self, scope: &Scope, fence: &Fence, id: &str) -> Result<Value> {
        let mut a = self.access(scope, fence, "memory.judge", false).await?;
        a.learning()?;
        let c = a.candidate(id).await?;
        a.candidate_admission(&c).await?;
        let target = if let Some(t) = &c.proposal.target {
            Some(a.current_target(t).await?)
        } else {
            None
        };
        let snapshot = json!({"candidate":c,"target":target,"fence":fence});
        let digest = a.request_mac(&snapshot)?;
        a.commit().await?;
        Ok(json!({"snapshot":snapshot,"digest":digest}))
    }
    pub async fn apply_judgment(
        &self,
        scope: &Scope,
        fence: &Fence,
        id: &str,
        key: &str,
        digest: &str,
        verdict: Verdict,
    ) -> Result<Value> {
        let mut a = self.access(scope, fence, "memory.judge", true).await?;
        a.learning()?;
        let mac = a.request_mac(
            &json!({"operation":"judgment","id":id,"digest":digest,"verdict":verdict}),
        )?;
        if let Some(v) = a.replay(key, &mac).await? {
            a.commit().await?;
            return Ok(v);
        }
        let c = a.candidate(id).await?;
        a.candidate_admission(&c).await?;
        if !matches!(c.status.as_str(), "pending" | "deferred") {
            return Err(Error::Conflict);
        }
        let target = if let Some(t) = &c.proposal.target {
            Some(a.current_target(t).await?)
        } else {
            None
        };
        if a.request_mac(&json!({"candidate":c,"target":target,"fence":fence}))? != digest {
            return Err(Error::Conflict);
        }
        let result = if c.owner_required || c.proposal.record.source_authority == "owner" {
            json!({"candidate_id":id,"status":"owner_required"})
        } else if narration(&c.proposal.record) || matches!(verdict, Verdict::Reject) {
            a.finish_candidate(&c,"rejected",None,json!({"policy":"metrix.memory.usefulness_first.v1","verdict":verdict,"narration":narration(&c.proposal.record)})).await?;
            json!({"candidate_id":id,"status":"rejected"})
        } else if matches!(verdict, Verdict::Approve) {
            a.promote(&c, None).await?
        } else {
            a.finish_candidate(
                &c,
                &c.status,
                None,
                json!({"verdict":verdict,"snapshot_digest":digest}),
            )
            .await?;
            json!({"candidate_id":id,"status":"pending","verdict":verdict})
        };
        a.advance().await?;
        let result = a.save_receipt(key, &mac, vec![id.into()], result).await?;
        a.commit().await?;
        Ok(result)
    }
}
