use super::*;

async fn turn(f: &Fixture, words: &str) -> Reference {
    let text = format!("Earlier assistant: I changed\nthe labels.\nEarlier user: {words}");
    let (r, id) = f.capture_phase(&text, "final").await;
    sqlx::query("UPDATE memory_capture_sources SET binding_wide=true WHERE id=$1")
        .bind(id)
        .execute(&f.pool)
        .await
        .unwrap();
    r
}
fn choice(words: &str) -> Value {
    json!({"prefix":words,"subject":"label color","focus":"","replaces":false,"lifetime":"enduring"})
}
fn sentence_pointer(sentence: &str) -> Value {
    let mut row = choice(sentence);
    row["focus"] = json!(sentence);
    row["reach"] = json!("project");
    row
}
async fn automatic(f: &Fixture, choices: Value) {
    *f.fake.facts.lock().unwrap() = json!({"owner_corrections":choices,"facts":[]});
    let job = f
        .submit(Options {
            binding_applicability: true,
            ..Options::default()
        })
        .await;
    f.drain().await;
    assert_eq!(f.state(job).await.0, "succeeded");
}
async fn placed(f: &Fixture) -> Vec<(Uuid, Record)> {
    let rows:Vec<(Uuid,Value)>=sqlx::query_as("SELECT binding_id,payload FROM memory_item_versions WHERE is_latest AND status='active' AND payload#>>'{metadata,source}'='owner_correction' ORDER BY id")
        .fetch_all(&f.pool).await.unwrap();
    rows.into_iter()
        .map(|(b, v)| (b, serde_json::from_value(v).unwrap()))
        .collect()
}
async fn global_binding(f: &Fixture) -> Uuid {
    let global = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,scope_type,upstream_project_id) VALUES($1,$2,'global_user','fixture-owner')")
        .bind(global).bind(f.scope.tenant_id).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$4,$5,$6,false,now()+interval '30 days')")
        .bind(Uuid::new_v4()).bind(global).bind(f.scope.actor_id).bind(Uuid::new_v4()).bind(&f.scope.capabilities).bind(&f.scope.sensitivities).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode) VALUES($1,true,ARRAY[1,1,1],1,true,'learn')")
        .bind(global).execute(&f.pool).await.unwrap();
    global
}
async fn current(f: &Fixture) -> Vec<Record> {
    let rows:Vec<Value>=sqlx::query_scalar("SELECT payload FROM memory_item_versions WHERE is_latest AND status='active' AND payload#>>'{metadata,source}'='owner_correction'")
        .fetch_all(&f.pool).await.unwrap();
    rows.into_iter()
        .map(|v| serde_json::from_value(v).unwrap())
        .collect()
}

#[tokio::test]
async fn owner_corrections_recover_complete_replies_once_and_preserve_direct_turns() {
    if skip() {
        return;
    }
    let mut f = Fixture::new().await;
    global_binding(&f).await;
    let first = "Always use blue labels in the printed index.";
    let second = "Never apply the rule to labels for private drafts.";
    let reply = format!("The style in #17 is wrong. {first} {second}");
    let direct = "Use stable names for shared charts.";
    let conditional = "When a chart is shared always include its source date.";
    let other = format!("The chart is missing context. {conditional} Omit private names.");
    let text = format!("{reply}\nEarlier assistant: Done.\nEarlier user: {direct}\nEarlier assistant: Published.\nEarlier user: {other}");
    f.reference = turn(&f, &text).await;
    let mut extra = sentence_pointer(conditional);
    extra["subject"] = json!("shared chart dates");
    extra["lifetime"] = json!("conditional");
    let mut ordinary = choice(direct);
    ordinary["subject"] = json!("chart names");
    let mut ids = Vec::new();
    for _ in 0..2 {
        automatic(
            &f,
            json!([
                extra,
                sentence_pointer(second),
                ordinary,
                sentence_pointer(first)
            ]),
        )
        .await;
        let rows = placed(&f).await;
        assert_eq!(rows.len(), 3);
        for (words, action, index) in [
            (reply.as_str(), "I changed the labels.", 1),
            (direct, "Done.", 3),
            (other.as_str(), "Published.", 5),
        ] {
            let (binding, item) = rows
                .iter()
                .find(|(_, item)| item.content.starts_with(words))
                .unwrap();
            assert_eq!(*binding, f.scope.binding_id);
            assert_eq!(
                item.content,
                format!("{words}\n\nPrevious agent action: {action}")
            );
            assert_eq!(item.metadata["owner_correction"]["turn"], index);
            assert_eq!(
                item.metadata["owner_correction"]["handoff"],
                f.reference.sources[0].id
            );
            assert_eq!(item.revision, 1);
            ids.push(item.id.clone());
        }
    }
    assert_eq!(ids[..3], ids[3..]);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 2);
    // A recovered pointer cannot rewrite a previous subject.
    let reversal = "Never use blue labels in the printed index.";
    f.reference = turn(&f, &format!("The index changed. {reversal}")).await;
    automatic(&f, json!([sentence_pointer(reversal)])).await;
    let after = current(&f).await;
    assert_eq!(after.len(), 3);
    assert!(after.iter().all(|item| ids.contains(&item.id)));
}

