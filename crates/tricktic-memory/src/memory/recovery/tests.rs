use super::*;
use memory_protocol::{
    memory::{Fence, Mode},
    Uuid,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Mutex,
};

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}
fn identity() -> Identity {
    Identity {
        ledger: id(1),
        installation: id(2),
        authority: id(3),
        authority_epoch: 1,
        tenant: id(4),
        binding: id(5),
    }
}
fn fence() -> Fence {
    Fence {
        policy_epochs: vec![1, 1, 1],
        permission_revision: 1,
        deletion_watermark: 0,
        mode: Mode::Off,
        paused: true,
    }
}
fn intent(n: u128) -> Intent {
    Intent {
        request_id: id(100 + n),
        job_id: id(200 + n),
        actor_id: id(10),
        grant_revision: 1,
        binding_revision: 1,
        preview_id: id(300 + n),
        preview_digest: id(400 + n),
        fence: fence(),
        lineages: vec![id(500 + n)],
        source_incarnations: vec![],
    }
}

struct Log {
    genesis: Head,
    entries: Vec<Entry>,
    unavailable: bool,
    tamper_page: bool,
    lose_prepare: bool,
    lose_commit: bool,
}
impl Log {
    fn head(&self) -> Head {
        self.entries
            .last()
            .map(|e| e.head.clone())
            .unwrap_or_else(|| self.genesis.clone())
    }
    fn push(&mut self, event: Event) {
        self.entries.push(Entry::next(self.head(), event).unwrap());
    }
}
struct FakeLedger(Mutex<Log>);
#[async_trait::async_trait]
impl IndependentLedger for FakeLedger {
    async fn head(&self) -> Result<Head> {
        let log = self.0.lock().unwrap();
        if log.unavailable {
            return Err(Error::Unavailable);
        }
        Ok(log.head())
    }
    async fn page(&self, head: &Head, after: u64, limit: usize) -> Result<Vec<Entry>> {
        let log = self.0.lock().unwrap();
        if log.unavailable {
            return Err(Error::Unavailable);
        }
        if log.head() != *head {
            return Err(Error::Changed);
        }
        let mut page: Vec<_> = log
            .entries
            .iter()
            .skip(after as usize)
            .take(limit)
            .cloned()
            .collect();
        if log.tamper_page && !page.is_empty() {
            page[0].head.digest[0] ^= 1;
        }
        Ok(page)
    }
    async fn append(&self, expected: &Head, event: Event) -> Result<Head> {
        let mut log = self.0.lock().unwrap();
        if log.unavailable {
            return Err(Error::Unavailable);
        }
        if log.head() != *expected {
            return Err(Error::Changed);
        }
        let lose = match &event {
            Event::Prepared(_) => std::mem::take(&mut log.lose_prepare),
            Event::Committed { .. } => std::mem::take(&mut log.lose_commit),
        };
        log.push(event);
        if lose {
            return Err(Error::Unavailable);
        }
        Ok(log.head())
    }
}

