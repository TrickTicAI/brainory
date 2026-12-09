const object = (v: unknown): v is Record<string, unknown> =>
  Boolean(v && typeof v === 'object' && !Array.isArray(v))
const rows = (v: unknown, check: (row: unknown) => boolean) => Array.isArray(v) && v.every(check)
const count = (v: unknown) => typeof v === 'number' && Number.isFinite(v) && v >= 0
const textCount = (v: unknown) => object(v) && typeof v.reason === 'string' && count(v.recalls)
function stats(v: unknown): boolean {
  return (
    object(v) &&
    ['recalls', 'cache_hits', 'recalls_with_items', 'empty_recalls', 'degraded_recalls'].every((k) =>
      count(v[k]),
    ) &&
    rows(v.empty_reasons, textCount) &&
    rows(v.degradation, (r) => textCount(r) && object(r) && typeof r.stage === 'string') &&
    object(v.rerank) &&
    ['requested', 'applied', 'timed_out', 'latency_samples', 'top_change_eligible', 'top_changed'].every(
      (k) => count((v.rerank as Record<string, unknown>)[k]),
    )
  )
}
/** Reject shape drift before a partially decoded measurement reaches a panel. */
export function validLive(value: unknown): boolean {
  if (!object(value) || !object(value.causal_ab)) return false
  const ab = value.causal_ab
  return (
    rows(
      value.rolling,
      (v) =>
        object(v) &&
        [1, 7, 30].includes(Number(v.window_days)) &&
        stats(v.totals) &&
        rows(v.by_agent, stats) &&
        rows(v.by_client, stats),
    ) &&
    rows(value.daily, (v) => object(v) && typeof v.day === 'string' && stats(v.totals)) &&
    ['completed', 'no_data'].includes(String(ab.status)) &&
    typeof ab.conclusion === 'string' &&
    count(ab.min_sessions_per_arm) &&
    object(ab.arms) &&
    ['injected', 'withheld'].every((k) => {
      const arm = (ab.arms as Record<string, unknown>)[k]
      return (
        object(arm) &&
        ['sessions', 'outcome_sessions', 'token_sessions', 'effort_sessions', 'evaluated_sessions'].every(
          (key) => count(arm[key]),
        )
      )
    })
  )
}