#[tokio::test]
async fn owner_corrections_conflicts_and_undo_veto_sentence_recovery() {
    if skip() {
        return;
    }
    let mut f = Fixture::new().await;
    let sentence = "Always print the warning in black on yellow labels.";
    let words = format!("The contrast is too low. {sentence}");
    f.reference = turn(&f, &words).await;
    let mut row = sentence_pointer(sentence);
    let mut temp = row.clone();
    temp["lifetime"] = json!("temporary");
    for votes in [json!([temp, row]), json!([row, temp])] {
        automatic(&f, votes).await;
        assert!(current(&f).await.is_empty());
    }
    // An interior quote is not a historical plan pointer. The operator
    // still needs to pin the actual complete turn before applying it.
    row["handoff"] = json!(f.reference.sources[0].id);
    let run = Uuid::new_v4();
    let missing = prepare(&f, run, json!([row])).await;
    assert_eq!(missing[0]["expected"], "");
    row["prefix"] = json!(words);
    let plan = prepare(&f, run, json!([row])).await;
    assert_ne!(plan[0]["expected"], "");
    for expected in [1, 0] {
        let result = owner::run(&f.pool, "apply", run, plan.clone())
            .await
            .unwrap();
        assert_eq!(result["changes"].as_array().unwrap().len(), expected);
    }
    owner::run(&f.pool, "undo", run, Value::Null).await.unwrap();
    automatic(&f, json!([sentence_pointer(sentence)])).await;
    assert!(current(&f).await.is_empty());
}

#[tokio::test]
async fn owner_corrections_bypass_empty_writer_and_judge_and_preserve_versions() {
    if skip() {
        return;
    }
    let mut f = Fixture::new().await;
    let mut previous: Option<Record> = None;
    for words in [
        "Always use blue labels.",
        "Always use blue labels.",
        "Never use blue labels.",
    ] {
        f.reference = turn(&f, words).await;
        *f.fake.facts.lock().unwrap() = json!({"owner_corrections":[choice(words),choice(words),choice("I changed the labels.")],"facts":[]});
        let job = f
            .submit(Options {
                binding_applicability: true,
                ..Options::default()
            })
            .await;
        f.drain().await;
        assert_eq!(f.state(job).await.0, "succeeded");
        let mut rows = current(&f).await;
        assert_eq!(rows.len(), 1);
        let item = rows.remove(0);
        assert_eq!(
            item.content,
            format!("{words}\n\nPrevious agent action: I changed the labels.")
        );
        assert_eq!(
            item.applicability,
            Applicability::Project {
                repository_id: f.scope.repository_id.unwrap()
            }
        );
        if let Some(old) = previous {
            assert_eq!(item.lineage_id, old.lineage_id);
            assert_eq!(item.predecessor_id, Some(old.id));
            assert_eq!(item.revision, old.revision + 1);
        }
        previous = Some(item);
    }
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn owner_corrections_operator_undo_and_erasure_fences() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let words = "Never use red labels.";
    let r = turn(&f, words).await;
    let mut row = choice(words);
    row["handoff"] = json!(r.sources[0].id);
    let id = Uuid::new_v4();
    owner::run(&f.pool, "apply", id, json!([row]))
        .await
        .unwrap();
    assert_eq!(current(&f).await.len(), 1);
    owner::run(&f.pool, "undo", id, Value::Null).await.unwrap();
    assert!(current(&f).await.is_empty());
    assert!(owner::run(&f.pool, "undo", id, Value::Null).await.is_err());
    f.erase(r.sources[0].lineage, Some(r.sources[0].incarnation))
        .await;
    let erased = owner::run(&f.pool, "apply", Uuid::new_v4(), json!([row])).await;
    assert!(erased.is_err() || erased.unwrap()["changes"] == json!([]));
    assert!(current(&f).await.is_empty());
}

