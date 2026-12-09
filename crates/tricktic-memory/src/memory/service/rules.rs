//! EX-184: the owner's routes for rules by theme, on the account's own
//! (global) memory.
//!
//! `GET /owner-rules` shows the setting, the theme list, how many rules carry
//! themes, and every merged section with whether it needs review.
//! `PUT /owner-rules/setting` is the one switch. `GET /owner-rules/rules` is
//! the read-only list a backfill starts from. `POST /owner-rules/backfill`
//! applies an owner-reviewed list and returns a receipt;
//! `POST /owner-rules/receipts/{id}/revert` undoes it. `POST
//! /owner-rules/sections/{id}` accepts (with the owner's edits), rejects or
//! withdraws a merged section. An accepted section is an owner-designated
//! standing instruction, so it reaches task starts only through the
//! standing brief and its existing checks.
use super::*;
use crate::memory::domain::Record;
use crate::memory::retrieval::rules::{self, Member, Theme, EVERY};
use crate::memory::store::items::{Access, Edit};
use memory_protocol::memory::standing::FIELD;
use std::collections::{BTreeSet, HashMap};

pub const VERSION: &str = "memory.owner-rules/v1";
/// Rules per backfill request; a longer list goes in several requests.
const MAX_TAGS: usize = 1000;
const MAX_SECTIONS: usize = 8;
const MAX_LIST: i64 = 200;

pub(super) fn handles(path: &str) -> bool {
    path.ends_with("/owner-rules") || path.contains("/owner-rules/")
}

fn owner_global(s: &Scope) -> Result<(), Error> {
    if s.actor_kind != ActorKind::Owner || s.scope_type != "global_user" {
        return Err(Error::Denied);
    }
    Ok(())
}

/// Current owner rules of this memory; standing instructions are excluded.
const RULES: &str = "FROM memory_item_versions v WHERE v.tenant_id=$1 AND v.binding_id=$2 AND v.is_latest AND v.status='active' \
    AND v.recorded_until IS NULL AND v.payload IS NOT NULL AND v.sensitivity=ANY($3) \
    AND v.payload#>>'{applicability,kind}'='owner_preference' AND NOT v.payload ? 'durable_instruction' \
    AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=v.tenant_id AND f.lineage_id=v.lineage_id)";

async fn setting_view(a: &mut Access) -> Result<Value, Error> {
    let setting = rules::data_setting(a).await?;
    Ok(match setting {
        Some(s) => json!({"enabled":s.enabled,"max_bytes":s.max_bytes,"revision":s.revision}),
        None => json!({"enabled":false,"max_bytes":rules::MAX_BYTES,"revision":0}),
    })
}

/// Each member lineage's current active revision, if it still has one.
async fn current_revisions(a: &mut Access, lineages: &[Uuid]) -> Result<HashMap<Uuid, i64>, Error> {
    let rows: Vec<(Uuid, i64)> = sqlx::query_as(&format!(
        "SELECT v.lineage_id,v.revision {RULES} AND v.lineage_id=ANY($4)"
    ))
    .bind(a.scope.tenant_id)
    .bind(a.scope.binding_id)
    .bind(&a.scope.sensitivities)
    .bind(lineages)
    .fetch_all(&mut *a.tx)
    .await?;
    Ok(rows.into_iter().collect())
}

/// id, lineage, revision, payload, current themes and source, the save path's proposal.
type ListedRule = (
    String,
    Uuid,
    i64,
    Value,
    Option<Vec<String>>,
    Option<String>,
    Option<Vec<String>>,
);

#[derive(sqlx::FromRow)]
struct SectionRow {
    id: Uuid,
    name: String,
    theme: Option<String>,
    state: String,
    proposed_text: Option<String>,
    members: Value,
    accepted_members: Option<Value>,
    item_lineage: Option<Uuid>,
    erased_member: bool,
    revision: i64,
}
const SECTION: &str = "SELECT id,name,theme,state,proposed_text,members,accepted_members,item_lineage,erased_member,revision FROM memory_rule_sections";

fn members(v: &Value) -> Vec<Member> {
    serde_json::from_value(v.clone()).unwrap_or_default()
}