struct Local {
    context: Context,
    receipts: BTreeMap<Uuid, (Intent, LocalReceipt)>,
    deny: bool,
    fail_before_commit: bool,
    lose_commit_reply: bool,
    commits: usize,
    replayed: BTreeSet<Uuid>,
    verified: Vec<String>,
    pending_family: Option<String>,
    wrong_proof_head: bool,
    change_membership: bool,
    advance_ledger: bool,
    advance_at_checkpoint: bool,
    checkpoints: usize,
}
struct FakeStore {
    local: Mutex<Local>,
    ledger: Arc<FakeLedger>,
}
fn authorized(local: &Local, intent: &Intent) -> Result<()> {
    if local.deny
        || intent.actor_id != id(10)
        || intent.grant_revision != 1
        || intent.binding_revision != 1
        || intent.fence != local.context.fence
    {
        return Err(Error::Denied);
    }
    Ok(())
}
#[async_trait::async_trait]
impl RecoveryStore for FakeStore {
    async fn authorize(&self, intent: &Intent) -> Result<()> {
        authorized(&self.local.lock().unwrap(), intent)
    }
    async fn receipt(&self, intent: &Intent) -> Result<Option<LocalReceipt>> {
        let local = self.local.lock().unwrap();
        if local.deny {
            return Err(Error::Denied);
        }
        match local.receipts.get(&intent.request_id) {
            Some((original, receipt)) if original == intent => Ok(Some(receipt.clone())),
            Some(_) => Err(Error::Integrity),
            None => Ok(None),
        }
    }
    async fn commit(&self, intent: &Intent, prepared: &Head) -> Result<LocalReceipt> {
        let mut local = self.local.lock().unwrap();
        if local.deny {
            return Err(Error::Denied);
        }
        if let Some((original, receipt)) = local.receipts.get(&intent.request_id) {
            return if original == intent && receipt.matches(intent, prepared) {
                Ok(receipt.clone())
            } else {
                Err(Error::Integrity)
            };
        }
        authorized(&local, intent)?;
        if std::mem::take(&mut local.fail_before_commit) {
            return Err(Error::Unavailable);
        }
        local.commits += 1;
        let receipt = LocalReceipt {
            request_id: intent.request_id,
            job_id: intent.job_id,
            intent_digest: intent.digest(),
            prepared: prepared.clone(),
        };
        local
            .receipts
            .insert(intent.request_id, (intent.clone(), receipt.clone()));
        local.context.fence.deletion_watermark = prepared.sequence as i64;
        if std::mem::take(&mut local.lose_commit_reply) {
            return Err(Error::Unavailable);
        }
        Ok(receipt)
    }
    async fn context(&self) -> Result<Context> {
        Ok(self.local.lock().unwrap().context.clone())
    }
    async fn replay(&self, intent: &Intent, prepared: &Head) -> Result<()> {
        let mut local = self.local.lock().unwrap();
        if !local.context.barrier_closed {
            return Err(Error::Denied);
        }
        local.replayed.insert(intent.request_id);
        local.context.fence.deletion_watermark = local
            .context
            .fence
            .deletion_watermark
            .max(prepared.sequence as i64);
        Ok(())
    }
    async fn verify_family(&self, family: &str, context: &Context, head: &Head) -> Result<Closure> {
        let mut local = self.local.lock().unwrap();
        local.verified.push(family.into());
        let pending =
            local.pending_family.as_deref() == Some(family) || !REQUIRED_FAMILIES.contains(&family);
        let mut proof = Closure {
            family: family.into(),
            context: context.clone(),
            head: head.clone(),
            disposition: if pending {
                Disposition::Pending
            } else {
                Disposition::Verified
            },
        };
        if local.wrong_proof_head {
            proof.head.digest[0] ^= 1;
        }
        if std::mem::take(&mut local.change_membership) {
            local.context.inventory_revision += 1;
        }
        if std::mem::take(&mut local.advance_ledger) {
            let mut log = self.ledger.0.lock().unwrap();
            log.push(Event::Prepared(Box::new(intent(99))));
        }
        Ok(proof)
    }
    async fn checkpoint(&self, context: &Context, head: &Head) -> Result<()> {
        let mut local = self.local.lock().unwrap();
        if local.context != *context || !context.barrier_closed {
            return Err(Error::Changed);
        }
        if local.context.applied != *head {
            local.checkpoints += 1;
        }
        local.context.applied = head.clone();
        if std::mem::take(&mut local.advance_at_checkpoint) {
            self.ledger
                .0
                .lock()
                .unwrap()
                .push(Event::Prepared(Box::new(intent(99))));
        }
        Ok(())
    }
}

