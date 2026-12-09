//! One role, one model. A role's draft, test and apply run on each of its
//! surfaces in the calling project, then become the account defaults every
//! project follows.
use super::*;

/// The off assignment of a role: Search and Ranking fall back to local
/// processing; Writer and Judge stop.
fn off(role: Role) -> Assignment {
    default_assignment(role.surfaces()[0])
}
fn draft_reason(health: &str) -> &'static str {
    match health {
        "credentials" => "The account has no working key for this model.",
        "quota" => "The account reached its usage or rate limit.",
        "timeout" => "The provider did not answer in time.",
        "policy" => "The model rules do not allow this model's provider.",
        _ => "The provider was unavailable.",
    }
}
/// revision, draft, health, checked_at, checked within fifteen minutes.
type Stored = (
    i64,
    Option<Value>,
    String,
    Option<time::OffsetDateTime>,
    bool,
);
pub(super) struct Row {
    pub(super) surface: Surface,
    pub(super) revision: i64,
    pub(super) draft: Option<Assignment>,
    pub(super) health: String,
    checked: Option<time::OffsetDateTime>,
    pub(super) fresh: bool,
}

impl Providers {
    /// The role's rows in the calling project. `lock` creates missing rows
    /// and holds them for a change.
    pub(super) async fn role_rows(
        &self,
        a: &mut Access,
        role: Role,
        lock: bool,
    ) -> Result<Vec<Row>> {
        let mut rows = Vec::new();
        for s in role.surfaces() {
            if lock {
                sqlx::query("INSERT INTO memory_provider_assignments(binding_id,surface,active) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
                    .bind(a.scope.binding_id).bind(s.key()).bind(serde_json::to_value(default_assignment(*s))?).execute(&mut *a.tx).await?;
            }
            let row: Option<Stored> = sqlx::query_as(&format!("SELECT revision,draft,health,checked_at,coalesce(checked_at>clock_timestamp()-interval '15 minutes',false) FROM memory_provider_assignments WHERE binding_id=$1 AND surface=$2{}", if lock { " FOR UPDATE" } else { "" }))
                .bind(a.scope.binding_id).bind(s.key()).fetch_optional(&mut *a.tx).await?;
            let (revision, draft, health, checked, fresh) =
                row.unwrap_or((1, None, "unverified".into(), None, false));
            rows.push(Row {
                surface: *s,
                revision,
                draft: draft.map(serde_json::from_value).transpose()?,
                health,
                checked,
                fresh,
            });
        }
        Ok(rows)
    }
    /// Rows held for a change at the revision the owner saw.
    async fn role_locked(&self, a: &mut Access, role: Role, expected: i64) -> Result<Vec<Row>> {
        let rows = self.role_rows(a, role, true).await?;
        if rows.iter().map(|r| r.revision).sum::<i64>() != expected {
            return Err(Error::Conflict);
        }
        Ok(rows)
    }
    fn draft_view(&self, rows: &[Row]) -> Option<api::Draft> {
        let first = rows[0].draft.as_ref()?;
        let same = |d: &Assignment| match (d, first) {
            (Assignment::Model { selection: x }, Assignment::Model { selection: y }) => {
                bare(x) == bare(y)
            }
            (x, y) => x == y,
        };
        if !rows.iter().all(|r| r.draft.as_ref().is_some_and(same)) {
            return None;
        }
        let model = match first {
            Assignment::Model { selection } => Some(self.model_ref(selection)),
            _ => None,
        };
        let failed = rows
            .iter()
            .find(|r| !matches!(r.health.as_str(), "ready" | "unverified"));
        let ready = rows.iter().all(|r| r.health == "ready");
        let state = if failed.is_some() {
            api::DraftState::Failed
        } else if ready && rows.iter().all(|r| r.fresh) {
            api::DraftState::Passed
        } else if ready {
            api::DraftState::Expired
        } else {
            api::DraftState::Untested
        };
        let tested = rows
            .iter()
            .filter_map(|r| r.checked)
            .min()
            .filter(|_| ready);
        Some(api::Draft {
            choice: model
                .as_ref()
                .map_or_else(|| api::OFF.into(), |m| m.choice.clone()),
            model,
            state,
            tested_at: tested.map(formatted),
            expires_at: tested.map(|t| formatted(t + time::Duration::minutes(15))),
            reason: failed.map(|r| draft_reason(&r.health).into()),
        })
    }

    pub(super) async fn role_status(
        &self,
        a: &mut Access,
        role: Role,
        today: &[status::UsageGroup],
    ) -> Result<api::RoleStatus> {
        let models = self.role_current(a, role).await?;
        let mixed = models.iter().any(|m| m != &models[0]);
        let model = if mixed { None } else { models[0].clone() };
        let used: Vec<&Model> = models.iter().flatten().collect();
        let surfaces: Vec<&str> = role.surfaces().iter().map(|s| s.key()).collect();
        let (calls, failed, last): (i64, i64, Option<time::OffsetDateTime>) = sqlx::query_as("SELECT count(*) FILTER (WHERE attempts>0 AND created_at>=date_trunc('day',now(),'UTC')),count(*) FILTER (WHERE state='failed' AND created_at>=date_trunc('day',now(),'UTC')),max(created_at) FILTER (WHERE state='succeeded') FROM memory_provider_usage WHERE tenant_id=$1 AND surface=ANY($2) AND created_at>clock_timestamp()-interval '30 days'")
            .bind(a.scope.tenant_id).bind(&surfaces).fetch_one(&mut *a.tx).await?;
        let (state, reason) = if used.is_empty() {
            (api::RoleState::Off, None)
        } else {
            match self.role_problem(a, role, &models, &surfaces).await? {
                Some(reason) => (api::RoleState::Failing, Some(reason)),
                None => (api::RoleState::Working, None),
            }
        };
        let rows = self.role_rows(a, role, false).await?;
        let (total, following): (i64, i64) = sqlx::query_as("SELECT count(*),count(*) FILTER (WHERE NOT EXISTS(SELECT 1 FROM memory_account_model_defaults d WHERE d.account_id=b.account_id AND d.surface=ANY($3) AND NOT EXISTS(SELECT 1 FROM memory_provider_assignments m WHERE m.binding_id=b.id AND m.surface=d.surface AND m.default_revision=d.revision))) FROM memory_facade_bindings b JOIN memory_item_store_state s ON s.binding_id=b.id WHERE b.account_id=$1 AND b.revoked_at IS NULL AND s.fixture_only=$2")
            .bind(a.scope.tenant_id).bind(self.context.fixture()).bind(&surfaces).fetch_one(&mut *a.tx).await?;
        let account = used.first().and_then(|m| self.account_provider(m));
        Ok(api::RoleStatus {
            role,
            title: role.title().into(),
            summary: role.summary().into(),
            jobs: if role.modes().is_empty() {
                surfaces.iter().map(|s| (*s).to_owned()).collect()
            } else {
                role.modes()
                    .into_iter()
                    .map(|m| m.title().to_owned())
                    .collect()
            },
            revision: rows.iter().map(|r| r.revision).sum(),
            model: model.as_ref().map(|m| self.model_ref(m)),
            mixed,
            account: account.map(str::to_owned),
            flat_rate: used.first().is_some_and(|m| self.flat_rate(m)),
            state,
            reason,
            last_success: last.map(formatted),
            calls_today: calls,
            failed_today: failed,
            metered_microusd_today: today
                .iter()
                .filter(|g| surfaces.contains(&g.surface.as_str()) && !g.flat)
                .map(|g| g.microusd)
                .sum(),
            draft: self.draft_view(&rows),
            projects: api::Following { total, following },
        })
    }
    /// Why a configured role is failing, in one plain sentence.
    async fn role_problem(
        &self,
        a: &mut Access,
        role: Role,
        models: &[Option<Model>],
        surfaces: &[&str],
    ) -> Result<Option<String>> {
        // provider, the provider ended its login, when it was last connected.
        let held: Vec<(String, bool, time::OffsetDateTime)> = sqlx::query_as("SELECT provider,login_lost_at IS NOT NULL,replaced_at FROM memory_provider_account_credentials WHERE tenant_id=$1 AND NOT revoked")
            .bind(a.scope.tenant_id).fetch_all(&mut *a.tx).await?;
        let policies = self.policies(a).await?;
        let mut connected_at = None;
        for (m, s) in models.iter().zip(role.surfaces()) {
            let Some(m) = m else {
                continue;
            };
            if let Some(provider) = self.account_provider(m) {
                let Some((_, lost, at)) = held.iter().find(|h| h.0 == provider) else {
                    return Ok(Some(format!(
                        "No key is connected for the {} account.",
                        accounts::title(provider)
                    )));
                };
                if *lost {
                    return Ok(Some(format!(
                        "{} no longer accepts this sign-in. Sign in again to keep using its models.",
                        accounts::title(provider)
                    )));
                }
                connected_at = connected_at.max(Some(*at));
            }
            let assignment = Assignment::Model {
                selection: Box::new(m.clone()),
            };
            if self.validate_assignment(*s, &assignment).is_err() {
                return Ok(Some(
                    "This release no longer offers the selected model. Choose another.".into(),
                ));
            }
            if policies
                .iter()
                .any(|p| !p.as_ref().is_some_and(|p| policy::allows(p, m, &[])))
            {
                return Ok(Some(
                    "The model rules do not allow this model's provider.".into(),
                ));
            }
        }
        // The newest finished calls of the role's current models. A failed
        // test of some other draft is not this role failing.
        let mut names: Vec<String> = models.iter().flatten().map(|m| m.model.clone()).collect();
        // A successful approved backup is operational success for this role.
        // The primary's pause remains visible separately in fallback status.
        let backups: Vec<String> = sqlx::query_scalar("SELECT f.backup_model->>'model' FROM memory_generation_backups f JOIN memory_provider_assignments m ON m.surface=f.surface AND m.active->'selection'=f.primary_model WHERE f.tenant_id=$1 AND m.binding_id=$2 AND f.surface=ANY($3) AND f.enabled")
            .bind(a.scope.tenant_id).bind(a.scope.binding_id).bind(surfaces).fetch_all(&mut *a.tx).await?;
        names.extend(backups);
        let recent: Vec<(String, Option<Value>, time::OffsetDateTime)> = sqlx::query_as("SELECT state,failure,created_at FROM memory_provider_usage WHERE tenant_id=$1 AND surface=ANY($2) AND assignment->>'model'=ANY($3) AND state IN ('succeeded','failed') AND created_at>clock_timestamp()-interval '7 days' ORDER BY created_at DESC LIMIT 10")
            .bind(a.scope.tenant_id).bind(surfaces).bind(&names).fetch_all(&mut *a.tx).await?;
        // A slow or briefly unavailable provider is failing only when most
        // recent calls failed; one late answer among working calls is not.
        let failed = recent.iter().filter(|r| r.0 == "failed").count();
        let window = recent.len();
        let passing = |f: &Option<Value>| {
            let class = f.as_ref().and_then(|f| f["class"].as_str());
            matches!(class, None | Some("timeout" | "unavailable" | "unknown"))
                && failed * 2 < window
        };
        Ok(match recent.into_iter().next() {
            Some((state, failure, _)) if state == "failed" && passing(&failure) => None,
            // A key or sign-in the provider refused has since been replaced:
            // that refusal says nothing about the one in use now.
            Some((_, Some(failure), at))
                if failure["class"] == "credentials" && connected_at.is_some_and(|c| c > at) =>
            {
                None
            }
            Some((state, failure, _)) if state == "failed" => {
                Some(status::sentence(failure.as_ref()))
            }
            _ => None,
        })
    }

    /// What each connected account may use right now, per live list source
    /// (EX-32). A source is absent when its account has no key or its list
    /// cannot be read; then no new choices from that source are offered.
    async fn account_lists(
        &self,
        a: &mut Access,
        role: Role,
    ) -> Result<BTreeMap<&'static str, BTreeSet<(String, String)>>> {
        let mut lists = BTreeMap::new();
        let Some(book) = &self.catalog else {
            return Ok(lists);
        };
        // Live lists hold Writer and Judge models only. Every one is read,
        // because a list can be the only place an adapter's models come from.
        if role.capability() != Capability::StructuredGeneration {
            return Ok(lists);
        }
        let sources: BTreeSet<&'static str> = self
            .adapters
            .values()
            .filter_map(|adapter| adapter.listing())
            .collect();
        for source in sources {
            let Some(key) = self.listing_key(a, book, source).await? else {
                continue;
            };
            let listing = book.account(a.scope.tenant_id, source, &key, false).await;
            if matches!(
                listing.state,
                catalog::State::Listed | catalog::State::Stale
            ) {
                lists.insert(
                    source,
                    listing
                        .models
                        .into_iter()
                        .map(|l| (l.model, l.revision))
                        .collect(),
                );
            }
        }
        Ok(lists)
    }