async fn section_view(a: &mut Access, row: SectionRow) -> Result<Value, Error> {
    let accepted = row.state == "accepted";
    let list = members(if accepted {
        row.accepted_members.as_ref().unwrap_or(&row.members)
    } else {
        &row.members
    });
    let lineages: Vec<Uuid> = list.iter().map(|m| m.lineage_id).collect();
    let current = current_revisions(a, &lineages).await?;
    let reasons = rules::review_reasons(&list, &current, row.erased_member);
    let mut new_rules = 0i64;
    if let Some(theme) = &row.theme {
        new_rules = sqlx::query_scalar(&format!(
            "SELECT count(*) {RULES} AND EXISTS(SELECT 1 FROM memory_rule_current_tags t WHERE t.binding_id=v.binding_id AND t.lineage_id=v.lineage_id AND $4=ANY(t.themes)) AND NOT v.lineage_id=ANY($5)"
        ))
        .bind(a.scope.tenant_id)
        .bind(a.scope.binding_id)
        .bind(&a.scope.sensitivities)
        .bind(theme)
        .bind(&lineages)
        .fetch_one(&mut *a.tx)
        .await?;
    }
    let mut item = Value::Null;
    if let Some(lineage) = row.item_lineage {
        let found: Option<(String, i64, Value)> = sqlx::query_as("SELECT v.id,v.revision,v.payload FROM memory_item_versions v WHERE v.tenant_id=$1 AND v.binding_id=$2 AND v.lineage_id=$3 AND v.is_latest AND v.status='active' AND v.payload IS NOT NULL AND v.sensitivity=ANY($4) AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=v.tenant_id AND f.lineage_id=v.lineage_id)")
            .bind(a.scope.tenant_id).bind(a.scope.binding_id).bind(lineage).bind(&a.scope.sensitivities)
            .fetch_optional(&mut *a.tx).await?;
        if let Some((id, revision, payload)) = found {
            item = json!({"id":id,"revision":revision,"text":payload["content"],
                "designated":payload.get(FIELD).is_some_and(|d| !d.is_null())});
        }
    }
    let needs_review = accepted && (!reasons.is_empty() || new_rules > 0);
    Ok(
        json!({"id":row.id,"name":row.name,"theme":row.theme,"state":row.state,
        "proposed_text":row.proposed_text,"members":list.len(),"revision":row.revision,
        "item":item,"needs_review":needs_review,"withheld":row.erased_member,
        "review_reasons":reasons,"new_rules":new_rules}),
    )
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SettingInput {
    enabled: bool,
    max_bytes: i32,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TagInput {
    lineage_id: Uuid,
    revision: i64,
    themes: Vec<String>,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SectionInput {
    name: String,
    #[serde(default)]
    theme: Option<String>,
    text: String,
    members: Vec<Member>,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Backfill {
    #[serde(default)]
    vocabulary: Option<Vec<Theme>>,
    #[serde(default)]
    tags: Vec<TagInput>,
    #[serde(default)]
    sections: Vec<SectionInput>,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SectionAction {
    action: String,
    expected_revision: i64,
    #[serde(default)]
    text: Option<String>,
    /// EX-203, accept only: the member rules (lineages) the accepted text
    /// still merges, a subset of the section's rules. The others go back to
    /// their own themes; accepting again with every rule restores them.
    #[serde(default)]
    members: Option<Vec<Uuid>>,
    /// EX-203, accept only: the theme the section stands for, from the
    /// owner's list, or `null` for none.
    #[serde(default)]
    theme: Option<Value>,
}
impl SectionAction {
    /// The theme to store: `None` keeps the section's, `Some(None)` clears it.
    fn theme(&self) -> Result<Option<Option<String>>, Error> {
        match &self.theme {
            None => Ok(None),
            Some(Value::Null) => Ok(Some(None)),
            Some(Value::String(t)) if rules::valid_name(t) => Ok(Some(Some(t.clone()))),
            Some(_) => Err(Error::Invalid),
        }
    }
}

impl Authority {
    async fn rules_access(&self, s: &Scope, f: &Fence, write: bool) -> Result<Access, Error> {
        owner_global(s)?;
        self.store
            .access(s, f, "memory.manage_content", write)
            .await
    }

    pub(super) async fn owner_rules(&self, s: &Scope, f: &Fence) -> Result<Value, Error> {
        let mut a = self.rules_access(s, f, false).await?;
        let setting = setting_view(&mut a).await?;
        let themes = rules::data_vocabulary(&mut a).await?;
        let joined = RULES.replacen(
            "FROM memory_item_versions v",
            "FROM memory_item_versions v LEFT JOIN memory_rule_current_tags t ON t.binding_id=v.binding_id AND t.lineage_id=v.lineage_id",
            1,
        );
        let (total, tagged, save, reviewed, every): (i64, i64, i64, i64, i64) = sqlx::query_as(&format!(
            "SELECT count(*),count(t.lineage_id),count(*) FILTER (WHERE t.source='save'),count(*) FILTER (WHERE t.source<>'save'),count(*) FILTER (WHERE $4=ANY(t.themes)) {joined}"
        ))
        .bind(a.scope.tenant_id)
        .bind(a.scope.binding_id)
        .bind(&a.scope.sensitivities)
        .bind(EVERY)
        .fetch_one(&mut *a.tx)
        .await?;
        let rows: Vec<SectionRow> = sqlx::query_as(&format!(
            "{SECTION} WHERE binding_id=$1 AND state IN ('proposed','accepted') ORDER BY created_at,id LIMIT 32"
        ))
        .bind(a.scope.binding_id)
        .fetch_all(&mut *a.tx)
        .await?;
        let mut sections = vec![];
        for row in rows {
            sections.push(section_view(&mut a, row).await?);
        }
        a.commit().await?;
        Ok(json!({"version":VERSION,"setting":setting,"themes":themes,
            "rules":{"total":total,"tagged":tagged,"untagged":total-tagged,"by_save":save,"reviewed":reviewed,"every_task":every},
            "sections":sections,
            "limits":{"max_rules":rules::MAX_RULES,"max_rerank_calls":rules::MAX_RERANK_CALLS,"floor":rules::FLOOR}}))
    }

    pub(super) async fn configure_owner_rules(
        &self,
        s: &Scope,
        f: &Fence,
        revision: i64,
        key: &str,
        input: SettingInput,
    ) -> Result<Value, Error> {
        if revision < 0 || !(512..=rules::MAX_BYTES as i32).contains(&input.max_bytes) {
            return Err(Error::Invalid);
        }
        let mut a = self.rules_access(s, f, true).await?;
        let digest = a.request_mac(&json!({"operation":"configure_owner_rules",
            "revision":revision,"enabled":input.enabled,"max_bytes":input.max_bytes}))?;
        if let Some(saved) = a.replay_effect(key, &digest).await? {
            a.commit().await?;
            return Ok(saved);
        }
        let changed = if revision == 0 {
            sqlx::query("INSERT INTO memory_rule_settings(binding_id,enabled,max_bytes) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
                .bind(s.binding_id).bind(input.enabled).bind(input.max_bytes)
                .execute(&mut *a.tx).await?.rows_affected()
        } else {
            sqlx::query("UPDATE memory_rule_settings SET enabled=$2,max_bytes=$3,revision=revision+1,updated_at=clock_timestamp() WHERE binding_id=$1 AND revision=$4")
                .bind(s.binding_id).bind(input.enabled).bind(input.max_bytes).bind(revision)
                .execute(&mut *a.tx).await?.rows_affected()
        };
        if changed != 1 {
            return Err(Error::Conflict);
        }
        let result = json!({"version":VERSION,"setting":setting_view(&mut a).await?});
        let result = a.save_effect(key, &digest, vec![], result).await?;
        a.commit().await?;
        Ok(result)
    }

    /// Read-only: current rules with their themes and the save path's
    /// proposal. Holds rule text; the backfill tool writes it only to a
    /// private file.
    pub(super) async fn owner_rule_list(
        &self,
        s: &Scope,
        f: &Fence,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Value, Error> {
        let mut a = self.rules_access(s, f, false).await?;
        let rows: Vec<ListedRule> =
            sqlx::query_as(&format!(
                "SELECT v.id,v.lineage_id,v.revision,v.payload,t.themes,t.source,\
                 (SELECT memory_rule_vector_themes(v.binding_id,e.embedding,e.model_space) FROM memory_retrieval_vectors e JOIN memory_retrieval_config c ON c.binding_id=v.binding_id AND c.model_space=e.model_space WHERE e.tenant_id=v.tenant_id AND e.item_id=v.id AND e.item_revision=v.revision LIMIT 1) \
                 {} AND ($4::text IS NULL OR v.id>$4) ORDER BY v.id LIMIT $5",
                RULES.replacen(
                    "FROM memory_item_versions v",
                    "FROM memory_item_versions v LEFT JOIN memory_rule_current_tags t ON t.binding_id=v.binding_id AND t.lineage_id=v.lineage_id",
                    1
                )
            ))
            .bind(a.scope.tenant_id)
            .bind(a.scope.binding_id)
            .bind(&a.scope.sensitivities)
            .bind(after)
            .bind(limit.clamp(1, MAX_LIST) + 1)
            .fetch_all(&mut *a.tx)
            .await?;
        let more = rows.len() as i64 > limit.clamp(1, MAX_LIST);
        let mut items = vec![];
        for (id, lineage, revision, payload, themes, source, proposed) in
            rows.into_iter().take(limit.clamp(1, MAX_LIST) as usize)
        {
            let Ok(record) = serde_json::from_value::<Record>(payload) else {
                continue;
            };
            if a.authorize_record(&record).is_err() {
                continue;
            }
            items.push(json!({"id":id,"lineage_id":lineage,"revision":revision,
                "title":record.title,"summary":record.summary,"content":record.content,
                "themes":themes,"source":source,"proposed_themes":proposed}));
        }
        a.commit().await?;
        let next = more
            .then(|| {
                items
                    .last()
                    .and_then(|i| i["id"].as_str().map(str::to_owned))
            })
            .flatten();
        Ok(json!({"version":VERSION,"items":items,"next":next}))
    }

    /// Apply one owner-reviewed list: an optional new theme list, themes per
    /// rule, and proposed sections. Rules changed since the list was made are
    /// skipped and named in the receipt.
    pub(super) async fn owner_rule_backfill(
        &self,
        s: &Scope,
        f: &Fence,
        key: &str,
        input: Backfill,
    ) -> Result<Value, Error> {
        if input.tags.len() > MAX_TAGS
            || input.sections.len() > MAX_SECTIONS
            || input
                .vocabulary
                .as_ref()
                .is_some_and(|v| !rules::valid_vocabulary(v))
        {
            return Err(Error::Invalid);
        }
        for section in &input.sections {
            if !rules::valid_name(&section.name)
                || section.text.trim().is_empty()
                || section.text.len() > 4000
                || section.members.is_empty()
                || section.members.len() > 200
            {
                return Err(Error::Invalid);
            }
        }
        let mut a = self.rules_access(s, f, true).await?;
        let digest = a.request_mac(&json!({"operation":"owner_rule_backfill",
            "vocabulary":input.vocabulary,
            "tags":input.tags.iter().map(|t| json!([t.lineage_id,t.revision,t.themes])).collect::<Vec<_>>(),
            "sections":input.sections.iter().map(|x| json!([x.name,x.theme,x.text,x.members])).collect::<Vec<_>>()}))?;
        if let Some(saved) = a.replay_effect(key, &digest).await? {
            a.commit().await?;
            return Ok(saved);
        }
        let receipt = Uuid::new_v4();
        let mut summary = json!({"vocabulary":null,"tagged":0,"skipped":[],"sections":0});
        if let Some(vocabulary) = &input.vocabulary {
            let current = rules::data_vocabulary(&mut a).await?;
            let mut changed = 0;
            for old in &current {
                if !vocabulary.contains(old) {
                    sqlx::query("UPDATE memory_rule_themes SET retired_at=clock_timestamp(),retired_by=$3 WHERE binding_id=$1 AND name=$2 AND retired_at IS NULL")
                        .bind(s.binding_id).bind(&old.name).bind(receipt).execute(&mut *a.tx).await?;
                    sqlx::query(
                        "DELETE FROM memory_rule_theme_vectors WHERE binding_id=$1 AND name=$2",
                    )
                    .bind(s.binding_id)
                    .bind(&old.name)
                    .execute(&mut *a.tx)
                    .await?;
                    changed += 1;
                }
            }
            for (position, theme) in vocabulary.iter().enumerate() {
                if !current.contains(theme) {
                    sqlx::query("INSERT INTO memory_rule_themes(binding_id,name,description,position,receipt_id) VALUES($1,$2,$3,$4,$5)")
                        .bind(s.binding_id).bind(&theme.name).bind(&theme.description).bind(position as i32).bind(receipt)
                        .execute(&mut *a.tx).await?;
                    changed += 1;
                } else {
                    sqlx::query("UPDATE memory_rule_themes SET position=$3 WHERE binding_id=$1 AND name=$2 AND retired_at IS NULL")
                        .bind(s.binding_id).bind(&theme.name).bind(position as i32).execute(&mut *a.tx).await?;
                }
            }
            summary["vocabulary"] = json!({"themes":vocabulary.len(),"changed":changed});
        }
        let names: BTreeSet<String> = rules::data_vocabulary(&mut a)
            .await?
            .into_iter()
            .map(|t| t.name)
            .collect();
        let lineages: Vec<Uuid> = input.tags.iter().map(|t| t.lineage_id).collect();
        let current = current_revisions(&mut a, &lineages).await?;
        let mut tagged = 0;
        let mut skipped = vec![];
        let mut seen = BTreeSet::new();
        for tag in &input.tags {
            let reason = if !seen.insert(tag.lineage_id) {
                Some("duplicate")
            } else if tag.themes.is_empty()
                || tag.themes.len() > 4
                || tag.themes.iter().any(|t| !names.contains(t))
                || tag.themes.iter().collect::<BTreeSet<_>>().len() != tag.themes.len()
            {
                Some("unknown_theme")
            } else {
                match current.get(&tag.lineage_id) {
                    None => Some("not_a_current_rule"),
                    Some(r) if *r != tag.revision => Some("changed_since_listed"),
                    _ => None,
                }
            };
            if let Some(reason) = reason {
                skipped.push(json!({"lineage_id":tag.lineage_id,"reason":reason}));
                continue;
            }
            sqlx::query("INSERT INTO memory_rule_tags(tenant_id,binding_id,lineage_id,item_revision,themes,source,receipt_id) VALUES($1,$2,$3,$4,$5,'backfill',$6)")
                .bind(s.tenant_id).bind(s.binding_id).bind(tag.lineage_id).bind(tag.revision).bind(&tag.themes).bind(receipt)
                .execute(&mut *a.tx).await?;
            tagged += 1;
        }
        summary["tagged"] = json!(tagged);
        summary["skipped"] = json!(skipped);
        let mut proposed = vec![];
        for section in &input.sections {
            if section.theme.as_ref().is_some_and(|t| !names.contains(t)) {
                return Err(Error::Invalid);
            }
            let id = Uuid::new_v4();
            sqlx::query("INSERT INTO memory_rule_sections(id,tenant_id,binding_id,name,theme,state,proposed_text,members,receipt_id) VALUES($1,$2,$3,$4,$5,'proposed',$6,$7,$8)")
                .bind(id).bind(s.tenant_id).bind(s.binding_id).bind(&section.name).bind(&section.theme)
                .bind(&section.text).bind(json!(section.members)).bind(receipt)
                .execute(&mut *a.tx).await?;
            proposed.push(id);
        }
        summary["sections"] = json!(proposed.len());
        sqlx::query("INSERT INTO memory_rule_receipts(id,binding_id,actor_id,kind,summary) VALUES($1,$2,$3,'backfill',$4)")
            .bind(receipt).bind(s.binding_id).bind(s.actor_id).bind(&summary)
            .execute(&mut *a.tx).await?;
        let result = json!({"version":VERSION,"rules_receipt_id":receipt,"summary":summary,"section_ids":proposed});
        let result = a.save_effect(key, &digest, vec![], result).await?;
        a.commit().await?;
        Ok(result)
    }

    /// Undo one backfill: its tags and themes are retired (kept as history),
    /// themes it retired come back, and its proposed sections are withdrawn.
    /// An accepted section stays: withdrawing it is the owner's own step.
    pub(super) async fn owner_rule_revert(
        &self,
        s: &Scope,
        f: &Fence,
        key: &str,
        receipt: Uuid,
    ) -> Result<Value, Error> {
        let mut a = self.rules_access(s, f, true).await?;
        let digest = a.request_mac(&json!({"operation":"owner_rule_revert","receipt":receipt}))?;
        if let Some(saved) = a.replay_effect(key, &digest).await? {
            a.commit().await?;
            return Ok(saved);
        }
        let found: Option<bool> = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_rule_receipts x WHERE x.reverts=r.id) FROM memory_rule_receipts r WHERE r.id=$1 AND r.binding_id=$2 AND r.kind='backfill'")
            .bind(receipt).bind(s.binding_id).fetch_optional(&mut *a.tx).await?;
        match found {
            None => return Err(Error::NotFound),
            Some(true) => return Err(Error::Conflict),
            Some(false) => {}
        }
        let tags = sqlx::query("UPDATE memory_rule_tags SET retired_at=clock_timestamp() WHERE binding_id=$1 AND receipt_id=$2 AND retired_at IS NULL")
            .bind(s.binding_id).bind(receipt).execute(&mut *a.tx).await?.rows_affected();
        let added = sqlx::query("UPDATE memory_rule_themes SET retired_at=clock_timestamp() WHERE binding_id=$1 AND receipt_id=$2 AND retired_at IS NULL")
            .bind(s.binding_id).bind(receipt).execute(&mut *a.tx).await?.rows_affected();
        let restored = sqlx::query("UPDATE memory_rule_themes t SET retired_at=NULL,retired_by=NULL WHERE t.binding_id=$1 AND t.retired_by=$2 AND NOT EXISTS(SELECT 1 FROM memory_rule_themes c WHERE c.binding_id=t.binding_id AND c.name=t.name AND c.retired_at IS NULL)")
            .bind(s.binding_id).bind(receipt).execute(&mut *a.tx).await?.rows_affected();
        if added + restored > 0 {
            sqlx::query("DELETE FROM memory_rule_theme_vectors WHERE binding_id=$1")
                .bind(s.binding_id)
                .execute(&mut *a.tx)
                .await?;
        }
        let sections = sqlx::query("UPDATE memory_rule_sections SET state='withdrawn',revision=revision+1,decided_at=clock_timestamp() WHERE binding_id=$1 AND receipt_id=$2 AND state='proposed'")
            .bind(s.binding_id).bind(receipt).execute(&mut *a.tx).await?.rows_affected();
        let summary = json!({"tags_retired":tags,"themes_retired":added,"themes_restored":restored,"sections_withdrawn":sections});
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_rule_receipts(id,binding_id,actor_id,kind,summary,reverts) VALUES($1,$2,$3,'revert',$4,$5)")
            .bind(id).bind(s.binding_id).bind(s.actor_id).bind(&summary).bind(receipt)
            .execute(&mut *a.tx).await?;
        let result =
            json!({"version":VERSION,"rules_receipt_id":id,"reverts":receipt,"summary":summary});
        let result = a.save_effect(key, &digest, vec![], result).await?;
        a.commit().await?;
        Ok(result)
    }

    /// The owner's decision on one merged section. Accepting saves the text
    /// (the owner's edit, or the proposal) as an owner-designated standing
    /// instruction; accepting an accepted section again records the owner's
    /// review of its changed rules. Withdrawing removes the designation.
    pub(super) async fn owner_rule_section(
        &self,
        r: &Dispatch,
        key: &str,
        id: Uuid,
        input: SectionAction,
    ) -> Result<Value, Error> {
        let (s, f) = (&r.scope, &r.fence);
        if key.is_empty() || key.len() > 100 {
            return Err(Error::Invalid);
        }
        let mut a = self.rules_access(s, f, false).await?;
        let digest = a.request_mac(&json!({"operation":"owner_rule_section","id":id,
            "action":input.action,"revision":input.expected_revision,"text":input.text,
            "members":input.members,"theme":input.theme}))?;
        if let Some(saved) = a.replay_effect(key, &digest).await? {
            a.commit().await?;
            return Ok(saved);
        }
        let row: SectionRow = sqlx::query_as(&format!("{SECTION} WHERE binding_id=$1 AND id=$2"))
            .bind(s.binding_id)
            .bind(id)
            .fetch_optional(&mut *a.tx)
            .await?
            .ok_or(Error::NotFound)?;
        if row.revision != input.expected_revision {
            return Err(Error::Conflict);
        }
        let list = members(&row.members);
        let lineages: Vec<Uuid> = list.iter().map(|m| m.lineage_id).collect();
        let current = current_revisions(&mut a, &lineages).await?;
        let theme = input.theme()?;
        if let Some(Some(theme)) = &theme {
            if !rules::data_vocabulary(&mut a)
                .await?
                .iter()
                .any(|t| &t.name == theme)
            {
                return Err(Error::Invalid);
            }
        }
        a.commit().await?;
        if input.action != "accept" && (input.members.is_some() || input.theme.is_some()) {
            return Err(Error::Invalid);
        }
        // The rules the accepted text merges: all, or the owner's subset.
        let chosen: Option<BTreeSet<Uuid>> =
            input.members.as_ref().map(|m| m.iter().copied().collect());
        if chosen
            .as_ref()
            .is_some_and(|c| c.is_empty() || !c.iter().all(|l| lineages.contains(l)))
        {
            return Err(Error::Invalid);
        }
        let (state, item_lineage, accepted) = match (input.action.as_str(), row.state.as_str()) {
            ("reject", "proposed") => ("rejected", None, None),
            ("accept", "proposed" | "accepted") => {
                let text = input
                    .text
                    .clone()
                    .or(row.proposed_text.clone())
                    .filter(|t| !t.trim().is_empty() && t.len() <= 4000)
                    .ok_or(Error::Invalid)?;
                // The rules as they are now, which is what the owner reviewed.
                let accepted: Vec<Member> = list
                    .iter()
                    .filter(|m| chosen.as_ref().is_none_or(|c| c.contains(&m.lineage_id)))
                    .filter_map(|m| {
                        current.get(&m.lineage_id).map(|r| Member {
                            lineage_id: m.lineage_id,
                            revision: *r,
                        })
                    })
                    .collect();
                // Boxed: the owner's save, approval and designation nest deeply.
                let lineage =
                    Box::pin(self.designate_section(r, key, &row, &text, accepted.len())).await?;
                ("accepted", Some(lineage), Some(accepted))
            }
            ("withdraw", "accepted") => {
                if let Some(lineage) = row.item_lineage {
                    Box::pin(self.withdraw_section(r, key, lineage)).await?;
                }
                ("withdrawn", row.item_lineage, None)
            }
            _ => return Err(Error::Invalid),
        };
        let mut a = self.rules_access(s, f, true).await?;
        // A subset keeps the section's full list, so accepting again with
        // every rule restores it (EX-203); the theme changes only when given.
        let stored = if chosen.is_some() {
            None
        } else {
            accepted.as_ref().map(|m| json!(m))
        };
        let changed = sqlx::query("UPDATE memory_rule_sections SET state=$3,item_lineage=coalesce($4,item_lineage),accepted_members=coalesce($5,accepted_members),members=coalesce($7,members),theme=CASE WHEN $8 THEN $9 ELSE theme END,erased_member=CASE WHEN $3='accepted' THEN false ELSE erased_member END,proposed_text=CASE WHEN $3='accepted' THEN NULL ELSE proposed_text END,revision=revision+1,decided_at=clock_timestamp() WHERE binding_id=$1 AND id=$2 AND revision=$6")
            .bind(s.binding_id).bind(id).bind(state).bind(item_lineage).bind(accepted.as_ref().map(|m| json!(m))).bind(row.revision)
            .bind(stored).bind(theme.is_some()).bind(theme.clone().flatten())
            .execute(&mut *a.tx).await?.rows_affected();
        if changed != 1 {
            return Err(Error::Conflict);
        }
        let row: SectionRow = sqlx::query_as(&format!("{SECTION} WHERE binding_id=$1 AND id=$2"))
            .bind(s.binding_id)
            .bind(id)
            .fetch_one(&mut *a.tx)
            .await?;
        let result = json!({"version":VERSION,"section":section_view(&mut a, row).await?});
        let result = a.save_effect(key, &digest, vec![], result).await?;
        a.commit().await?;
        Ok(result)
    }

    /// Save the section as an owner-designated standing instruction, or
    /// edit the one it already is. Each step resumes under the same key.
    async fn designate_section(
        &self,
        r: &Dispatch,
        key: &str,
        row: &SectionRow,
        text: &str,
        rules_merged: usize,
    ) -> Result<Uuid, Error> {
        let (s, f) = (&r.scope, &r.fence);
        let designation = memory_protocol::memory::standing::DurableInstruction {
            version: 1,
            key: format!("owner-rules-{}", &row.id.simple().to_string()[..12]),
            intent: memory_protocol::memory::standing::Intent::OwnerInstruction,
            // EX-203: shown after the block at every task start, so short.
            reason: format!("Owner-reviewed, merged from {rules_merged} rules."),
            qualifications: String::new(),
        };
        if let Some(lineage) = row.item_lineage {
            let id = self.current_item(s, f, lineage).await?;
            let current = self.store.detail(s, f, &id).await?;
            if current.record.content == text
                && current.record.extensions.get(FIELD) == Some(&json!(designation))
            {
                return Ok(lineage);
            }
            let mut replacement = current.record.clone();
            replacement.content = text.to_owned();
            replacement
                .extensions
                .insert(FIELD.into(), json!(designation));
            Box::pin(self.store.edit(
                s,
                f,
                &id,
                r.request_id,
                &format!("{key}:edit"),
                Edit {
                    expected_revision: current.record.revision,
                    replacement,
                    applicability_confirmation: None,
                },
            ))
            .await?;
            return Ok(lineage);
        }
        let saved = Box::pin(self.add_standing_instruction(
            r,
            &format!("{key}:standing"),
            super::standing::Add::new(text.to_owned(), Some(row.name.clone()), designation),
        ))
        .await?;
        let id = saved["item"]["id"].as_str().ok_or(Error::Invalid)?;
        Ok(self.store.detail(s, f, id).await?.record.lineage_id)
    }

    async fn current_item(&self, s: &Scope, f: &Fence, lineage: Uuid) -> Result<String, Error> {
        let mut a = self.rules_access(s, f, false).await?;
        let id: Option<String> = sqlx::query_scalar("SELECT id FROM memory_item_versions WHERE tenant_id=$1 AND binding_id=$2 AND lineage_id=$3 AND is_latest AND status='active' AND payload IS NOT NULL")
            .bind(s.tenant_id).bind(s.binding_id).bind(lineage).fetch_optional(&mut *a.tx).await?;
        a.commit().await?;
        id.ok_or(Error::NotFound)
    }

    async fn withdraw_section(&self, r: &Dispatch, key: &str, lineage: Uuid) -> Result<(), Error> {
        let (s, f) = (&r.scope, &r.fence);
        let Ok(id) = self.current_item(s, f, lineage).await else {
            return Ok(()); // Archived or erased already: nothing is delivered.
        };
        let current = self.store.detail(s, f, &id).await?;
        if !current.record.extensions.contains_key(FIELD) {
            return Ok(());
        }
        let mut replacement = current.record.clone();
        replacement.extensions.remove(FIELD);
        Box::pin(self.store.edit(
            s,
            f,
            &id,
            r.request_id,
            &format!("{key}:withdraw"),
            Edit {
                expected_revision: current.record.revision,
                replacement,
                applicability_confirmation: None,
            },
        ))
        .await?;
        Ok(())
    }
}

fn query_param<'a>(r: &'a Dispatch, name: &str) -> Option<&'a str> {
    r.query.as_deref().and_then(|q| {
        q.split('&')
            .filter_map(|p| p.split_once('='))
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v)
    })
}

pub(super) async fn dispatch(a: &Authority, r: &Dispatch, parts: &[&str]) -> Result<Value, Error> {
    let key = r.idempotency_key.as_deref().unwrap_or("");
    let (s, f) = (&r.scope, &r.fence);
    match (r.method.as_str(), parts) {
        ("GET", ["owner-rules"]) => a.owner_rules(s, f).await,
        ("PUT", ["owner-rules", "setting"]) => {
            let revision = r
                .expected_revision
                .as_deref()
                .and_then(|v| v.trim_matches('"').parse().ok())
                .ok_or(Error::Invalid)?;
            let input = serde_json::from_value(r.body.clone()).map_err(|_| Error::Invalid)?;
            a.configure_owner_rules(s, f, revision, key, input).await
        }
        ("GET", ["owner-rules", "rules"]) => {
            let after = query_param(r, "after").filter(|v| v.len() <= 256 && v.starts_with("mem_"));
            let limit = query_param(r, "limit")
                .and_then(|v| v.parse().ok())
                .unwrap_or(MAX_LIST);
            a.owner_rule_list(s, f, after, limit).await
        }
        ("POST", ["owner-rules", "backfill"]) => {
            let input = serde_json::from_value(r.body.clone()).map_err(|_| Error::Invalid)?;
            a.owner_rule_backfill(s, f, key, input).await
        }
        ("POST", ["owner-rules", "receipts", id, "revert"]) => {
            let id = id.parse().map_err(|_| Error::Invalid)?;
            a.owner_rule_revert(s, f, key, id).await
        }
        ("POST", ["owner-rules", "sections", id]) => {
            let id = id.parse().map_err(|_| Error::Invalid)?;
            let input = serde_json::from_value(r.body.clone()).map_err(|_| Error::Invalid)?;
            Box::pin(a.owner_rule_section(r, key, id, input)).await
        }
        _ => Err(Error::Unavailable),
    }
}