struct Fixture {
    coordinator: Coordinator,
    ledger: Arc<FakeLedger>,
    store: Arc<FakeStore>,
}
fn fixture() -> Fixture {
    let genesis = Head::genesis(identity());
    let ledger = Arc::new(FakeLedger(Mutex::new(Log {
        genesis: genesis.clone(),
        entries: vec![],
        unavailable: false,
        tamper_page: false,
        lose_prepare: false,
        lose_commit: false,
    })));
    let context = Context {
        restore_id: id(6),
        identity: identity(),
        fence: fence(),
        inventory_revision: 1,
        required_families: REQUIRED_FAMILIES.iter().map(|s| (*s).into()).collect(),
        barrier_closed: true,
        applied: genesis.clone(),
    };
    let store = Arc::new(FakeStore {
        ledger: ledger.clone(),
        local: Mutex::new(Local {
            context,
            receipts: BTreeMap::new(),
            deny: false,
            fail_before_commit: false,
            lose_commit_reply: false,
            commits: 0,
            replayed: BTreeSet::new(),
            verified: vec![],
            pending_family: None,
            wrong_proof_head: false,
            change_membership: false,
            advance_ledger: false,
            advance_at_checkpoint: false,
            checkpoints: 0,
        }),
    });
    let coordinator =
        Coordinator::new(ledger.clone(), store.clone(), Trust { minimum: genesis }).unwrap();
    Fixture {
        coordinator,
        ledger,
        store,
    }
}

#[tokio::test]
async fn lost_prepare_reply_blocks_recovery_until_exact_retry_resolves_it() {
    let f = fixture();
    f.ledger.0.lock().unwrap().lose_prepare = true;
    assert_eq!(f.coordinator.accept(intent(1)).await, Err(Error::Ambiguous));
    assert_eq!(f.coordinator.reconcile().await, Err(Error::Ambiguous));
    assert_eq!(f.store.local.lock().unwrap().commits, 0);
    assert_eq!(f.coordinator.accept(intent(2)).await, Err(Error::Ambiguous));
    let receipt = f.coordinator.accept(intent(1)).await.unwrap();
    assert_eq!(f.coordinator.accept(intent(1)).await.unwrap(), receipt);
    assert_eq!(f.ledger.head().await.unwrap().sequence, 2);
    assert_eq!(f.store.local.lock().unwrap().commits, 1);
    let mut changed = intent(1);
    changed.lineages = vec![id(900)];
    assert_eq!(f.coordinator.accept(changed).await, Err(Error::Integrity));
}

#[tokio::test]
async fn crash_before_or_after_local_commit_never_acknowledges_or_loses_fence() {
    for committed in [false, true] {
        let f = fixture();
        {
            let mut local = f.store.local.lock().unwrap();
            local.fail_before_commit = !committed;
            local.lose_commit_reply = committed;
        }
        assert_eq!(f.coordinator.accept(intent(1)).await, Err(Error::Ambiguous));
        assert_eq!(f.coordinator.reconcile().await, Err(Error::Ambiguous));
        let receipt = f.coordinator.accept(intent(1)).await.unwrap();
        assert_eq!(receipt.prepared.sequence, 1);
        assert_eq!(f.store.local.lock().unwrap().commits, 1);
    }
}

#[tokio::test]
async fn lost_final_commit_reply_is_idempotently_resolved_without_second_local_mutation() {
    let f = fixture();
    f.ledger.0.lock().unwrap().lose_commit = true;
    assert_eq!(f.coordinator.accept(intent(1)).await, Err(Error::Ambiguous));
    assert_eq!(f.ledger.head().await.unwrap().sequence, 2);
    f.coordinator.accept(intent(1)).await.unwrap();
    assert_eq!(f.store.local.lock().unwrap().commits, 1);
    f.store.local.lock().unwrap().deny = true;
    assert_eq!(f.coordinator.accept(intent(1)).await, Err(Error::Denied));
}