    pub(super) async fn role_detail(&self, a: &mut Access, role: Role) -> Result<api::RoleDetail> {
        let today = self.usage_groups(a, 1).await?;
        let status = self.role_status(a, role, &today).await?;
        let connected = self.connected_accounts(a).await?;
        let policies = self.policies(a).await?;
        let current = status.model.as_ref().map(|m| m.choice.clone());
        // The lists first: reading one is what makes its models choices.
        let offered = self.account_lists(a, role).await?;
        let mut models = self.role_models(role);
        // A catalog outage or an empty cache after restart must not hide the
        // existing assignment. New choices still require this account's list.
        for model in self.role_current(a, role).await?.into_iter().flatten() {
            if model.capability == Capability::StructuredGeneration
                && self
                    .adapters
                    .get(&model.provider)
                    .and_then(|a| a.listing())
                    .is_some()
                && !models.contains(&model)
            {
                models.push(model);
            }
        }
        let mut choices: Vec<api::Choice> = models
            .into_iter()
            .filter_map(|m| {
                let account = self.account_provider(&m);
                let id = choice_id(&m);
                let current = current.as_deref() == Some(id.as_str());
                // A connected account narrows a live list to what it may use
                // now. The model in use stays listed either way.
                let source = self.adapters.get(&m.provider).and_then(|x| x.listing());
                if !current
                    && source.is_some_and(|source| {
                        !offered.get(source).is_some_and(|list| {
                            list.contains(&(m.model.clone(), m.model_revision.clone()))
                        })
                    })
                {
                    return None;
                }
                let listed = self.listed(&m);
                let flat_rate = self.flat_rate(&m);
                // Testing the choice admits it; only what would still be
                // refused then is reported as not allowed.
                let refusal = policy::refusal(policies[0].as_ref(), policies[1].as_ref(), &m);
                Some(api::Choice {
                    current,
                    id,
                    account_connected: account.is_none_or(|p| connected.contains(p)),
                    account: account.map(str::to_owned),
                    policy_allowed: refusal.is_none(),
                    policy_reason: refusal.map(str::to_owned),
                    price: listed
                        .as_ref()
                        .and_then(|l| l.price)
                        .filter(|_| !flat_rate)
                        .map(|p| api::Price {
                            input_microusd_per_million_tokens: p.input_microusd_per_million_tokens,
                            output_microusd_per_million_tokens: p
                                .output_microusd_per_million_tokens,
                        }),
                    name: listed.map(|l| l.name),
                    flat_rate,
                    placement: m.placement,
                    provider: m.provider,
                    model: m.model,
                })
            })
            .collect();
        choices.sort_by(|x, y| (&x.provider, &x.model, &x.id).cmp(&(&y.provider, &y.model, &y.id)));
        Ok(api::RoleDetail {
            contract: CONTRACT.into(),
            role: status,
            choices,
        })
    }

