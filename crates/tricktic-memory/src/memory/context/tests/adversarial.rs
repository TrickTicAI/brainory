//! EX-95: a context pack composed, cached or in flight while its memory is
//! corrected, erased or its grant revoked. A pack never serves the old
//! revision or erased content afterwards, and a revoked grant publishes none.
use super::*;
use crate::memory::{
    retrieval::provider::{Document, Embedding, Provider},
    store::items::Edit,
};
use memory_protocol::memory::retrieval::ModelSpace;
use std::time::Duration;

fn space() -> ModelSpace {
    ModelSpace {
        model: "fixture".into(),
        revision: "1".into(),
        dimensions: 2,
        normalization: "unit".into(),
        query_encoding: "query".into(),
        document_encoding: "document".into(),
        assignment_revision: 1,
    }
}
/// A local embedding provider that holds the query vector until released,
/// well inside the embedding stage's budget.
struct Held {
    started: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
#[async_trait::async_trait]
impl Provider for Held {
    fn space(&self) -> ModelSpace {
        space()
    }
    fn cloud(&self) -> bool {
        false
    }
    async fn embed(&self, _: &str) -> std::result::Result<Embedding, ()> {
        self.started.notify_one();
        let _ = tokio::time::timeout(Duration::from_millis(1000), self.release.notified()).await;
        Ok(Embedding {
            space: space(),
            vector: vec![1.0, 0.0],
        })
    }
    async fn rerank(&self, _: &str, _: &[Document]) -> std::result::Result<Vec<(String, f32)>, ()> {
        Err(())
    }
}
async fn held(f: &mut Fixture) -> Arc<Held> {
    sqlx::query("INSERT INTO memory_retrieval_config(binding_id,model_space,provider_allowed) VALUES($1,$2,true)").bind(f.scope.binding_id).bind(serde_json::to_value(space()).unwrap()).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_retrieval_vectors(tenant_id,item_id,item_revision,model_space,embedding) VALUES($1,$2,1,$3,ARRAY[1.0,0.0]::double precision[])").bind(f.scope.tenant_id).bind(&f.record.id).bind(serde_json::to_value(space()).unwrap()).execute(&f.pool).await.unwrap();
    hold(f)
}
/// A fresh provider, so no earlier call left a stored notification behind.
fn hold(f: &mut Fixture) -> Arc<Held> {
    let p = Arc::new(Held {
        started: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    });
    f.context.retrieval.provider = Some(p.clone());
    p
}
/// The fixture memory, recallable by the pack's free-text subject.
async fn memory(f: &Fixture) -> ComposeRequest {
    f.import(vec![f.record.clone()]).await;
    let mut q = f.request();
    q.subject = TaskContextSubject::FreeText {
        text: f.record.content.clone(),
        path_hints: vec![],
    };
    q
}
fn ids(p: &TaskContextPack) -> Vec<String> {
    p.sections
        .experiential_gotchas
        .entries
        .iter()
        .map(|e| e.memory_item_id.clone())
        .collect()
}
async fn correct(f: &Fixture, id: &str, revision: i64, content: &str) -> String {
    let mut replacement = f.record.clone();
    replacement.id = id.into();
    replacement.revision = revision;
    replacement.content = content.into();
    f.store
        .edit(
            &f.scope,
            &f.fence,
            id,
            Uuid::new_v4(),
            &format!("correct-{revision}"),
            Edit {
                expected_revision: revision,
                replacement,
                applicability_confirmation: None,
            },
        )
        .await
        .unwrap()
        .item_id
}
/// The quick erase the family tests use: a durable lineage fence and the
/// advanced deletion watermark.
async fn erase(f: &mut Fixture) -> Uuid {
    let job = Uuid::new_v4();
    let seq = f.fence.deletion_watermark + 1;
    sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id) VALUES($1,$2,$3,$4,$5)").bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(job).bind(seq).bind(f.record.lineage_id).execute(&f.pool).await.unwrap();
    sqlx::query("UPDATE memory_item_store_state SET deletion_watermark=$2 WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .bind(seq)
        .execute(&f.pool)
        .await
        .unwrap();
    f.fence.deletion_watermark = seq;
    job
}
async fn copies(f: &Fixture, text: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM memory_context_packs WHERE binding_id=$1 AND (payload::text LIKE $2 OR sources::text LIKE $2)")
        .bind(f.scope.binding_id)
        .bind(format!("%{text}%"))
        .fetch_one(&f.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_cached_pack_never_serves_a_corrected_or_erased_memory() {
    let mut f = fixture().await;
    let o = f.observation();
    let source = f.source(o.clone()).await;
    let mut q = memory(&f).await;
    q.source_id = Some(source);
    q.observation_id = Some(o.id);
    let first = f
        .context
        .compose(&f.scope, &f.fence, "cached", q.clone())
        .await
        .unwrap();
    assert_eq!(ids(&first), vec![f.record.id.clone()]);
    let deliver = |pack: &str| DeliveryRequest {
        pack_id: pack.into(),
        source_id: source,
        observation_id: o.id,
        surface: "prompt".into(),
        sequence: 0,
    };
    f.context
        .deliver(&f.scope, &f.fence, deliver(&first.pack_id))
        .await
        .unwrap();

    // Correction: the cached pack and its replay key stop serving revision 1.
    let second = correct(&f, &f.record.id, 1, "Synthetic durable fact, corrected").await;
    match f
        .context
        .compose(&f.scope, &f.fence, "cached", q.clone())
        .await
    {
        Ok(replayed) => assert!(!ids(&replayed).contains(&f.record.id), "{replayed:?}"),
        Err(e) => assert!(matches!(e, Error::Conflict | Error::Unavailable), "{e:?}"),
    }
    assert_eq!(
        f.context
            .inspect(&f.scope, &f.fence, &first.pack_id)
            .await
            .unwrap()["evidence_state"],
        "unavailable"
    );
    let mut later = deliver(&first.pack_id);
    later.sequence = 1;
    assert!(f.context.deliver(&f.scope, &f.fence, later).await.is_err());
    let current = f
        .context
        .compose(&f.scope, &f.fence, "after-correction", q.clone())
        .await
        .unwrap();
    assert_eq!(ids(&current), vec![second.clone()]);

    // Erasure: no pack, replay, delivery or new composition serves either revision.
    let job = erase(&mut f).await;
    for pack in [&first.pack_id, &current.pack_id] {
        assert_eq!(
            f.context.inspect(&f.scope, &f.fence, pack).await.unwrap()["evidence_state"],
            "unavailable"
        );
        let mut late = deliver(pack);
        late.sequence = 2;
        assert!(f.context.deliver(&f.scope, &f.fence, late).await.is_err());
    }
    if let Ok(replayed) = f
        .context
        .compose(&f.scope, &f.fence, "after-correction", q.clone())
        .await
    {
        assert!(ids(&replayed).is_empty(), "{replayed:?}");
    }
    let fresh = f
        .context
        .compose(&f.scope, &f.fence, "after-erasure", q)
        .await
        .unwrap();
    assert!(ids(&fresh).is_empty(), "{fresh:?}");
    use crate::memory::jobs::family::Family;
    for _ in 0..10 {
        if f.context
            .erase_batch(&f.scope, &f.fence, job)
            .await
            .unwrap()
        {
            break;
        }
    }
    assert!(f
        .context
        .verify_absent(&f.scope, &f.fence, job)
        .await
        .unwrap());
    // The subject echoes the fixture content, so copies are counted by id and
    // by the corrected text, which no subject contains.
    for copy in [f.record.id.as_str(), second.as_str(), "fact, corrected"] {
        assert_eq!(copies(&f, copy).await, 0, "{copy}");
    }
}

#[tokio::test]
async fn correction_or_erasure_during_composition_never_serves_the_old_revision() {
    let mut f = fixture().await;
    let q = memory(&f).await;
    let p = held(&mut f).await;
    let original = f.record.id.clone();
    let corrected = {
        let compose = f
            .context
            .compose(&f.scope, &f.fence, "in-flight", q.clone());
        let correction = async {
            tokio::time::timeout(Duration::from_secs(3), p.started.notified())
                .await
                .expect("composition reached the provider");
            let id = correct(&f, &original, 1, "Synthetic durable fact, corrected").await;
            p.release.notify_one();
            id
        };
        let (pack, id) = tokio::join!(compose, correction);
        match pack {
            Ok(pack) => assert!(!ids(&pack).contains(&original), "{pack:?}"),
            Err(e) => assert!(matches!(e, Error::Conflict | Error::Unavailable), "{e:?}"),
        }
        id
    };
    f.context.retrieval.provider = None;
    let current = f
        .context
        .compose(&f.scope, &f.fence, "after-race", q.clone())
        .await
        .unwrap();
    assert!(!ids(&current).contains(&original), "{current:?}");

    // A new subject, so composition asks the provider again instead of
    // reusing the query embedding of the first race.
    let p = hold(&mut f);
    let fence = f.fence.clone();
    let scope = f.scope.clone();
    let mut q = q;
    q.subject = TaskContextSubject::FreeText {
        text: "corrected synthetic durable fact".into(),
        path_hints: vec![],
    };
    let compose = f
        .context
        .compose(&scope, &fence, "erase-in-flight", q.clone());
    let pool = f.pool.clone();
    let lineage = f.record.lineage_id;
    let erasure = async {
        tokio::time::timeout(Duration::from_secs(3), p.started.notified())
            .await
            .expect("composition reached the provider");
        sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id) VALUES($1,$2,$3,$4,$5)").bind(scope.tenant_id).bind(scope.binding_id).bind(Uuid::new_v4()).bind(fence.deletion_watermark + 1).bind(lineage).execute(&pool).await.unwrap();
        sqlx::query("UPDATE memory_item_store_state SET deletion_watermark=$2 WHERE binding_id=$1")
            .bind(scope.binding_id)
            .bind(fence.deletion_watermark + 1)
            .execute(&pool)
            .await
            .unwrap();
        p.release.notify_one();
    };
    let (pack, ()) = tokio::join!(compose, erasure);
    if let Ok(pack) = pack {
        panic!("a pack composed across an erasure was published: {pack:?}");
    }
    f.fence.deletion_watermark += 1;
    // Every pack this binding still holds names the erased lineage.
    let packs: Vec<String> =
        sqlx::query_scalar("SELECT pack_id FROM memory_context_packs WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_all(&f.pool)
            .await
            .unwrap();
    for pack in packs {
        assert_eq!(
            f.context.inspect(&f.scope, &f.fence, &pack).await.unwrap()["evidence_state"],
            "unavailable"
        );
    }
    for copy in [original.as_str(), corrected.as_str(), "fact, corrected"] {
        assert_eq!(copies(&f, copy).await, 0, "{copy}");
    }
}

#[tokio::test]
async fn grant_revoked_while_composition_waits_on_the_provider_publishes_no_pack() {
    let mut f = fixture().await;
    let q = memory(&f).await;
    let p = held(&mut f).await;
    let compose = f
        .context
        .compose(&f.scope, &f.fence, "revoked-in-flight", q);
    let revoke = async {
        tokio::time::timeout(Duration::from_secs(3), p.started.notified())
            .await
            .expect("composition reached the provider");
        sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE id=$1")
            .bind(f.grant)
            .execute(&f.pool)
            .await
            .unwrap();
        p.release.notify_one();
    };
    let (pack, ()) = tokio::join!(compose, revoke);
    assert!(pack.is_err(), "a revoked grant received a pack: {pack:?}");
    let (packs, deliveries): (i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM memory_context_packs WHERE binding_id=$1),(SELECT count(*) FROM memory_context_deliveries d JOIN memory_context_packs p ON p.id=d.pack_id WHERE p.binding_id=$1)")
        .bind(f.scope.binding_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!((packs, deliveries), (0, 0));
}