#[tokio::test]
async fn reconciles_older_snapshot_verifies_every_family_and_never_opens_barrier() {
    let f = fixture();
    f.coordinator.accept(intent(1)).await.unwrap();
    f.store
        .local
        .lock()
        .unwrap()
        .context
        .fence
        .deletion_watermark = 0;
    let report = f.coordinator.reconcile().await.unwrap();
    assert_eq!(report.verified_families, 20);
    assert!(report.barrier_remains_closed);
    assert_eq!(report.checked_head.sequence, 2);
    let replayed = f.coordinator.reconcile().await.unwrap();
    assert_eq!(replayed, report);
    let local = f.store.local.lock().unwrap();
    assert!(local.context.barrier_closed);
    assert_eq!(local.checkpoints, 1);
    assert_eq!(local.replayed.len(), 1);
    assert_eq!(local.verified.len(), 40);
}

#[tokio::test]
async fn local_family_success_cannot_replace_managed_or_recovery_or_external_proof() {
    for family in [
        "managed_copies",
        "D11.recovery_exports",
        "D12.external_references",
    ] {
        let f = fixture();
        f.store.local.lock().unwrap().pending_family = Some(family.into());
        assert_eq!(f.coordinator.reconcile().await, Err(Error::Incomplete));
        assert_eq!(f.store.local.lock().unwrap().checkpoints, 0);
    }
    let f = fixture();
    f.store
        .local
        .lock()
        .unwrap()
        .context
        .required_families
        .pop();
    assert_eq!(f.coordinator.reconcile().await, Err(Error::Incomplete));
    let f = fixture();
    f.store
        .local
        .lock()
        .unwrap()
        .context
        .required_families
        .push("unknown_new_copy".into());
    assert_eq!(f.coordinator.reconcile().await, Err(Error::Incomplete));
}

#[tokio::test]
async fn changed_head_membership_or_proof_prevents_qualification() {
    for change in 0..3 {
        let f = fixture();
        {
            let mut local = f.store.local.lock().unwrap();
            local.advance_ledger = change == 0;
            local.change_membership = change == 1;
            local.wrong_proof_head = change == 2;
        }
        assert_eq!(
            f.coordinator.reconcile().await,
            Err(if change == 2 {
                Error::Incomplete
            } else {
                Error::Changed
            })
        );
        let local = f.store.local.lock().unwrap();
        assert_eq!(local.checkpoints, 0);
        assert!(local.context.barrier_closed);
    }
}

#[tokio::test]
async fn integrity_pin_detects_corruption_forks_and_rolled_back_heads() {
    let f = fixture();
    f.coordinator.accept(intent(1)).await.unwrap();
    let pinned = f.ledger.head().await.unwrap();
    let coordinator = Coordinator::new(
        f.ledger.clone(),
        f.store.clone(),
        Trust {
            minimum: pinned.clone(),
        },
    )
    .unwrap();
    f.ledger.0.lock().unwrap().tamper_page = true;
    assert_eq!(coordinator.reconcile().await, Err(Error::Integrity));
    {
        let mut log = f.ledger.0.lock().unwrap();
        log.tamper_page = false;
        log.entries.clear();
    }
    assert_eq!(coordinator.reconcile().await, Err(Error::Rollback));
    {
        let mut log = f.ledger.0.lock().unwrap();
        let other = intent(2);
        log.push(Event::Prepared(Box::new(other.clone())));
        log.push(Event::Committed {
            request_id: other.request_id,
            intent_digest: other.digest(),
        });
    }
    assert_eq!(coordinator.reconcile().await, Err(Error::Integrity));
}

#[tokio::test]
async fn unavailable_independent_authority_or_wrong_local_identity_never_publishes() {
    let f = fixture();
    f.ledger.0.lock().unwrap().unavailable = true;
    assert_eq!(f.coordinator.reconcile().await, Err(Error::Unavailable));
    assert_eq!(
        f.coordinator.accept(intent(1)).await,
        Err(Error::Unavailable)
    );
    f.ledger.0.lock().unwrap().unavailable = false;
    f.store.local.lock().unwrap().context.identity.binding = id(999);
    assert_eq!(f.coordinator.accept(intent(1)).await, Err(Error::Integrity));
    assert_eq!(f.ledger.head().await.unwrap().sequence, 0);
}