#[tokio::test]
async fn owner_corrections_apply_skips_a_handoff_that_aged_out_since_the_dry_run() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let old = entry(&f, "Never use grey labels.").await;
    let fresh = entry(&f, "Always use bold labels.").await;
    sqlx::query(
        "UPDATE memory_capture_handoffs SET created_at=now()-interval '31 days' WHERE id=$1",
    )
    .bind(old["handoff"].as_str().unwrap().parse::<Uuid>().unwrap())
    .execute(&f.pool)
    .await
    .unwrap();
    let result = owner::run(&f.pool, "apply", Uuid::new_v4(), json!([old, fresh]))
        .await
        .unwrap();
    assert_eq!(result["skipped"], json!(1));
    let rows = current(&f).await;
    assert_eq!(rows.len(), 1);
    assert!(rows[0].content.starts_with("Always use bold"));
}

async fn entry(f: &Fixture, words: &str) -> Value {
    let r = turn(f, words).await;
    let mut row = choice(words);
    row["handoff"] = json!(r.sources[0].id);
    row
}

#[tokio::test]
async fn owner_corrections_global_grant_and_project_theme() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let mut all = entry(&f, "In all projects, use compact labels.").await;
    all["reach"] = json!("everywhere");
    all["portable"] = json!(true);
    owner::run(&f.pool, "apply", Uuid::new_v4(), json!([all]))
        .await
        .unwrap();
    // EX-274: without a global grant a rule stays where it was said.
    let kept = placed(&f).await;
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].0, f.scope.binding_id);
    let global = global_binding(&f).await;
    sqlx::query("INSERT INTO memory_rule_themes(binding_id,name,description,position) VALUES($1,'Labels','UI labels',0)")
        .bind(global).execute(&f.pool).await.unwrap();
    let space = json!({"model":"fixture","dimensions":2,"revision":"rules"});
    sqlx::query("INSERT INTO memory_rule_theme_vectors(binding_id,name,model_space,embedding) VALUES($1,'Labels',$2,ARRAY[1.0,0.0])")
        .bind(global).bind(&space).execute(&f.pool).await.unwrap();
    let project = entry(&f, "Always label exports.").await;
    let mut temporary = entry(&f, "Just for now, hide the label.").await;
    temporary["lifetime"] = json!("temporary");
    owner::run(
        &f.pool,
        "apply",
        Uuid::new_v4(),
        json!([all, project, temporary]),
    )
    .await
    .unwrap();
    let records = current(&f).await;
    assert_eq!(records.len(), 2);
    for r in records {
        sqlx::query("INSERT INTO memory_retrieval_vectors(tenant_id,item_id,item_revision,model_space,embedding) VALUES($1,$2,$3,$4,ARRAY[1.0,0.0])")
            .bind(f.scope.tenant_id).bind(r.id).bind(r.revision).bind(&space).execute(&f.pool).await.unwrap();
        let binding:Uuid=sqlx::query_scalar("SELECT binding_id FROM memory_rule_current_tags WHERE lineage_id=$1 AND source='save' AND themes=ARRAY['Labels']")
            .bind(r.lineage_id).fetch_one(&f.pool).await.unwrap();
        if r.content.starts_with("In all projects") {
            assert_eq!(binding, global);
            assert_eq!(r.applicability, Applicability::OwnerPreference);
            assert!(!r.content.contains("I changed"));
        } else {
            assert_eq!(binding, f.scope.binding_id);
        }
    }
}

