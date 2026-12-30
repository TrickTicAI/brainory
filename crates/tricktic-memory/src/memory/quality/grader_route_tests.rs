//! Actual Settings HTTP route, temporary owner session, invented evidence only.
use super::*;

const AUDIT: &str = "/api/memory/v1/quality/grader-audit";

async fn samples(site: &Site, cookie: Option<&str>, binding: Uuid) -> Response {
    send(
        &site.router,
        with(
            request("GET", AUDIT, cookie, None),
            "x-memory-binding",
            &binding.to_string(),
        ),
    )
    .await
}

// Seed only the disposable test database, including the immutable delivered
// version and source-linked feedback. No judge/provider or live service runs.
async fn seed(site: &Site, count: usize, content: &str) -> (Uuid, String) {
    let pool = &site.authority.pool;
    let s = &site.scope;
    let mut record = crate::memory::domain::tests::record();
    record.content = content.into();
    record.sensitivity = "normal".into();
    record.applicability = crate::memory::domain::Applicability::Project {
        repository_id: s.repository_id.unwrap(),
    };
    sqlx::query("INSERT INTO memory_item_versions(tenant_id,binding_id,id,lineage_id,revision,recorded_from,created_at,is_latest,status,sensitivity,applicability_key,payload) VALUES($1,$2,$3,$4,1,now(),now(),true,'active','normal',$5,$6)")
        .bind(s.tenant_id).bind(s.binding_id).bind(&record.id).bind(record.lineage_id)
        .bind(s.repository_id).bind(json!(record)).execute(pool).await.unwrap();
    let source = Uuid::new_v4();
    let session = Uuid::new_v4();
    let admission = Uuid::new_v4();
    let handoff = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_capture_sources(id,binding_id,actor_id,session_id,host_id,workspace_id,repository_id,observation,agent,incarnation,lineage) VALUES($1,$2,$3,$4,$1,$1,$5,'{}','codex',$1,$1)")
        .bind(source).bind(s.binding_id).bind(s.actor_id).bind(session).bind(s.repository_id).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO memory_capture_admissions(id,source_id,generation,start_offset,end_offset,fence,scope,credential_id,observation,expires_at) VALUES($1,$2,$1,0,10,'{}',$3,$1,'{}',now()+interval '1 hour')")
        .bind(admission).bind(source).bind(json!(s)).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO memory_capture_handoffs(id,source_id,admission_id,generation,start_offset,end_offset,phase,payload) VALUES($1,$2,$3,$3,0,10,'final',$4)")
        .bind(handoff).bind(source).bind(admission).bind(json!({"handoff":{"summary":"Invented restore completed."}})).execute(pool).await.unwrap();
    for n in 0..count {
        let receipt = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,purpose,source_revision,selection,learning_allowed,hook,confirmed_at,emitted_positions,query_text,session_id) VALUES($1,$2,$3,'recall',1,$4,true,true,now(),ARRAY[1],$5,$6)")
            .bind(receipt).bind(s.binding_id).bind(s.actor_id)
            .bind(json!([{"id":record.id,"revision":1}])).bind(format!("Invented request {n}"))
            .bind(session).execute(pool).await.unwrap();
        sqlx::query("INSERT INTO memory_feedback(id,binding_id,tenant_id,receipt_id,item_id,item_revision,source,signal,score,actor_id,handoff_id) VALUES($1,$2,$3,$4,$5,1,'judged.v1',$6,0,$7,$8)")
            .bind(Uuid::new_v4()).bind(s.binding_id).bind(s.tenant_id).bind(receipt).bind(&record.id)
            .bind(["positive","negative","mixed"][n%3]).bind(s.actor_id).bind(handoff).execute(pool).await.unwrap();
    }
    (source, record.id)
}