#[test]
fn intent_shape_is_bounded_canonical_and_contains_no_selector_content() {
    let mut i = intent(1);
    i.lineages = vec![id(2), id(1)];
    assert_eq!(i.validate(), Err(Error::Invalid));
    i.lineages = vec![id(1), id(1)];
    assert_eq!(i.validate(), Err(Error::Invalid));
    i.lineages = (1..=257).map(id).collect();
    assert_eq!(i.validate(), Err(Error::Invalid));
    i.lineages = vec![];
    assert_eq!(i.validate(), Err(Error::Invalid));
    let i = intent(1);
    let entry = Entry::next(Head::genesis(identity()), Event::Prepared(Box::new(i))).unwrap();
    let mut other = identity();
    other.authority_epoch += 1;
    assert_ne!(
        entry.head.digest,
        Entry::next(Head::genesis(other), entry.event)
            .unwrap()
            .head
            .digest
    );
}

#[test]
fn ledger_v1_hash_vectors_pin_canonical_identity_and_event_encoding() {
    let genesis = Head::genesis(identity());
    assert_eq!(
        hex::encode(genesis.digest),
        "9578fcfcb14a8e1837a23ea9cf86a5717cb296cef8511c907fd5afa49f0bc168"
    );
    let i = intent(1);
    assert_eq!(
        hex::encode(i.digest()),
        "518d378f197b2cc9e7f3c923f29a5f5fff77c23720cb03fabb75f0a5957d49d3"
    );
    let entry = Entry::next(genesis, Event::Prepared(Box::new(i))).unwrap();
    assert_eq!(
        hex::encode(entry.head.digest),
        "f21f9d74e07459a9485bfb0c7f7efead65cfe8dff994176fe90f82a88cce2924"
    );
}

#[tokio::test]
async fn pagination_replays_the_verified_prefix_even_when_a_restored_checkpoint_claims_latest() {
    let f = fixture();
    {
        let mut log = f.ledger.0.lock().unwrap();
        for n in 1..=34 {
            let mut i = intent(n);
            i.fence.deletion_watermark = if n == 1 { 0 } else { (2 * n - 3) as i64 };
            log.push(Event::Prepared(Box::new(i.clone())));
            log.push(Event::Committed {
                request_id: i.request_id,
                intent_digest: i.digest(),
            });
        }
    }
    let latest = f.ledger.head().await.unwrap();
    f.store.local.lock().unwrap().context.applied = latest;
    let report = f.coordinator.reconcile().await.unwrap();
    assert_eq!(report.checked_head.sequence, 68);
    let local = f.store.local.lock().unwrap();
    assert_eq!(local.replayed.len(), 34);
    assert_eq!(local.context.fence.deletion_watermark, 67);
    assert!(local.context.barrier_closed);
}

#[tokio::test]
async fn head_change_after_checkpoint_still_blocks_final_qualification() {
    let f = fixture();
    f.store.local.lock().unwrap().advance_at_checkpoint = true;
    assert_eq!(f.coordinator.reconcile().await, Err(Error::Changed));
    assert!(f.store.local.lock().unwrap().context.barrier_closed);
    assert_eq!(f.coordinator.reconcile().await, Err(Error::Ambiguous));
}

#[tokio::test]
async fn an_open_barrier_or_oversized_log_never_becomes_eligible() {
    let f = fixture();
    f.store.local.lock().unwrap().context.barrier_closed = false;
    assert_eq!(f.coordinator.reconcile().await, Err(Error::Incomplete));
    let f = fixture();
    let mut entry = Entry::next(
        Head::genesis(identity()),
        Event::Prepared(Box::new(intent(1))),
    )
    .unwrap();
    entry.head.sequence = MAX_RECORDS as u64 + 1;
    f.ledger.0.lock().unwrap().entries.push(entry);
    assert_eq!(f.coordinator.reconcile().await, Err(Error::Bound));
}