#[tokio::test]
async fn owner_corrections_undo_restores_prior_and_refuses_a_later_edit() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    let blue = entry(&f, "Always use blue labels.").await;
    owner::run(&f.pool, "apply", first, json!([blue]))
        .await
        .unwrap();
    let mut green = entry(&f, "Use green labels instead.").await;
    green["replaces"] = json!(true);
    owner::run(&f.pool, "apply", second, json!([green]))
        .await
        .unwrap();
    let changed = current(&f).await;
    assert_eq!(changed.len(), 1);
    assert!(changed[0].content.starts_with("Use green"));
    assert!(owner::run(&f.pool, "undo", first, Value::Null)
        .await
        .is_err());
    owner::run(&f.pool, "undo", second, Value::Null)
        .await
        .unwrap();
    let restored = current(&f).await;
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].revision, 3);
    assert!(restored[0].content.starts_with("Always use blue"));
}

#[tokio::test]
async fn owner_corrections_reversal_within_one_part_uses_source_order() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let first = "Always use purple labels.";
    let last = "Never use purple labels.";
    let r = turn(
        &f,
        &format!("{first}\nEarlier assistant: Changed.\nEarlier user: {last}"),
    )
    .await;
    let mut plan = Vec::new();
    for words in [first, last, first] {
        let mut row = choice(words);
        row["handoff"] = json!(r.sources[0].id);
        plan.push(row);
    }
    owner::run(&f.pool, "apply", Uuid::new_v4(), json!(plan))
        .await
        .unwrap();
    let rows = current(&f).await;
    assert_eq!(rows.len(), 1);
    assert!(rows[0].content.starts_with(last));
    assert!(rows[0].predecessor_id.is_some());
}

#[tokio::test]
async fn owner_corrections_working_style_moves_to_global_and_undo_restores_it() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let words = "Never hand me drafts to review, decide yourself.";
    let first = entry(&f, words).await;
    owner::run(&f.pool, "apply", Uuid::new_v4(), json!([first]))
        .await
        .unwrap();
    let before = placed(&f).await;
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].0, f.scope.binding_id);
    let global = global_binding(&f).await;
    // The same turn read again as working style, beside a rule that names
    // the project's own file and one that names a host: only the first moves.
    let mut style = first.clone();
    style["reach"] = json!("everywhere");
    style["portable"] = json!(true);
    let mut file = entry(&f, "Never edit the release notes in CHANGES.md by hand.").await;
    file["reach"] = json!("everywhere");
    file["portable"] = json!(true);
    let mut host = entry(
        &f,
        "Always deploy to the staging box first, on buildserver.",
    )
    .await;
    host["reach"] = json!("everywhere");
    host["portable"] = json!(true);
    let run = Uuid::new_v4();
    let result = owner::run(&f.pool, "apply", run, json!([style, file, host]))
        .await
        .unwrap();
    assert_eq!(result["global"], json!(1));
    assert_eq!(result["retired"], json!(1));
    let after = placed(&f).await;
    assert_eq!(after.len(), 3);
    let moved: Vec<_> = after.iter().filter(|(b, _)| *b == global).collect();
    assert_eq!(moved.len(), 1);
    let rule = &moved[0].1;
    assert_eq!(rule.applicability, Applicability::OwnerPreference);
    assert!(rule.content.starts_with(words));
    assert!(rule
        .content
        .ends_with("Previous agent action: Project context withheld"));
    assert!(!rule.extensions.contains_key("durable_instruction"));
    assert_eq!(rule.trust_tier, "derived_trusted");
    assert!(after
        .iter()
        .filter(|(b, _)| *b == f.scope.binding_id)
        .all(|(_, r)| !r.content.starts_with(words)));
    // The retired project copy is archived, never deleted.
    let archived:i64=sqlx::query_scalar("SELECT count(*) FROM memory_item_versions WHERE binding_id=$1 AND lineage_id=$2 AND is_latest AND status='archived'")
        .bind(f.scope.binding_id).bind(before[0].1.lineage_id).fetch_one(&f.pool).await.unwrap();
    assert_eq!(archived, 1);
    // Saying it again elsewhere keeps one global rule.
    let again = owner::run(&f.pool, "apply", Uuid::new_v4(), json!([first.clone()]))
        .await
        .unwrap();
    assert_eq!(again["changes"], json!([]));
    assert_eq!(placed(&f).await.len(), 3);
    owner::run(&f.pool, "undo", run, Value::Null).await.unwrap();
    let undone = placed(&f).await;
    assert!(undone.iter().all(|(b, _)| *b == f.scope.binding_id));
    let restored: Vec<_> = undone
        .iter()
        .filter(|(_, r)| r.lineage_id == before[0].1.lineage_id)
        .collect();
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].1.content, before[0].1.content);
    assert_eq!(restored[0].1.applicability, before[0].1.applicability);
}

