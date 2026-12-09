//! Owned, versioned EX-02 routes. The core policy and grant gates still run.
use super::*;
pub(super) fn handles(path: &str) -> bool {
    path.ends_with("/scorecard")
        || super::standing::handles(path)
        || super::rules::handles(path)
        || super::chooser::handles(path)
        || path.ends_with("/recall-policy")
        || path.contains("/recall-policy/sources/")
        || path.contains("/scorecard/")
        || path.contains("/quality/")
        || path.ends_with("/quality")
        || path.contains("/feedback")
        || path.contains("/pointers")
        || path.contains("/procedures")
        || path.contains("/recall-cases")
        || path.ends_with("/recall-comparisons")
}
fn revision(r: &Dispatch) -> Result<i64, Failure> {
    let body = r.body["expected_revision"].as_i64();
    let header = r
        .expected_revision
        .as_ref()
        .map(|v| v.trim_matches('"').parse::<i64>())
        .transpose()
        .map_err(|_| Failure::invalid())?;
    if body.zip(header).is_some_and(|(a, b)| a != b) {
        return Err(Failure::changed());
    }
    body.or(header)
        .filter(|v| *v > 0)
        .ok_or_else(Failure::invalid)
}
pub(super) async fn dispatch(a: &Authority, r: Dispatch) -> Result<DispatchReply, Failure> {
    let path = r
        .path
        .strip_prefix("/api/v1/memory/")
        .or_else(|| r.path.strip_prefix("/api/memory/v1/"))
        .ok_or_else(Failure::invalid)?;
    let parts: Vec<_> = path.split('/').collect();
    let s = &r.scope;
    let f = &r.fence;
    let key = r.idempotency_key.as_deref().unwrap_or("");
    let operational = super::super::operational::Operational::new(a.store.clone());
    let quality = super::super::quality::Quality::new(a.store.clone());
    let feedback = super::super::feedback::Feedback::new(a.store.clone());
    let body = match (r.method.as_str(), parts.as_slice()) {
        (_, [part @ ("standing-default" | "standing-instructions")]) => {
            super::standing::dispatch(a, &r, part).await
        }
        (_, ["owner-rules", ..]) => Box::pin(super::rules::dispatch(a, &r, &parts)).await,
        (_, ["task-start-chooser"]) => super::chooser::dispatch(a, &r).await,
        ("GET", ["recall-policy"]) => {
            super::super::clients::Fleet::new(a.store.clone())
                .recall_policy(s, f)
                .await
        }
        ("PUT", ["recall-policy"]) => {
            super::super::clients::Fleet::new(a.store.clone())
                .configure_recall_policy(
                    s,
                    f,
                    r.expected_revision
                        .as_deref()
                        .ok_or_else(Failure::invalid)?
                        .trim_matches('"')
                        .parse()
                        .map_err(|_| Failure::invalid())?,
                    key,
                    serde_json::from_value(r.body.clone()).map_err(|_| Failure::invalid())?,
                )
                .await
        }
        ("GET", ["recall-policy", "sources", source]) => {
            super::super::clients::Fleet::new(a.store.clone())
                .source_recall_policy(s, f, source.parse().map_err(|_| Failure::invalid())?)
                .await
        }
        ("GET", ["scorecard", kind @ ("report" | "daily-summary")]) => {
            if r.query.as_ref().is_some_and(|q| !q.is_empty()) {
                return Err(Failure::invalid());
            }
            Ok(super::scorecard::report(a, s, f, *kind == "daily-summary").await?)
        }
        ("GET", ["scorecard"]) => {
            let mut days = 30;
            if let Some(query) = &r.query {
                let url = reqwest::Url::parse(&format!("http://fixture.invalid/?{query}"))
                    .map_err(|_| Failure::invalid())?;
                let params: Vec<_> = url.query_pairs().collect();
                if params.len() > 1 {
                    return Err(Failure::invalid());
                }
                for (k, v) in params {
                    if k != "days" {
                        return Err(Failure::invalid());
                    }
                    days = v.parse().map_err(|_| Failure::invalid())?;
                }
            }
            quality.scorecard(s, f, days).await
        }
        ("GET", ["quality", "benchmarks"]) => quality.benchmarks(s, f).await,
        ("POST", ["quality", "benchmarks"]) => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Freeze {
                version_id: Uuid,
            }
            let input: Freeze =
                serde_json::from_value(r.body.clone()).map_err(|_| Failure::invalid())?;
            quality.freeze_benchmark(s, f, input.version_id).await
        }
        ("POST", ["quality", "benchmarks", id, "runs"]) => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Replay {
                run_id: Uuid,
                setting: String,
            }
            let input: Replay =
                serde_json::from_value(r.body.clone()).map_err(|_| Failure::invalid())?;
            quality
                .replay_benchmark(
                    s,
                    f,
                    id.parse().map_err(|_| Failure::invalid())?,
                    input.run_id,
                    &input.setting,
                )
                .await
        }
        ("GET", ["quality"]) => quality.alarms(s, f).await,
        ("GET", ["quality", "causal-ab"]) => quality.causal_ab_settings(s, f, None).await,
        ("POST", ["quality", "causal-ab"]) => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Setting {
                enabled: bool,
                #[serde(default)]
                account_default: bool,
                #[serde(default = "default_share")]
                holdout_share: f64,
            }
            fn default_share() -> f64 {
                0.1
            }
            let setting: Setting =
                serde_json::from_value(r.body.clone()).map_err(|_| Failure::invalid())?;
            quality
                .causal_ab_configuration(
                    s,
                    f,
                    Some((setting.enabled, setting.holdout_share)),
                    setting.account_default,
                )
                .await
        }
        ("POST", ["quality", "causal-ab", "policy"]) => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Policy {
                expected_revision: i64,
                policy_version: String,
            }
            let policy: Policy =
                serde_json::from_value(r.body.clone()).map_err(|_| Failure::invalid())?;
            quality
                .causal_ab_policy(s, f, policy.expected_revision, &policy.policy_version)
                .await
        }
        ("POST", ["quality", "causal-ab", "session"]) => {
            quality
                .causal_ab_session(
                    s,
                    f,
                    serde_json::from_value(r.body["session_id"].clone())
                        .map_err(|_| Failure::invalid())?,
                )
                .await
        }
        ("POST", ["quality", "causal-ab", "outcomes"]) => {
            let outcome: super::super::quality::causal_ab::Outcome =
                serde_json::from_value(r.body.clone()).map_err(|_| Failure::invalid())?;
            let key = outcome
                .idempotency_key
                .clone()
                .unwrap_or_else(|| key.into());
            quality.causal_ab_outcome(s, f, &outcome, &key).await
        }
        ("POST", ["quality", "schedule"]) => {
            quality
                .configure(
                    s,
                    f,
                    r.body["enabled"].as_bool().ok_or_else(Failure::invalid)?,
                    r.body["interval_seconds"].as_i64().unwrap_or(86400),
                )
                .await
        }
        ("POST", ["quality", "evaluate"]) => quality.tick(s, f).await,
        ("GET", ["feedback", "calibration"]) => feedback.calibration(s, f, false).await,
        ("POST", ["feedback", "calibration"]) => feedback.calibration(s, f, true).await,
        ("POST", ["feedback", "archives", id, "restore"]) => {
            feedback.restore_archive(s, f, id, revision(&r)?, key).await
        }
        ("POST", ["feedback"]) => {
            feedback
                .explicit(
                    s,
                    f,
                    key,
                    serde_json::from_value(r.body.clone()).map_err(|_| Failure::invalid())?,
                )
                .await
        }
        ("POST", ["pointers" | "procedures"]) => {
            operational
                .create(
                    s,
                    f,
                    key,
                    if parts[0] == "pointers" {
                        "pointer"
                    } else {
                        "procedural"
                    },
                    serde_json::from_value(r.body.clone()).map_err(|_| Failure::invalid())?,
                )
                .await
        }
        ("GET", ["pointers"]) => operational.list(s, f, "pointer").await,
        ("GET", ["procedures"]) => operational.list(s, f, "procedural").await,
        ("POST", ["pointers", "hosts"]) => operational
            .allow_host(
                s,
                f,
                serde_json::from_value(r.body.clone()).map_err(|_| Failure::invalid())?,
            )
            .await
            .map(|_| json!({"configured":true})),
        ("GET", ["pointers", "commands"]) => operational.commands(s, f).await,
        ("POST", ["pointers", "commands", id]) => {
            operational
                .complete(
                    s,
                    f,
                    id.parse().map_err(|_| Failure::invalid())?,
                    serde_json::from_value(r.body["observations"].clone())
                        .map_err(|_| Failure::invalid())?,
                )
                .await
        }
        ("POST", ["pointers", id, "validations"]) => {
            operational
                .validate_pointer(s, f, id, key, revision(&r)?)
                .await
        }
        ("POST", ["pointers" | "procedures", id, "repair"]) => {
            operational
                .repair(s, f, id, key, revision(&r)?, r.body["definition"].clone())
                .await
        }
        ("POST", ["procedures", id, "outcomes"]) => {
            operational
                .outcome(
                    s,
                    f,
                    id,
                    key,
                    revision(&r)?,
                    r.body["outcome"].as_str().ok_or_else(Failure::invalid)?,
                    r.body["evidence"].clone(),
                )
                .await
        }
        ("POST", ["procedures", "references"]) => operational
            .reference(
                s,
                f,
                r.body["kind"].as_str().ok_or_else(Failure::invalid)?,
                r.body["id"].as_str().ok_or_else(Failure::invalid)?,
                r.body["revision"].as_str().ok_or_else(Failure::invalid)?,
                r.body["active"].as_bool().ok_or_else(Failure::invalid)?,
            )
            .await
            .map(|_| json!({"configured":true})),
        ("GET", ["quality", "grader-audit"]) => quality.grader_samples(s, f).await,
        ("POST", ["quality", "grader-audit", id]) => {
            quality
                .grade_sample(
                    s,
                    f,
                    key,
                    id.parse().map_err(|_| Failure::invalid())?,
                    r.body["verdict"].as_str().ok_or_else(Failure::invalid)?,
                )
                .await
        }
        ("GET", ["recall-cases"]) => quality.cases(s, f).await,
        // One case from the same visible, source-authorized list the page reads.
        ("GET", ["recall-cases", id]) => {
            let id = id.parse::<Uuid>().map_err(|_| Failure::invalid())?;
            let cases = quality.cases(s, f).await.map_err(failure)?;
            cases["cases"]
                .as_array()
                .and_then(|cases| cases.iter().find(|c| c["id"] == json!(id)))
                .cloned()
                .ok_or(Error::NotFound)
        }
        ("POST", ["recall-cases"]) => {
            quality
                .save_case_with_key(
                    s,
                    f,
                    key,
                    None,
                    0,
                    serde_json::from_value(r.body.clone()).map_err(|_| Failure::invalid())?,
                )
                .await
        }
        ("PATCH", ["recall-cases", id]) => {
            quality
                .save_case_with_key(
                    s,
                    f,
                    key,
                    Some(id.parse().map_err(|_| Failure::invalid())?),
                    revision(&r)?,
                    serde_json::from_value(r.body["case"].clone())
                        .map_err(|_| Failure::invalid())?,
                )
                .await
        }
        ("POST", ["recall-cases", id, "replays"]) => {
            quality
                .replay_case(
                    s,
                    f,
                    id.parse().map_err(|_| Failure::invalid())?,
                    revision(&r)?,
                    r.body["accept_approximate"].as_bool().unwrap_or(false),
                )
                .await
        }
        ("POST", ["recall-comparisons"]) => {
            let id = r.body["case_id"]
                .as_str()
                .and_then(|v| v.parse().ok())
                .ok_or_else(Failure::invalid)?;
            let first = quality
                .replay_case(s, f, id, revision(&r)?, false)
                .await
                .map_err(failure)?;
            let second = quality
                .current_case(s, f, id, revision(&r)?)
                .await
                .map_err(failure)?;
            Ok(json!({"exact":first,"current":second,"retrieval_only":true}))
        }
        _ => Err(Error::Unavailable),
    }
    .map_err(failure)?;
    Ok(DispatchReply {
        contract_version: ADAPTER_VERSION.into(),
        request_id: r.request_id,
        scope: r.scope,
        fence: r.fence,
        status: 200,
        receipt_id: body["receipt_id"].as_str().and_then(|v| v.parse().ok()),
        body,
        retry_after_seconds: None,
        download: None,
    })
}