// Hold A's durable Prepared reply while B completes the exact retry. A must
// observe the finalized intent after its reply, not append a duplicate commit.
struct PausedPrepared {
    ledger: Arc<FakeLedger>,
    prepared: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}
#[async_trait::async_trait]
impl IndependentLedger for PausedPrepared {
    async fn head(&self) -> Result<Head> {
        self.ledger.head().await
    }
    async fn page(&self, head: &Head, after: u64, limit: usize) -> Result<Vec<Entry>> {
        self.ledger.page(head, after, limit).await
    }
    async fn append(&self, expected: &Head, event: Event) -> Result<Head> {
        let prepare = matches!(&event, Event::Prepared(_));
        let head = self.ledger.append(expected, event).await?;
        if prepare {
            self.prepared.notify_one();
            self.resume.notified().await;
        }
        Ok(head)
    }
}

#[tokio::test]
async fn exact_retry_finishing_before_prepared_reply_does_not_append_duplicate_commit() {
    let f = fixture();
    let ledger = Arc::new(PausedPrepared {
        ledger: f.ledger.clone(),
        prepared: tokio::sync::Notify::new(),
        resume: tokio::sync::Notify::new(),
    });
    let first = Coordinator::new(
        ledger.clone(),
        f.store.clone(),
        Trust {
            minimum: Head::genesis(identity()),
        },
    )
    .unwrap();
    let retry = async {
        ledger.prepared.notified().await;
        let result = f.coordinator.accept(intent(1)).await;
        ledger.resume.notify_one();
        result
    };
    let (first_result, retry_result) = tokio::join!(first.accept(intent(1)), retry);
    assert_eq!(first_result.unwrap(), retry_result.unwrap());
    assert_eq!(f.ledger.head().await.unwrap().sequence, 2);
    assert_eq!(f.store.local.lock().unwrap().commits, 1);
    assert!(f.coordinator.scan().await.is_ok());
}

#[tokio::test]
async fn local_atomic_commit_deduplicates_callers_that_both_observed_no_receipt() {
    let f = fixture();
    let intent = intent(1);
    let prepared = f
        .ledger
        .append(
            &Head::genesis(identity()),
            Event::Prepared(Box::new(intent.clone())),
        )
        .await
        .unwrap();
    assert_eq!(f.store.receipt(&intent).await.unwrap(), None);
    assert_eq!(f.store.receipt(&intent).await.unwrap(), None);
    let (a, b) = tokio::join!(
        f.store.commit(&intent, &prepared),
        f.store.commit(&intent, &prepared)
    );
    assert_eq!(a.unwrap(), b.unwrap());
    assert_eq!(f.store.local.lock().unwrap().commits, 1);
    let mut wrong = prepared.clone();
    wrong.digest[0] ^= 1;
    assert_eq!(f.store.commit(&intent, &wrong).await, Err(Error::Integrity));
    f.store.local.lock().unwrap().deny = true;
    assert_eq!(f.store.commit(&intent, &prepared).await, Err(Error::Denied));
}

#[tokio::test]
async fn revoked_authority_after_prepare_remains_unresolved_without_repair() {
    let f = fixture();
    f.ledger.0.lock().unwrap().lose_prepare = true;
    assert_eq!(f.coordinator.accept(intent(1)).await, Err(Error::Ambiguous));
    f.store.local.lock().unwrap().deny = true;
    assert_eq!(f.coordinator.accept(intent(1)).await, Err(Error::Denied));
    assert_eq!(f.coordinator.reconcile().await, Err(Error::Ambiguous));
    assert_eq!(f.ledger.head().await.unwrap().sequence, 1);
    assert_eq!(f.store.local.lock().unwrap().commits, 0);
}