#[tokio::test]
async fn owner_corrections_writer_reach_saves_working_style_globally() {
    if skip() {
        return;
    }
    let mut f = Fixture::new().await;
    let global = global_binding(&f).await;
    let style = "Report results in two lines, never a wall of text.";
    let local = "Always keep the export button on the right.";
    let named = "Never restart memory_worker without asking.";
    let unclear = "Do that again before you ask me.";
    f.reference = turn(
        &f,
        &format!("{style}\nEarlier assistant: Fine.\nEarlier user: {local}\nEarlier assistant: Ok.\nEarlier user: {named}\nEarlier assistant: Done.\nEarlier user: {unclear}"),
    )
    .await;
    let mut rows = vec![];
    // Working style needs both readings; a rule that needs its conversation
    // to be understood stays in the project.
    for (words, reach, portable) in [
        (style, "everywhere", true),
        (local, "project", false),
        (unclear, "everywhere", true),
        (named, "everywhere", true),
        (unclear, "everywhere", false),
    ] {
        let mut row = choice(words);
        row["reach"] = json!(reach);
        row["portable"] = json!(portable);
        rows.push(row);
    }
    *f.fake.facts.lock().unwrap() = json!({"owner_corrections":rows,"facts":[]});
    let job = f
        .submit(Options {
            binding_applicability: true,
            ..Options::default()
        })
        .await;
    f.drain().await;
    assert_eq!(f.state(job).await.0, "succeeded");
    let saved = placed(&f).await;
    assert_eq!(saved.len(), 4);
    for (binding, r) in saved {
        let everywhere = r.content.starts_with(style);
        assert_eq!(binding == global, everywhere, "{}", r.content);
        assert_eq!(
            r.applicability == Applicability::OwnerPreference,
            everywhere
        );
    }
}

async fn prepare(f: &Fixture, id: Uuid, mut rows: Value) -> Value {
    let pins = owner::run(&f.pool, "prepare", id, rows.clone())
        .await
        .unwrap();
    assert_eq!(
        rows.as_array().unwrap().len(),
        pins.as_array().unwrap().len()
    );
    for (index, row) in rows.as_array_mut().unwrap().iter_mut().enumerate() {
        row["expected"] = pins[index].clone();
    }
    rows
}

fn portable(mut entry: Value) -> Value {
    entry["reach"] = json!("everywhere");
    entry["portable"] = json!(true);
    entry
}