    pub(super) async fn draft_role(
        &self,
        a: &mut Access,
        role: Role,
        expected: i64,
        choice: &str,
    ) -> Result<api::RoleChange> {
        let assignment = if choice == api::OFF {
            off(role)
        } else {
            let offered = self.account_lists(a, role).await?;
            let model = self
                .role_models(role)
                .into_iter()
                .filter(|m| {
                    self.adapters
                        .get(&m.provider)
                        .and_then(|x| x.listing())
                        .is_none_or(|source| {
                            offered.get(source).is_some_and(|list| {
                                list.contains(&(m.model.clone(), m.model_revision.clone()))
                            })
                        })
                })
                .find(|m| choice_id(m) == choice)
                .ok_or(Error::NotFound)?;
            Assignment::Model {
                selection: Box::new(model),
            }
        };
        for row in self.role_locked(a, role, expected).await? {
            self.save_draft(a, row.surface, row.revision, assignment.clone())
                .await?;
        }
        self.role_change(
            a,
            role,
            "Draft saved. Test it before applying; nothing in use changed.",
            None,
        )
        .await
    }

    /// Tests the draft on every job of the role. A failure changes nothing
    /// in use; the draft stays for another try.
    pub(super) async fn test_role(
        &self,
        a: &mut Access,
        role: Role,
        expected: i64,
        effect: Uuid,
    ) -> Result<api::RoleTest> {
        // No row lock here: each provider call admits itself in its own
        // transaction and must be able to read the draft.
        let rows = self.role_rows(a, role, false).await?;
        if rows.iter().map(|r| r.revision).sum::<i64>() != expected
            || rows.iter().any(|r| r.draft.is_none())
        {
            return Err(Error::Conflict);
        }
        let models: Vec<&Model> = rows
            .iter()
            .filter_map(|r| match &r.draft {
                Some(Assignment::Model { selection }) => Some(&**selection),
                _ => None,
            })
            .collect();
        self.admit_now(a, ("model", role.key()), &models).await?;
        let mut checks = Vec::new();
        let mut message = None;
        for (index, row) in rows.iter().enumerate() {
            let effect = if index == 0 { effect } else { Uuid::new_v4() };
            let result = self.test(a, row.surface, row.revision, effect).await?;
            let verified = result["verified"] == true;
            checks.push(api::Check {
                job: row.surface.title().into(),
                verified,
                state: result["state"].as_str().unwrap_or("unavailable").into(),
            });
            if !verified {
                message = result["message"].as_str().map(str::to_owned);
                break;
            }
        }
        let verified = message.is_none();
        // A passing test is the first live proof of a key that was saved
        // before any model used it. Only the verified mark moves.
        if let (true, Some(Assignment::Model { selection })) = (verified, &rows[0].draft) {
            if let Some(provider) = self.account_provider(selection) {
                sqlx::query("UPDATE memory_provider_account_credentials SET verified_at=clock_timestamp() WHERE tenant_id=$1 AND provider=$2 AND NOT revoked AND verified_at IS NULL")
                    .bind(a.scope.tenant_id).bind(provider).execute(&mut *a.tx).await?;
            }
        }
        let today = self.usage_groups(a, 1).await?;
        Ok(api::RoleTest {
            contract: CONTRACT.into(),
            verified,
            message: message.unwrap_or_else(|| {
                "The test passed. Apply within fifteen minutes to use it in every project.".into()
            }),
            checks,
            role: self.role_status(a, role, &today).await?,
        })
    }

