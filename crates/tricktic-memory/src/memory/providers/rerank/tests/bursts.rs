//! Deterministic local admission comparison. One clock, shared slots for
//! both stages, no database latency, no network. Even an embedding miss
//! goes on to attempt ranking, as in the observed partial lookups.
use super::*;
use crate::memory::providers::registry::capacity_pause;
use std::time::Duration;
use tokio::time::Instant;

#[derive(Debug, Default, PartialEq)]
struct Counts {
    full: usize,
    probes: usize,
    dispatches: usize,
    wait_ms: u64,
    last_ms: u64,
}

async fn burst(before: bool, slots: usize, stages: [u64; 3]) -> Counts {
    let [embedding, candidates, ranking] = stages;
    let start = Instant::now();
    let mut free_at = vec![0; slots];
    let mut totals = Counts::default();
    let mut pending = std::collections::BTreeMap::new();
    for id in 0..8 {
        pending.insert((0, id), (Surface::Embedding, 0, false, false));
    }
    while let Some(((at, id), (stage, retry, second, embedded))) = pending.pop_first() {
        tokio::time::advance(Duration::from_millis(at - totals.last_ms)).await;
        totals.last_ms = at;
        totals.probes += 1;
        let slot = free_at.iter_mut().find(|end| **end <= at);
        let sent = slot.is_some();
        let mut done = at;
        if let Some(end) = slot {
            totals.dispatches += 1;
            // Historical stage medians in docs/ops/memory-today.md.
            done += if stage == Surface::Embedding {
                embedding
            } else {
                ranking
            };
            *end = done;
        } else {
            let pause = if before {
                (retry < 4).then_some(50)
            } else {
                capacity_pause(stage, retry, Some(start + Duration::from_secs(16)))
                    .map(|d| d.as_millis() as u64)
            };
            if let Some(ms) = pause {
                totals.wait_ms += ms;
                pending.insert((at + ms, id), (stage, retry + 1, second, embedded));
                continue;
            }
            let extra = if before {
                (stage == Surface::Rerank && !second).then_some(250)
            } else {
                rank::retry_pause_ms(stage, &Err(Error::Busy), false, second, 16000 - at)
            };
            if let Some(ms) = extra {
                totals.wait_ms += ms;
                pending.insert((at + ms, id), (stage, 0, true, embedded));
                continue;
            }
        }
        if stage == Surface::Embedding {
            pending.insert((done + candidates, id), (Surface::Rerank, 0, false, sent));
        } else if sent && embedded {
            totals.full += 1;
        }
    }
    totals.last_ms = totals.last_ms.max(free_at.into_iter().max().unwrap_or(0));
    totals
}

#[tokio::test(start_paused = true)]
async fn mem282_short_burst_and_controls() {
    // Asked and task-start columns after #361, respectively.
    let asked = [312, 207, 456];
    let automatic = [444, 235, 570];
    // Full answers, admission probes, sends, summed waits, final completion.
    for (stages, slots, before, after) in [
        (asked, 8, [8, 16, 16, 0, 975], [8, 16, 16, 0, 975]),
        (asked, 4, [4, 52, 12, 2600, 1425], [8, 48, 16, 6400, 2075]),
        (
            automatic,
            4,
            [4, 56, 12, 2800, 1699],
            [8, 48, 16, 6400, 2349],
        ),
        (automatic, 8, [8, 16, 16, 0, 1249], [8, 16, 16, 0, 1249]),
        (
            automatic,
            0,
            [0, 120, 0, 6800, 1085],
            [0, 80, 0, 12800, 1835],
        ),
    ] {
        for (old, expected) in [(true, before), (false, after)] {
            let result = burst(old, slots, stages).await;
            eprintln!("stages={stages:?} slots={slots} before={old} {result:?}");
            assert_eq!(
                [
                    result.full as u64,
                    result.probes as u64,
                    result.dispatches as u64,
                    result.wait_ms,
                    result.last_ms
                ],
                expected
            );
        }
    }
}

#[tokio::test(start_paused = true)]
async fn mem282_preserves_headroom_and_never_retries_a_receipt_or_quota() {
    let end = Instant::now() + Duration::from_millis(1550);
    let embedding = || capacity_pause(Surface::Embedding, 2, Some(end));
    assert_eq!(embedding(), Some(Duration::from_millis(350)));
    tokio::time::advance(Duration::from_millis(1)).await;
    assert_eq!(embedding(), Some(Duration::from_millis(50)));
    let pause = |error, receipt, left| {
        rank::retry_pause_ms(Surface::Rerank, &Err(error), receipt, false, left)
    };
    assert_eq!(pause(Error::Busy, false, 1449), None);
    assert_eq!(pause(Error::Busy, false, 1450), Some(250));
    assert_eq!(pause(Error::Busy, false, 1700), Some(500));
    assert_eq!(pause(Error::Busy, false, 16000), Some(700));
    assert_eq!(pause(Error::Busy, true, 16000), None);
    for error in [
        Error::Quota,
        Error::Unknown,
        Error::Cancelled,
        Error::Timeout,
        Error::Denied,
    ] {
        assert_eq!(pause(error, false, 16000), None);
    }
}
