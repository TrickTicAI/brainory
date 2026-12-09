use super::*;
#[tokio::test]
async fn contradictory_workspaces_never_share_cache_and_combined_claims_are_labeled() {
    let f = empty_fixture().await;
    let mut versions = vec![];
    let mut observations = vec![];
    for (i, content) in [
        "Synthetic feature is enabled",
        "Synthetic feature is disabled",
    ]
    .iter()
    .enumerate()
    {
        let observation = Observation {
            id: Uuid::new_v4(),
            workspace_id: Uuid::new_v4(),
            repository_id: f.scope.repository_id.unwrap(),
            host_id: Uuid::new_v4(),
            commit_oid: None,
            branch_ref: Some("refs/heads/same-name".into()),
            dirty: false,
            source_sequence: 1,
        };
        let mut r = f.record.clone();
        r.id = format!("mem_worktree_{i}");
        r.lineage_id = Uuid::new_v4();
        r.entity_id = Some("feature".into());
        r.attribute_key = Some("state".into());
        r.entity_label = Some("feature".into());
        r.content = content.to_string();
        r.applicability = Applicability::Workspace {
            observation: observation.clone(),
        };
        r.provenance_completeness = Completeness::Verified;
        let mut v = version(r);
        v.sources[0].id = format!("source-{i}");
        versions.push(v);
        observations.push(observation);
    }
    import(&f, versions).await.unwrap();
    for (i, o) in observations.iter().enumerate() {
        let q = Recall {
            workspace_id: Some(o.workspace_id),
            observation_id: Some(o.id),
            ..query()
        };
        let result = f
            .retrieval
            .recall(&f.scope, &f.fence, q.clone(), false)
            .await
            .unwrap();
        assert_eq!(result["cache_hit"], false);
        assert_eq!(result["items"].as_array().unwrap().len(), 1);
        assert_eq!(result["items"][0]["id"], format!("mem_worktree_{i}"));
        assert_eq!(
            f.retrieval
                .recall(&f.scope, &f.fence, q, false)
                .await
                .unwrap()["cache_hit"],
            true
        );
    }
    let q = Recall {
        workspace_id: Some(observations[0].workspace_id),
        observation_id: Some(Uuid::new_v4()),
        ..query()
    };
    assert_eq!(
        f.retrieval
            .recall(&f.scope, &f.fence, q, false)
            .await
            .unwrap()["items"],
        json!([])
    );
    let q = Recall {
        include_historical_workspaces: true,
        ..query()
    };
    let result = f
        .retrieval
        .recall(&f.scope, &f.fence, q, false)
        .await
        .unwrap();
    assert_eq!(result["items"].as_array().unwrap().len(), 2);
    assert_eq!(result["conflicts"].as_array().unwrap().len(), 1);
    assert_eq!(result["items"][0]["historical_workspace"], true);
}

struct Waiting {
    start: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}
#[async_trait::async_trait]
impl provider::Provider for Waiting {
    fn space(&self) -> ModelSpace {
        super::races::space()
    }
    fn cloud(&self) -> bool {
        false
    }
    async fn embed(&self, _: &str) -> std::result::Result<provider::Embedding, ()> {
        self.start.notify_one();
        self.release.notified().await;
        Ok(provider::Embedding {
            space: self.space(),
            vector: vec![1.0, 0.0],
        })
    }
    async fn rerank(
        &self,
        _: &str,
        _: &[provider::Document],
    ) -> std::result::Result<Vec<(String, f32)>, ()> {
        Err(())
    }
}
#[tokio::test]
async fn source_erasure_wins_against_inflight_provider_output() {
    use crate::memory::store::items::{family::Selector, Confirmation};
    let mut f = fixture().await;
    super::races::provider(&mut f, false, false).await;
    let start = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    f.retrieval.provider = Some(Arc::new(Waiting {
        start: start.clone(),
        release: release.clone(),
    }));
    let engine = f.retrieval.clone();
    let scope = f.scope.clone();
    let fence = f.fence.clone();
    let task = tokio::spawn(async move { engine.recall(&scope, &fence, query(), false).await });
    start.notified().await;
    let selector = Selector::Item {
        id: f.record.id.clone(),
    };
    let preview = f
        .store
        .preview_erasure(&f.scope, &f.fence, selector.clone())
        .await
        .unwrap();
    f.store
        .fence(
            &f.scope,
            &f.fence,
            selector,
            Confirmation {
                preview_id: preview.id,
                digest: preview.digest,
            },
            Uuid::new_v4(),
            1,
        )
        .await
        .unwrap();
    release.notify_one();
    assert_eq!(task.await.unwrap().unwrap_err(), Error::Conflict);
    f.fence.deletion_watermark = 1;
    assert!(f
        .retrieval
        .verify_derived_absent(&f.scope, &f.fence)
        .await
        .unwrap());
}