    /// Makes the tested draft the account's model for the role. Every
    /// existing and new project follows the account defaults.
    pub(super) async fn apply_role(
        &self,
        a: &mut Access,
        role: Role,
        expected: i64,
    ) -> Result<api::RoleChange> {
        // A project created since the test is admitted with the apply. Policy
        // rows are locked before assignment rows, as every call's own
        // admission locks them; a draft changed in between fails the
        // revision check below.
        for row in self.role_rows(a, role, false).await? {
            if let Some(Assignment::Model { selection }) = &row.draft {
                self.admit(&mut a.tx, &a.scope, ("model", role.key()), selection)
                    .await?;
            }
        }
        let rows = self.role_locked(a, role, expected).await?;
        let Some(draft) = rows[0].draft.clone() else {
            return Err(Error::Conflict);
        };
        let before = self.role_current(a, role).await?;
        for row in &rows {
            // The rows are held at the revision the owner saw, so a refusal
            // here is a missing, failed or expired test.
            self.apply(a, row.surface, row.revision)
                .await
                .map_err(|e| match e {
                    Error::Conflict => Error::TestRequired,
                    e => e,
                })?;
            let default: Option<i64> = sqlx::query_scalar("SELECT revision FROM memory_account_model_defaults WHERE account_id=$1 AND surface=$2")
                .bind(a.scope.tenant_id).bind(row.surface.key()).fetch_optional(&mut *a.tx).await?;
            self.promote_default(a, row.surface, default.unwrap_or(0))
                .await?;
        }
        let after = match &draft {
            Assignment::Model { selection } => Some(bare(selection)),
            _ => None,
        };
        let name = |m: Option<&Model>| m.map(|m| m.model.clone());
        let previous: BTreeSet<String> = before.iter().filter_map(|m| name(m.as_ref())).collect();
        let detail = json!({"model":name(after.as_ref()),"previous":previous,
            "provider":after.as_ref().map(|m|m.provider.clone())});
        record(a, "model", role.key(), "applied", detail).await?;
        let mut started = None;
        if role == Role::Search && before.iter().any(|m| m != &after) {
            // Each project keeps serving its old index until its new one is
            // complete; nothing is removed.
            started = Some(self.start_index(a, None).await?);
        }
        let message = if started == Some(true) {
            "Applied. Every project is re-indexing; search keeps using the old index until the new one is ready."
        } else {
            "Applied. Every project follows within a minute."
        };
        self.role_change(a, role, message, started.map(|_| ()))
            .await
    }

    async fn role_change(
        &self,
        a: &mut Access,
        role: Role,
        message: &str,
        index: Option<()>,
    ) -> Result<api::RoleChange> {
        let today = self.usage_groups(a, 1).await?;
        Ok(api::RoleChange {
            contract: CONTRACT.into(),
            message: message.into(),
            role: self.role_status(a, role, &today).await?,
            index: match index {
                Some(()) => Some(self.index_view(a).await?),
                None => None,
            },
        })
    }
}