#[tokio::test]
async fn owner_corrections_scope_requires_two_votes_and_no_local_qualifier() {
    let f = Fixture::new().await;
    global_binding(&f).await;
    let old = entry(&f, "In all projects, ask before merging.").await;
    let mut partial = entry(&f, "For every project, keep reports brief.").await;
    partial["reach"] = json!("everywhere");
    let mut veto = portable(entry(&f, "Global rule: speak plainly.").await);
    veto["reach"] = json!("project");
    let mut malformed = portable(entry(&f, "Use short sentences in all projects.").await);
    malformed["reach"] = json!("Everywhere");
    let restricted = portable(entry(&f, "Do not apply this in all projects.").await);
    let plan = json!([old, partial, veto, malformed, restricted]);
    let result = owner::run(&f.pool, "apply", Uuid::new_v4(), plan)
        .await
        .unwrap();
    assert_eq!(result["global"], 0);
    assert_eq!(placed(&f).await.len(), 5);
}

#[tokio::test]
async fn owner_corrections_move_skips_changed_erased_and_superseded_but_applies_fresh() {
    let f = Fixture::new().await;
    global_binding(&f).await;
    let old = entry(&f, "Always answer in one line.").await;
    let reversal = entry(&f, "Never answer in one line.").await;
    let sensitive = entry(&f, "Give short answers.").await;
    let changed = entry(&f, "Never ask about a routine decision.").await;
    let erased = entry(&f, "Always review carefully.").await;
    let fresh = entry(&f, "Keep reports brief.").await;
    let original = Uuid::new_v4();
    owner::run(
        &f.pool,
        "apply",
        original,
        json!([old, reversal, sensitive, changed, erased, fresh]),
    )
    .await
    .unwrap();
    assert_eq!(placed(&f).await.len(), 5);
    let run = Uuid::new_v4();
    let choices = json!([
        portable(old),
        portable(sensitive),
        portable(changed.clone()),
        portable(erased.clone()),
        portable(fresh)
    ]);
    // The old identity can remain on a version with stricter sensitivity.
    let before = current(&f)
        .await
        .into_iter()
        .find(|t| t.content.starts_with("Give short answers."))
        .unwrap();
    let mut after = before.clone();
    after.id = format!("mem_{}", Uuid::new_v4());
    after.predecessor_id = Some(before.id.clone());
    after.revision += 1;
    after.recorded_from = formatted(write::now_after(Some(&before)).unwrap());
    after.created_at = after.recorded_from.clone();
    after.sensitivity = "sensitive".into();
    let mut tx = f.pool.begin().await.unwrap();
    let sources = write::sources_of(&mut tx, &f.reference, &before.id)
        .await
        .unwrap();
    write::succeed(&mut tx, &f.reference, &before, &after, &sources)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let plan = prepare(&f, run, choices).await;
    let newer = entry(&f, changed["prefix"].as_str().unwrap()).await;
    owner::run(&f.pool, "apply", Uuid::new_v4(), json!([newer]))
        .await
        .unwrap();
    sqlx::query("UPDATE memory_capture_sources SET erased=true WHERE id=(SELECT source_id FROM memory_capture_handoffs WHERE id=$1)")
        .bind(erased["handoff"].as_str().unwrap().parse::<Uuid>().unwrap()).execute(&f.pool).await.unwrap();
    let result = owner::run(&f.pool, "apply", run, plan.clone())
        .await
        .unwrap();
    assert_eq!(result["skipped"], 2);
    assert_eq!(result["global"], 1);
    assert_eq!(result["retired"], 1);
    let active = placed(&f).await;
    assert_eq!(active.len(), 5);
    assert!(active
        .iter()
        .all(|(b, t)| (*b == f.scope.binding_id) != t.content.starts_with("Keep reports brief.")));
    for id in [run, Uuid::new_v4()] {
        let repeat = owner::run(&f.pool, "apply", id, plan.clone())
            .await
            .unwrap();
        assert_eq!(repeat["changes"], json!([]));
    }
    owner::run(&f.pool, "undo", run, Value::Null).await.unwrap();
    assert!(placed(&f)
        .await
        .iter()
        .all(|(b, _)| *b == f.scope.binding_id));
}

#[tokio::test]
async fn owner_corrections_changed_turn_with_the_same_prefix_is_skipped() {
    let f = Fixture::new().await;
    global_binding(&f).await;
    let mut row = portable(entry(&f, "Always keep reports short.").await);
    row["prefix"] = json!("Always keep reports");
    row["turn_sha256"] = json!("wrong");
    let id = Uuid::new_v4();
    let plan = prepare(&f, id, json!([row])).await;
    let result = owner::run(&f.pool, "apply", id, plan).await.unwrap();
    assert_eq!(result["skipped"], 1);
    assert!(placed(&f).await.is_empty());
}