#[tokio::test]
async fn settings_audit_caps_blinds_and_scopes_without_owner_writes() {
    let site = site(None).await;
    seed(&site, 24, "Invented advice").await;
    let session = owner(&site).await;
    let binding = site.scope.binding_id;
    assert_eq!(
        samples(&site, None, binding).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let response = samples(&site, Some(&session), binding).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let report = body(response).await;
    assert_eq!(report["contract"], "memory.grader-audit/v1");
    let cases = report["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 20);
    let ids: Vec<Uuid> = cases
        .iter()
        .map(|c| serde_json::from_value(c["id"].clone()).unwrap())
        .collect();
    for case in cases {
        assert!(case["owner_verdict"].is_null());
        assert!(case.get("signal").is_none());
        assert!(case.get("ai_verdict").is_none());
        assert_eq!(case["outcome"], "Invented restore completed.");
    }
    // The real selector interleaves original strata, rather than a positive-only sample.
    let strata: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT signal FROM memory_feedback WHERE id=ANY($1)")
            .bind(&ids)
            .fetch_all(&site.authority.pool)
            .await
            .unwrap();
    assert_eq!(strata.len(), 3);
    assert_eq!(
        body(samples(&site, Some(&session), binding).await).await,
        report
    );
    let other = super::site(None).await;
    seed(&other, 7, "Invented advice").await;
    assert_eq!(
        samples(&site, Some(&session), other.scope.binding_id)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_grader_reviews WHERE binding_id=$1")
            .bind(binding)
            .fetch_one(&site.authority.pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
    let unchanged: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_feedback WHERE binding_id=$1 AND source='judged.v1'",
    )
    .bind(binding)
    .fetch_one(&site.authority.pool)
    .await
    .unwrap();
    assert_eq!(unchanged, 24);
}

#[tokio::test]
async fn settings_audit_omits_unsafe_missing_excluded_and_erased_evidence() {
    // Each scenario starts with a fresh immutable delivered version.
    for field in ["query", "oversized", "outcome", "memory"] {
        let site = site(None).await;
        let secret = "Bearer sk-syntheticsecrettoken12345678901234567890";
        let (source, _) = seed(
            &site,
            7,
            if field == "memory" {
                secret
            } else {
                "Invented advice"
            },
        )
        .await;
        let session = owner(&site).await;
        let binding = site.scope.binding_id;
        let pool = &site.authority.pool;
        match field {
            "query" | "oversized" => {
                let value = if field == "oversized" {
                    "x".repeat(16001)
                } else {
                    secret.into()
                };
                sqlx::query(
                    "UPDATE memory_retrieval_receipts SET query_text=$2 WHERE binding_id=$1",
                )
                .bind(binding)
                .bind(value)
                .execute(pool)
                .await
                .unwrap();
            }
            "outcome" => {
                sqlx::query("UPDATE memory_capture_handoffs SET payload=jsonb_set(payload,'{handoff,summary}',$2) WHERE source_id=$1")
                    .bind(source).bind(json!(secret)).execute(pool).await.unwrap();
            }
            _ => {}
        }
        let response = samples(&site, Some(&session), binding).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(body(response).await["cases"], json!([]), "{field}");
    }
    let site = site(None).await;
    let (source, _) = seed(&site, 7, "Invented advice").await;
    let session = owner(&site).await;
    let binding = site.scope.binding_id;
    let pool = &site.authority.pool;
    assert_eq!(
        body(samples(&site, Some(&session), binding).await).await["cases"]
            .as_array()
            .unwrap()
            .len(),
        7
    );
    sqlx::query("UPDATE memory_capture_handoffs SET payload=jsonb_set(payload,'{handoff,summary}','null') WHERE source_id=$1").bind(source).execute(pool).await.unwrap();
    let missing = body(samples(&site, Some(&session), binding).await).await;
    assert_eq!(missing["cases"].as_array().unwrap().len(), 7);
    assert!(missing["cases"][0]["outcome"].is_null());
    for flag in ["excluded", "erased"] {
        sqlx::query("UPDATE memory_capture_sources SET excluded=$2,erased=$3 WHERE id=$1")
            .bind(source)
            .bind(flag == "excluded")
            .bind(flag == "erased")
            .execute(pool)
            .await
            .unwrap();
        assert_eq!(
            body(samples(&site, Some(&session), binding).await).await["cases"],
            json!([])
        );
    }
}
