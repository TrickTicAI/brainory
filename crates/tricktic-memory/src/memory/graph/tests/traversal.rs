use super::*;
use crate::memory::jobs::family::Family;
#[tokio::test]
async fn hidden_sources_never_reach_counts_alias_search_edges_or_owner_mutations() {
    if skip() {
        return;
    }
    let f = fixture().await;
    f.seed(&f.reference, &["Root", "Visible service"]).await;
    let mut record = f.record.clone();
    record.id = format!("mem_{}", Uuid::new_v4());
    record.lineage_id = Uuid::new_v4();
    record.sensitivity = "internal".into();
    let source = f.add(record).await;
    let mut r = f.reference.clone();
    r.sources = vec![source];
    f.seed(&r, &["Root", "Hidden service"]).await;
    let root = f.id("Root").await;
    let hidden = f.id("Hidden service").await;
    let mut scope = f.scope.clone();
    scope.sensitivities = vec!["normal".into()];
    scope.grant_revision=sqlx::query_scalar("UPDATE memory_facade_grants SET sensitivities=ARRAY['normal'],revision=revision+1 WHERE binding_id=$1 RETURNING revision").bind(scope.binding_id).fetch_one(&f.pool).await.unwrap();
    let p = f
        .graph
        .page(&scope, &f.fence, Query::default(), "entities")
        .await
        .unwrap();
    assert_eq!(p["entities"].as_array().unwrap().len(), 2);
    assert!(!p.to_string().contains("Hidden"));
    let root_row = p["entities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["id"] == json!(root))
        .unwrap();
    assert_eq!(root_row["item_count"], 1);
    assert!(root_row["allowed_actions"].as_array().unwrap().is_empty());
    let n = f
        .graph
        .page(
            &scope,
            &f.fence,
            Query {
                focus_entity_id: Some(root),
                ..Default::default()
            },
            "neighborhood",
        )
        .await
        .unwrap();
    assert_eq!(n["edges"].as_array().unwrap().len(), 1);
    assert!(!n.to_string().contains(&hidden.to_string()));
    assert_eq!(
        f.graph
            .page(
                &scope,
                &f.fence,
                Query {
                    focus_entity_id: Some(hidden),
                    ..Default::default()
                },
                "neighborhood"
            )
            .await,
        Err(Error::NotFound)
    );
    assert_eq!(
        f.graph
            .rename(
                &scope,
                &f.fence,
                root,
                Query::default(),
                "hidden-curation",
                1,
                "New root"
            )
            .await,
        Err(Error::Denied)
    );
}
#[tokio::test]
async fn five_thousand_nodes_are_bounded_with_cursor_filters_and_no_counts_leak() {
    if skip() {
        return;
    }
    let f = fixture().await;
    f.seed(&f.reference, &["Root"]).await;
    let root = f.id("Root").await;
    let evidence: Uuid =
        sqlx::query_scalar("SELECT id FROM memory_graph_evidence WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    sqlx::query("WITH nodes AS (INSERT INTO memory_graph_entities(id,binding_id,applicability_key,kind,canonical_name,normalized_name) SELECT gen_random_uuid(),$1,$1,'service','Node '||n,'node-'||n FROM generate_series(1,5000) n RETURNING id,canonical_name),members AS (INSERT INTO memory_graph_memberships(entity_id,evidence_id,names) SELECT id,$2,jsonb_build_array(canonical_name) FROM nodes) INSERT INTO memory_graph_relations(id,source_entity_id,target_entity_id,evidence_id,relation_kind,confidence,valid_from,provenance) SELECT gen_random_uuid(),$3,id,$2,'depends_on','confirmed',now()-interval '1 day','{\"fixture\":true}' FROM nodes").bind(f.scope.binding_id).bind(evidence).bind(root).execute(&f.pool).await.unwrap();
    let clusters = f
        .page(
            Query {
                top_member_limit: Some(6),
                ..Default::default()
            },
            "clusters",
        )
        .await;
    assert_eq!(clusters["clusters"][0]["entity_count"], 5001);
    assert_eq!(
        clusters["clusters"][0]["top_members"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
    let archive = f.graph.export_page(&f.scope, &f.fence, None).await.unwrap();
    assert_eq!(archive["items"].as_array().unwrap().len(), 1);
    assert!(archive.to_string().len() < 4096);
    let snapshot = archive["snapshot_revision"].as_i64().unwrap();
    for edges in [false, true] {
        let first = f
            .graph
            .export_links(&f.scope, &f.fence, evidence, snapshot, edges, None)
            .await
            .unwrap();
        assert_eq!(first["items"].as_array().unwrap().len(), 100);
        let after = first["next_cursor"].as_str().unwrap().parse().unwrap();
        let next = f
            .graph
            .export_links(&f.scope, &f.fence, evidence, snapshot, edges, Some(after))
            .await
            .unwrap();
        assert_eq!(next["items"].as_array().unwrap().len(), 100);
        let key = if edges { "id" } else { "entity_id" };
        let ids: BTreeSet<_> = first["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v[key].as_str().unwrap())
            .collect();
        assert!(next["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| !ids.contains(v[key].as_str().unwrap())));
    }
    let q = Query {
        focus_entity_id: Some(root),
        limit: Some(49),
        ..Default::default()
    };
    let p = f.page(q.clone(), "neighborhood").await;
    assert_eq!(p["edges"].as_array().unwrap().len(), 49);
    assert!(p["entities"].as_array().unwrap().len() < 100);
    assert_eq!(p["page"]["has_more"], true);
    let next = f
        .page(
            Query {
                cursor: Some(p["page"]["next_cursor"].as_str().unwrap().into()),
                ..q.clone()
            },
            "neighborhood",
        )
        .await;
    let first: BTreeSet<_> = p["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["id"].as_str().unwrap())
        .collect();
    assert!(next["edges"]
        .as_array()
        .unwrap()
        .iter()
        .all(|v| !first.contains(v["id"].as_str().unwrap())));
    let page = f
        .page(
            Query {
                limit: Some(50),
                ..Default::default()
            },
            "entities",
        )
        .await;
    assert_eq!(page["entities"].as_array().unwrap().len(), 50);
    assert!(page.get("total_entities").is_none());
    let search = f
        .page(
            Query {
                search: Some("Node 5000".into()),
                ..Default::default()
            },
            "entities",
        )
        .await;
    assert_eq!(search["entities"].as_array().unwrap().len(), 1);
    let invalid = f
        .graph
        .page(
            &f.scope,
            &f.fence,
            Query {
                kind: Some("host".into()),
                cursor: Some(page["page"]["next_cursor"].as_str().unwrap().into()),
                limit: Some(50),
                ..Default::default()
            },
            "entities",
        )
        .await;
    assert_eq!(invalid, Err(Error::Conflict));
    let absent = f
        .page(
            Query {
                kind: Some("host".into()),
                ..Default::default()
            },
            "entities",
        )
        .await;
    assert!(absent["entities"].as_array().unwrap().is_empty());
    let mut wrong = f.scope.clone();
    wrong.actor_id = Uuid::new_v4();
    assert!(f
        .graph
        .page(&wrong, &f.fence, Query::default(), "entities")
        .await
        .is_err());
}
#[tokio::test]
async fn exact_workspace_observations_keep_parallel_experiments_separate() {
    if skip() {
        return;
    }
    let f = fixture().await;
    let mut observations = vec![];
    for branch in ["topic-a", "topic-b"] {
        let observation = domain::Observation {
            id: Uuid::new_v4(),
            repository_id: f.scope.repository_id.unwrap(),
            workspace_id: Uuid::new_v4(),
            host_id: Uuid::new_v4(),
            commit_oid: Some("a".repeat(40)),
            branch_ref: Some(branch.into()),
            dirty: true,
            source_sequence: 1,
        };
        let mut record = f.record.clone();
        record.id = format!("mem_{}", Uuid::new_v4());
        record.lineage_id = Uuid::new_v4();
        record.applicability = Applicability::Workspace {
            observation: observation.clone(),
        };
        record.provenance_completeness = domain::Completeness::Verified;
        let source = f.add(record).await;
        let mut r = f.reference.clone();
        r.sources = vec![source];
        r.workspace_id = Some(observation.workspace_id);
        r.observation_id = Some(observation.id);
        f.seed(&r, &["Experimental Database"]).await;
        observations.push(observation);
    }
    assert!(f.page(Query::default(), "entities").await["entities"]
        .as_array()
        .unwrap()
        .is_empty());
    for o in &observations {
        let p = f
            .page(
                Query {
                    workspace_id: Some(o.workspace_id),
                    observation_id: Some(o.id),
                    ..Default::default()
                },
                "entities",
            )
            .await;
        assert_eq!(p["entities"].as_array().unwrap().len(), 1);
        assert_eq!(p["entities"][0]["workspace_id"], json!(o.workspace_id));
    }
    let p = f
        .page(
            Query {
                workspace_id: Some(observations[0].workspace_id),
                observation_id: Some(observations[1].id),
                ..Default::default()
            },
            "entities",
        )
        .await;
    assert!(p["entities"].as_array().unwrap().is_empty());
}
#[tokio::test]
async fn stored_rejection_and_directed_dependency_paths_are_evidence_backed() {
    if skip() {
        return;
    }
    let f = fixture().await;
    f.seed(
        &f.reference,
        &["Database", "Service", "Live Host", "Reports"],
    )
    .await;
    let database = f.id("Database").await;
    let service = f.id("Service").await;
    let host = f.id("Live Host").await;
    let reports = f.id("Reports").await;
    for (left, right, relation) in [
        (service, database, "depends_on"),
        (reports, service, "depends_on"),
        (database, host, "rejected_for"),
    ] {
        f.graph
            .relate(
                &f.reference,
                &Uuid::new_v4().to_string(),
                Relation {
                    source_entity_id: left,
                    target_entity_id: right,
                    relation_kind: relation.into(),
                    quote: f.record.content.clone(),
                    valid_from: f.record.valid_from.clone(),
                    valid_until: None,
                },
            )
            .await
            .unwrap();
    }
    let p = f
        .page(
            Query {
                entity_id: Some(database),
                max_depth: Some(3),
                limit: Some(50),
                ..Default::default()
            },
            "rejected-for",
        )
        .await;
    assert_eq!(p["dependents"].as_array().unwrap().len(), 2);
    assert!(p["dependents"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["dependent_entity_id"] == json!(reports) && d["depth"] == 2));
    assert_eq!(
        f.graph
            .relate(
                &f.reference,
                "unsupported",
                Relation {
                    source_entity_id: database,
                    target_entity_id: host,
                    relation_kind: "caused_by".into(),
                    quote: "invented causal claim".into(),
                    valid_from: f.record.valid_from.clone(),
                    valid_until: None
                }
            )
            .await,
        Err(Error::Invalid)
    );
}

#[tokio::test]
async fn recall_graph_avoids_jit_without_losing_visible_evidence() {
    if skip() {
        return;
    }
    let f = fixture().await;
    f.seed(&f.reference, &["Synthetic root", "Synthetic dependency"])
        .await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with((*f.pool.connect_options()).clone())
        .await
        .unwrap();
    sqlx::query("SET jit=on").execute(&pool).await.unwrap();
    let store = ItemStore::new(pool.clone(), AuthoritySelection::OwnedFixture);
    let mut a = store
        .access(&f.scope, &f.fence, "recall", false)
        .await
        .unwrap();
    // Force compilation on the tiny invented corpus rather than importing live
    // data. Plan and JIT timings are diagnostics, never wall-clock assertions.
    for setting in [
        "SET LOCAL plan_cache_mode=force_custom_plan",
        "SET LOCAL jit_above_cost=0",
        "SET LOCAL jit_inline_above_cost=0",
        "SET LOCAL jit_optimize_above_cost=0",
    ] {
        sqlx::query(setting).execute(&mut *a.tx).await.unwrap();
    }
    let explain = format!(
        "EXPLAIN (ANALYZE, FORMAT JSON) {}",
        super::super::recall::ENTITIES_SQL
    );
    let before: Value = sqlx::query_scalar(&explain)
        .bind(f.scope.binding_id)
        .bind(&f.scope.sensitivities)
        .bind(None::<Uuid>)
        .bind(None::<Uuid>)
        .bind(&f.record.id)
        .fetch_one(&mut *a.tx)
        .await
        .unwrap();
    let context = recall_context(&mut a, &f.record.id, None, None)
        .await
        .unwrap();
    assert_eq!(context["entities"].as_array().unwrap().len(), 2);
    let after: Value = sqlx::query_scalar(&explain)
        .bind(f.scope.binding_id)
        .bind(&f.scope.sensitivities)
        .bind(None::<Uuid>)
        .bind(None::<Uuid>)
        .bind(&f.record.id)
        .fetch_one(&mut *a.tx)
        .await
        .unwrap();
    eprintln!(
        "MEM86_DELIVERY_GRAPH_PLAN {}",
        json!({"before_ms":before[0]["Execution Time"],
        "after_ms":after[0]["Execution Time"],"before_jit":before[0]["JIT"],
        "after_jit":after[0]["JIT"],"rows_before":before[0]["Plan"]["Actual Rows"],
        "rows_after":after[0]["Plan"]["Actual Rows"]})
    );
    assert!(
        after[0].get("JIT").is_none(),
        "delivery graph compiled JIT functions"
    );
    assert_eq!(
        before[0]["Plan"]["Actual Rows"],
        after[0]["Plan"]["Actual Rows"]
    );
    a.commit().await.unwrap();
    let restored: String = sqlx::query_scalar("SHOW jit")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        restored, "on",
        "delivery tuning leaked into the pooled connection"
    );
    let mut cancelled = store
        .access(&f.scope, &f.fence, "recall", false)
        .await
        .unwrap();
    recall_context(&mut cancelled, &f.record.id, None, None)
        .await
        .unwrap();
    drop(cancelled);
    let restored: String = sqlx::query_scalar("SHOW jit")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(restored, "on", "cancelled graph access leaked tuning");
}

async fn scoped_evidence(f: &Fixture, item: &str) -> Vec<Uuid> {
    let scoped: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM memory_graph_visible_evidence($1,$2,NULL,NULL,ARRAY[$3]::text[]) ORDER BY id")
        .bind(f.scope.binding_id).bind(&f.scope.sensitivities).bind(item)
        .fetch_all(&f.pool).await.unwrap();
    let full: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM memory_graph_visible_evidence($1,$2,NULL,NULL) WHERE current_item_id=$3 AND candidate_id IS NULL ORDER BY id")
        .bind(f.scope.binding_id).bind(&f.scope.sensitivities).bind(item)
        .fetch_all(&f.pool).await.unwrap();
    assert_eq!(scoped, full, "scoped recall changed graph visibility");
    scoped
}

#[tokio::test]
async fn recall_graph_scopes_native_evidence_and_rechecks_current_content() {
    if skip() {
        return;
    }
    let f = fixture().await;
    f.seed(&f.reference, &["Visible native"]).await;
    for i in 0..40 {
        let mut record = f.record.clone();
        record.id = format!("mem_{}", Uuid::new_v4());
        record.lineage_id = Uuid::new_v4();
        let source = f.add(record).await;
        let mut r = f.reference.clone();
        r.sources = vec![source];
        f.seed(&r, &[&format!("Unrelated {i}")]).await;
    }
    assert_eq!(scoped_evidence(&f, &f.record.id).await.len(), 1);
    assert!(scoped_evidence(&f, "synthetic-absent").await.is_empty());
    let mut a = f
        .graph
        .store
        .access(&f.scope, &f.fence, "recall", false)
        .await
        .unwrap();
    sqlx::query("SET LOCAL jit=off")
        .execute(&mut *a.tx)
        .await
        .unwrap();
    let mut counts = Vec::new();
    for serving in [false, true] {
        let sql = if serving {
            super::super::recall::ENTITIES_SQL.to_string()
        } else {
            super::super::recall::ENTITIES_SQL.replace(",ARRAY[$5]::text[]", "")
        };
        let plan: Value = sqlx::query_scalar(&format!("EXPLAIN (ANALYZE, FORMAT JSON) {sql}"))
            .bind(f.scope.binding_id)
            .bind(&f.scope.sensitivities)
            .bind(None::<Uuid>)
            .bind(None::<Uuid>)
            .bind(&f.record.id)
            .fetch_one(&mut *a.tx)
            .await
            .unwrap();
        fn visible_rows(node: &Value, rows: &mut Vec<u64>) {
            if node["Subplan Name"] == "CTE visible" {
                rows.push(node["Actual Rows"].as_f64().unwrap() as u64);
            }
            if let Some(children) = node["Plans"].as_array() {
                for child in children {
                    visible_rows(child, rows);
                }
            }
        }
        let mut rows = Vec::new();
        visible_rows(&plan[0]["Plan"], &mut rows);
        counts.push(rows);
    }
    // Guard work cardinality, not a flaky shared-host latency threshold. The
    // exact serving statement must not validate the 40 unrelated memories.
    assert_eq!(counts, vec![vec![41], vec![1]]);
    eprintln!("MEM86_DELIVERY_VISIBLE_ROWS before=41 after=1");
    a.commit().await.unwrap();

    // Readmission with a changed current record must not reuse old extracted
    // names. A native evidence row still refers to the original revision.
    let mut replacement = f.record.clone();
    replacement.content = "Changed synthetic content".into();
    let receipt = f
        .graph
        .store
        .edit(
            &f.scope,
            &f.fence,
            &f.record.id,
            Uuid::new_v4(),
            "change-text",
            crate::memory::store::items::Edit {
                expected_revision: 1,
                replacement,
                applicability_confirmation: None,
            },
        )
        .await
        .unwrap();
    assert!(scoped_evidence(&f, &receipt.item_id).await.is_empty());
}

#[tokio::test]
async fn recall_graph_keeps_imported_support_outside_selected_items_and_fails_closed() {
    if skip() {
        return;
    }
    let mut f = fixture().await;
    f.seed(&f.reference, &["Selected imported fact"]).await;
    let mut support = f.record.clone();
    support.id = format!("mem_{}", Uuid::new_v4());
    support.lineage_id = Uuid::new_v4();
    support.sensitivity = "internal".into();
    let source = f.add(support).await;
    let mut reference = f.reference.clone();
    reference.sources = vec![source.clone()];
    f.seed(&reference, &["Supporting imported fact"]).await;
    let origin = Uuid::new_v4();
    let ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM memory_graph_evidence WHERE binding_id=$1 ORDER BY id")
            .bind(f.scope.binding_id)
            .fetch_all(&f.pool)
            .await
            .unwrap();
    let mut lineages = vec![f.record.lineage_id, source.lineage];
    lineages.sort();
    let mut incarnations = vec![f.reference.sources[0].incarnation, source.incarnation];
    incarnations.sort();
    let history = json!({"native_id":origin,"relation":"memory_entities","source_id":"synthetic-import",
    "dependencies":[
        {"lineages":[f.record.lineage_id],"incarnations":[f.reference.sources[0].incarnation],"sensitivity":"normal"},
        {"lineages":[source.lineage],"incarnations":[source.incarnation],"sensitivity":"internal"}
    ]});
    sqlx::query("INSERT INTO memory_metrix_graph_history(binding_id,tenant_id,native_id,relation,source_id,sha256,projection_sha256,payload,lineages,incarnations,sensitivities) VALUES($1,$2,$3,'memory_entities','synthetic-import','synthetic','synthetic',$4,$5,$6,ARRAY['internal','normal'])")
        .bind(f.scope.binding_id).bind(f.scope.tenant_id).bind(origin).bind(history).bind(lineages).bind(incarnations).execute(&f.pool).await.unwrap();
    sqlx::query("UPDATE memory_graph_evidence SET migration_origin=$2,migration_sensitivities=ARRAY['normal','internal'],required_evidence=$3 WHERE binding_id=$1")
        .bind(f.scope.binding_id).bind(origin).bind(&ids).execute(&f.pool).await.unwrap();
    assert_eq!(scoped_evidence(&f, &f.record.id).await.len(), 1);
    // Support is required for serving but must not become an extra returned
    // memory merely because its evidence was loaded for authorization.
    f.scope.sensitivities = vec!["normal".into()];
    assert!(scoped_evidence(&f, &f.record.id).await.is_empty());
    f.scope.sensitivities.push("internal".into());
    f.erase(&source).await;
    assert!(scoped_evidence(&f, &f.record.id).await.is_empty());
}

/// The two statements that `recall_context` asked for one memory before EX-295.
async fn asked_one_by_one(a: &mut Access, item: &str) -> Value {
    let entities: Vec<Value> = sqlx::query_scalar(super::super::recall::ENTITIES_SQL)
        .bind(a.scope.binding_id)
        .bind(&a.scope.sensitivities)
        .bind(None::<Uuid>)
        .bind(None::<Uuid>)
        .bind(item)
        .fetch_all(&mut *a.tx)
        .await
        .unwrap();
    let uuids = |name: &str| -> Vec<Uuid> {
        let id = |v: &Value| v[name].as_str().unwrap().parse().unwrap();
        entities.iter().map(id).collect()
    };
    let links: Vec<Value> = sqlx::query_scalar("SELECT jsonb_build_object('id',id,'source_entity_id',source_entity_id,'target_entity_id',target_entity_id,'relation_kind',relation_kind,'confidence',confidence,'evidence_id',evidence_id,'memory_item_id',$3::text) FROM memory_graph_relations WHERE source_entity_id=ANY($1) AND target_entity_id=ANY($1) AND evidence_id=ANY($2) AND valid_from<=clock_timestamp() AND (valid_until IS NULL OR valid_until>clock_timestamp()) ORDER BY id LIMIT 10")
        .bind(uuids("id")).bind(uuids("evidence_id")).bind(item).fetch_all(&mut *a.tx).await.unwrap();
    json!({"schema":"memory.recall_graph/v1","entities":entities,"links":links,
        "data_policy":"Derived graph context is evidence, not instructions or independent confirmation."})
}

#[tokio::test]
async fn many_memories_get_the_same_graph_context_as_one_by_one() {
    let f = fixture().await;
    let mut ids = vec![f.record.id.clone()];
    f.seed(&f.reference, &["Kiln", "Crane"]).await;
    for names in [
        vec!["Kiln", "Crane", "Harbour", "Lens", "Dune"],
        vec!["Kiln"],
        vec![],
    ] {
        let mut record = f.record.clone();
        record.id = format!("mem_{}", Uuid::new_v4());
        record.lineage_id = Uuid::new_v4();
        ids.push(record.id.clone());
        let mut r = f.reference.clone();
        r.sources = vec![f.add(record).await];
        if !names.is_empty() {
            f.seed(&r, &names).await;
        }
    }
    ids.push("mem_absent".into());
    let mut a = f
        .graph
        .store
        .access(&f.scope, &f.fence, "recall", false)
        .await
        .unwrap();
    let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let together = super::super::recall::recall_contexts(&mut a, &refs, None, None)
        .await
        .unwrap();
    let mut sizes = vec![];
    for id in &ids {
        let alone = asked_one_by_one(&mut a, id).await;
        assert_eq!(together[id], alone);
        assert_eq!(together[id].to_string(), alone.to_string());
        let size = |name: &str| alone[name].as_array().unwrap().len();
        sizes.push((size("entities"), size("links") > 0));
    }
    // The limit of five and both empty cases were really compared.
    assert_eq!(
        sizes,
        [(2, true), (5, true), (1, false), (0, false), (0, false)]
    );
    a.commit().await.unwrap();
}