#[tokio::test]
async fn owner_corrections_numbered_pointers_require_the_right_user_and_exact_quote() {
    if skip() {
        return;
    }
    let mut f = Fixture::new().await;
    global_binding(&f).await;
    let rule = "Always print the production labels in dark teal.";
    let reply = format!(
        "{} {rule} Except on draft boxes.",
        "The draft looked fine. ".repeat(24).trim()
    );
    let direct = "Use a neutral border on every cover.";
    let text = format!("Show me the sample.\nEarlier assistant: Here it is.\nEarlier user: {reply}\nEarlier assistant: Done.\nEarlier user: {direct}");
    f.reference = turn(&f, &text).await;
    let mut row = sentence_pointer(rule);
    row["message"] = json!("2");
    let mut exact = sentence_pointer(direct);
    exact["message"] = json!("3");
    exact["subject"] = json!("cover borders");
    let mut invalid = vec![sentence_pointer(rule)];
    for (key, value) in [
        ("message", json!("1")),
        ("message", json!("02")),
        ("message", json!("")),
        (
            "focus",
            json!("Always print the production labels in dark Teal."),
        ),
        ("lifetime", json!("temporary")),
        ("reach", json!("everywhere")),
        ("portable", json!(true)),
        ("replaces", json!(true)),
    ] {
        let mut bad = row.clone();
        bad[key] = value;
        invalid.push(bad);
    }
    let mut wrong = exact.clone();
    wrong["message"] = json!("1");
    invalid.push(wrong);
    let mut wrong = exact.clone();
    wrong["focus"] = json!("Done.");
    invalid.push(wrong);
    for bad in invalid {
        automatic(&f, json!([bad])).await;
        assert!(current(&f).await.is_empty());
    }
    let mut historical = exact.clone();
    historical["handoff"] = json!(f.reference.sources[0].id);
    assert!(
        owner::run(&f.pool, "prepare", Uuid::new_v4(), json!([historical]))
            .await
            .is_err()
    );

    let mut conflict = row.clone();
    conflict["lifetime"] = json!("temporary");
    automatic(&f, json!([row, conflict])).await;
    assert!(current(&f).await.is_empty());
    for _ in 0..2 {
        automatic(&f, json!([row, row, exact])).await;
        let saved = placed(&f).await;
        assert_eq!(saved.len(), 2);
        assert!(saved
            .iter()
            .all(|(binding, item)| *binding == f.scope.binding_id && item.revision == 1));
        let item = &saved
            .iter()
            .find(|(_, item)| item.content.starts_with(&reply))
            .unwrap()
            .1;
        assert_eq!(
            item.content,
            format!("{reply}\n\nPrevious agent action: Here it is.")
        );
        assert_eq!(item.metadata["owner_correction"]["turn"], 3);
        assert!(saved
            .iter()
            .any(|(_, item)| item.content.starts_with(direct)));
    }
}

#[tokio::test]
async fn owner_corrections_short_reply_preserves_cursor_exceptions() {
    if skip() {
        return;
    }
    let mut f = Fixture::new().await;
    let rule = "Never rewind to recover old requests from a cursor.";
    let reply = format!("We lost the original messages. {rule} Only fill a missing request from unsent turns. If neither remains leave both slots empty.");
    f.reference = turn(&f, &format!("Check the rebrief.\nEarlier assistant: I filled the slots from history.\nEarlier user: {reply}")).await;
    let mut row = sentence_pointer(rule);
    row["subject"] = json!("old cursor requests");
    automatic(&f, json!([row])).await;
    let saved = current(&f).await;
    assert_eq!(saved.len(), 1);
    assert_eq!(
        saved[0].content,
        format!("{reply}\n\nPrevious agent action: I filled the slots from history.")
    );
}
