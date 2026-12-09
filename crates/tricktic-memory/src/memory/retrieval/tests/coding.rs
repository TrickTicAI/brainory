use super::*;

struct AblationProvider(std::sync::atomic::AtomicUsize);

#[async_trait::async_trait]
impl provider::Provider for AblationProvider {
    fn space(&self) -> ModelSpace {
        races::space()
    }
    fn cloud(&self) -> bool {
        false
    }
    async fn embed(&self, _: &str) -> std::result::Result<provider::Embedding, ()> {
        Ok(provider::Embedding {
            space: races::space(),
            vector: vec![1.0, 0.0],
        })
    }
    async fn rerank(
        &self,
        _: &str,
        docs: &[provider::Document],
    ) -> std::result::Result<Vec<(String, f32)>, ()> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(docs.iter().map(|d| (d.id.clone(), 12.0)).collect())
    }
}

#[tokio::test]
async fn no_reranker_ablation_preserves_diversity_cache_identity_and_revocation() {
    let mut f = fixture().await;
    for (id, suffix) in [
        ("duplicate", ""),
        ("distinct-a", " Independent synthetic policy A."),
        ("distinct-b", " Independent synthetic policy B."),
    ] {
        let mut r = f.record.clone();
        r.id = id.into();
        r.lineage_id = Uuid::new_v4();
        r.content.push_str(suffix);
        let mut v = version(r);
        v.sources[0].id = format!("source-{id}");
        import(&f, vec![v]).await.unwrap();
    }
    races::provider(&mut f, false, false).await;
    // Hold vector coverage fixed: missing vectors would test semantic admission,
    // not the effect of removing reranking or deferring repeated content.
    for id in ["duplicate", "distinct-a", "distinct-b"] {
        sqlx::query("INSERT INTO memory_retrieval_vectors(tenant_id,item_id,item_revision,model_space,embedding) VALUES($1,$2,1,$3,ARRAY[1.0,0.0]::double precision[])")
            .bind(f.scope.tenant_id).bind(id)
            .bind(serde_json::to_value(races::space()).unwrap())
            .execute(&f.pool).await.unwrap();
    }
    let spy = Arc::new(AblationProvider(Default::default()));
    f.retrieval.provider = Some(spy.clone());
    let mut q = query();
    q.budget.max_items = Some(3);
    q.rerank = Some(json!({"enabled":false}));
    let disabled = f
        .retrieval
        .recall(&f.scope, &f.fence, q.clone(), false)
        .await
        .unwrap();
    assert_eq!(disabled["semantic_available"], true);
    assert_eq!(disabled["cache_hit"], false);
    assert_eq!(spy.0.load(std::sync::atomic::Ordering::SeqCst), 0);
    let ids = disabled["memory_item_ids"].as_array().unwrap();
    assert_eq!(ids.len(), 3);
    assert!(ids.contains(&json!("distinct-a")) && ids.contains(&json!("distinct-b")));
    assert!(ids.contains(&json!(&f.record.id)) ^ ids.contains(&json!("duplicate")));

    let mut enabled = q.clone();
    enabled.rerank = Some(json!({"enabled":true}));
    let result = f
        .retrieval
        .recall(&f.scope, &f.fence, enabled, false)
        .await
        .unwrap();
    assert_eq!(
        result["cache_hit"], false,
        "ablation must not reuse enabled ranking"
    );
    assert_eq!(spy.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    let cached = f
        .retrieval
        .recall(&f.scope, &f.fence, q.clone(), false)
        .await
        .unwrap();
    assert_eq!(cached["cache_hit"], true);
    assert_eq!(cached["memory_item_ids"], disabled["memory_item_ids"]);
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=now() WHERE id=$1")
        .bind(f.grant)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(f
        .retrieval
        .recall(&f.scope, &f.fence, q, false)
        .await
        .is_err());
    assert_eq!(spy.0.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
#[ignore = "opt-in stage measurements: MEM92_PROFILE=1, synthetic providers only"]
async fn pipeline_stage_profile() {
    let mut f = fixture().await;
    let mut second = f.record.clone();
    second.id = "profile-second".into();
    second.lineage_id = Uuid::new_v4();
    second.content.push_str(" Independent synthetic policy.");
    let mut v = version(second);
    v.sources[0].id = "profile-second-source".into();
    import(&f, vec![v]).await.unwrap();
    races::provider(&mut f, false, false).await;
    for _ in 0..21 {
        sqlx::query("DELETE FROM memory_retrieval_cache WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .execute(&f.pool)
            .await
            .unwrap();
        let result = f
            .retrieval
            .recall(&f.scope, &f.fence, query(), true)
            .await
            .unwrap();
        assert_eq!(result["semantic_available"], true);
        assert_eq!(result["cache_hit"], false);
        assert!(!result["items"].as_array().unwrap().is_empty());
    }
}

#[tokio::test]
async fn coding_unicode_queries_keep_scope_and_honest_automatic_abstention() {
    let f = empty_fixture().await;
    for (id, title, body) in [
        (
            "unicode",
            "תיקון שגיאת הרשאות",
            "בדיקת הרשאות עבור מערכת זיכרון",
        ),
        (
            "symbol",
            "cache_key invalidation",
            "Cache key scope erasure policy",
        ),
        (
            "path",
            "src/cache.rs permission denied",
            "Handle error EACCES in src/cache.rs",
        ),
        (
            "wrong-path",
            "src/other.rs permission denied",
            "Handle error EACCES in src/other.rs",
        ),
        (
            "wrong-project",
            "project Metrix cache",
            "Metrix memory context",
        ),
    ] {
        let mut r = f.record.clone();
        r.id = id.into();
        r.lineage_id = Uuid::new_v4();
        r.title = title.into();
        r.summary = body.into();
        r.content = body.into();
        let mut v = version(r);
        v.sources[0].id = format!("source-{id}");
        import(&f, vec![v]).await.unwrap();
    }
    for (text, expected) in [
        ("בדיקת הרשאות", "unicode"),
        ("cacheKey invalidation", "symbol"),
        ("src/cache.rs EACCES", "path"),
    ] {
        let q = Recall {
            query: text.into(),
            budget: Budget {
                max_items: Some(1),
                ..Default::default()
            },
            ..query()
        };
        let result = f
            .retrieval
            .recall(&f.scope, &f.fence, q, false)
            .await
            .unwrap();
        assert_eq!(result["memory_item_ids"], json!([expected]), "{text}");
        assert_eq!(result["degraded"], true);
        assert!(result["degradation"].is_object());
    }
    for text in ["neutrino observatory", "?!", "project `quasar` unrelated"] {
        let result = f
            .retrieval
            .recall(
                &f.scope,
                &f.fence,
                Recall {
                    query: text.into(),
                    ..query()
                },
                false,
            )
            .await
            .unwrap();
        assert_eq!(result["memory_item_ids"], json!([]));
    }
    // Existing coverage/v1 contains no Unicode signal. Do not silently borrow
    // English calibration to deliver this previously unseen distribution.
    let q = Recall {
        query: "בדיקת הרשאות".into(),
        ..query()
    };
    assert_eq!(
        f.retrieval
            .recall(&f.scope, &f.fence, q, true)
            .await
            .unwrap()["memory_item_ids"],
        json!([])
    );
    let q = Recall {
        query: "cache invalidation".into(),
        query_source: Some("skip_conversation".into()),
        ..query()
    };
    assert_eq!(
        f.retrieval
            .recall(&f.scope, &f.fence, q, true)
            .await
            .unwrap()["memory_item_ids"],
        json!([])
    );
}

#[test]
fn exact_phrase_and_duplicate_diversity_preserve_scores_and_alternatives() {
    for (query, exact, other) in [
        (
            "cache_key invalidation",
            "cache_key invalidation",
            "invalidation cache_key",
        ),
        ("retry retry now", "retry retry now", "retry now"),
    ] {
        assert!(
            rank::memory_text_relevance_score(query, exact, "", "")
                > rank::memory_text_relevance_score(query, other, "", ""),
            "literal phrase {query} must retain symbols and repeated words"
        );
    }
    assert!(
        rank::memory_text_relevance_score("cache_key", "cache_key", "", "")
            > rank::memory_text_relevance_score("cache_key", "cache_key_suffix", "", "")
    );
    assert!(
        rank::memory_text_relevance_score("permission denied", "permission denied", "", "")
            > rank::memory_text_relevance_score("permission denied", "denied permission", "", "")
    );
    let mut records = Vec::new();
    let mut selected = Vec::new();
    let base = crate::memory::domain::tests::record();
    for (i, text) in ["first fact", "first fact", "second fact", "third fact"]
        .iter()
        .enumerate()
    {
        let mut record = base.clone();
        record.id = format!("item-{i}");
        record.summary = (*text).into();
        record.content = (*text).into();
        selected.push(Ranked {
            id: record.id.clone(),
            revision: 1,
            candidate: false,
            lexical: 1.0,
            semantic: None,
            rerank: None,
            score: 1.0,
        });
        records.push((record, None));
    }
    super::super::diversity::order(&mut selected, &records);
    assert_eq!(
        selected.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["item-0", "item-2", "item-3", "item-1"]
    );
    assert!(selected.iter().all(|r| r.score == 1.0));
    records[1].0.content = "First fact".into();
    selected.sort_by(|a, b| a.id.cmp(&b.id));
    super::super::diversity::order(&mut selected, &records);
    assert_eq!(
        selected.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["item-0", "item-1", "item-2", "item-3"],
        "case-sensitive claims are distinct"
    );
}
