//! EX-298: a lookup refused for a full call limit waits for the next call of
//! its account to end, at most as long as its scheduled pause. The limit is
//! still decided by admission alone; this only says when asking again is useful.
use memory_protocol::Uuid;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
};
use tokio::{sync::Notify, time::Instant};

#[derive(Clone, Default)]
pub(super) struct Slots(Arc<Mutex<HashMap<Uuid, Weak<Notify>>>>);
impl Slots {
    /// Returns when a call ended (`true`) or at `until`. Calls of another
    /// process are not seen here; for them the scheduled pause still holds.
    pub async fn freed(&self, tenant: Uuid, until: Instant) -> bool {
        let slot = {
            let Ok(mut waiting) = self.0.lock() else {
                tokio::time::sleep_until(until).await;
                return false;
            };
            // Only waiting lookups keep an entry, so the map is bounded by them.
            waiting.retain(|_, slot| slot.strong_count() > 0);
            match waiting.get(&tenant).and_then(Weak::upgrade) {
                Some(slot) => slot,
                None => {
                    let slot = Arc::new(Notify::new());
                    waiting.insert(tenant, Arc::downgrade(&slot));
                    slot
                }
            }
        };
        tokio::time::timeout_at(until, slot.notified())
            .await
            .is_ok()
    }
    /// One ended call wakes one waiting lookup of the same account.
    pub fn release(&self, tenant: Uuid) {
        let slot = self
            .0
            .lock()
            .ok()
            .and_then(|waiting| waiting.get(&tenant).and_then(Weak::upgrade));
        if let Some(slot) = slot {
            slot.notify_one();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test(start_paused = true)]
    async fn one_ended_call_wakes_one_waiting_lookup_of_its_account() {
        let (slots, tenant) = (Slots::default(), Uuid::new_v4());
        let started = Instant::now();
        let until = started + Duration::from_millis(150);
        // Nothing is stored for a lookup that was not waiting.
        slots.release(tenant);
        let waits = async {
            tokio::join!(
                slots.freed(tenant, until),
                slots.freed(tenant, until),
                slots.freed(Uuid::new_v4(), until)
            )
        };
        let ends = async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            slots.release(tenant);
        };
        let (woken, ()) = tokio::join!(waits, ends);
        assert_eq!(woken, (true, false, false));
        assert_eq!(Instant::now(), until, "the others keep their pause");
        assert!(!slots.freed(tenant, until).await);
        assert_eq!(slots.0.lock().unwrap().len(), 1);
    }
}
