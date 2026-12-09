/**
 * The memory screens' API (`api/memory/v1`) answered from synthetic data, for
 * the preview only. Two offers:
 *
 * - `live`: the routes today's service answers. Routes it withdrew answer
 *   503 `coverage_incomplete`, as the service does, so screens show what the
 *   owner sees today.
 * - `all`: every route the screens know, so every screen can be seen working.
 */
import { buildWorld, bindings, rng, uuid, PROJECTS, type World } from './data'
import type { Capabilities, Item } from '../src/memory/types'
import type { Entity, Edge } from '../src/memory/graph/types'

export type Offer = 'live' | 'all'

/** Source routes today's service withdrew (crates/tricktic-memory/src/memory/service/catalog.rs). */
const WITHDRAWN = [
  /^\/operations\/(release-readiness|retention)/, /^\/receipts\//,
  // Offered only where the host binds a reference worker (EX-67); a default install does not.
  /^\/references\/refresh/,
]
const SOURCE_ROUTES = [
  'GET /candidates', 'POST /candidates', 'GET /candidates/{candidate_id}', 'GET /review-requests', 'GET /review-requests/{request_id}',
  'POST /review-requests/{request_id}/approve', 'POST /review-requests/{request_id}/reject', 'POST /review-requests/{request_id}/revoke',
  'POST /review-requests/{request_id}/execute', 'POST /candidates/{candidate_id}/promote', 'POST /candidates/{candidate_id}/reject',
  'POST /candidates/{candidate_id}/defer', 'POST /candidates/{candidate_id}/merge', 'GET /items', 'GET /items/{item_id}',
  'PATCH /items/{item_id}', 'GET /items/{item_id}/history', 'GET /pointers', 'POST /pointers/{pointer_id}/validations',
  'POST /pointers/{pointer_id}/repair', 'GET /procedures', 'POST /procedures/{procedure_id}/outcomes', 'POST /recall-preview',
  'POST /context-pack', 'GET /graph', 'GET /graph/clusters', 'GET /graph/entities', 'GET /graph/neighborhood', 'GET /graph/rejected-for',
  'PATCH /entities/{entity_id}', 'GET /entities/{entity_id}/items', 'POST /entities/{entity_id}/merge', 'GET /stats', 'GET /health',
  'GET /references/status', 'GET /references/entries', 'GET /context/packs/{pack_id}', 'GET /context/workspaces', 'GET /scorecard/report',
  'GET /scorecard/daily-summary', 'GET /scorecard', 'GET /quality', 'GET /quality/causal-ab', 'POST /quality/causal-ab',
  'GET /hosts/{host_id}/memory-client', 'GET /hosts/{host_id}/memory-client/connection-snippet',
  'GET /scoreboard', 'PUT /health/config', 'GET /injections', 'GET /write-decisions',
]
const WITHDRAWN_SOURCE = ['POST /references/refresh']
const EXTENSIONS = [
  'POST /entities/{id}/merge-preview', 'GET /recall-cases', 'POST /recall-cases', 'GET /recall-cases/{id}', 'PATCH /recall-cases/{id}',
  'POST /recall-cases/{id}/replays', 'POST /recall-comparisons', 'POST /hosts/{host_id}/memory-client/verify',
  'GET /recall-replays/{id}', 'POST /recall-replays/{id}/cancel',
  'POST /data/previews', 'POST /data/exports', 'POST /data/erasures', 'GET /data/jobs', 'GET /data/jobs/{id}', 'POST /data/jobs/{id}/retry',
  'POST /data/exports/{id}/download', 'GET /data/downloads/{handle}',
  // EX-65: controls and connections (docs/specs/memory-controls-v1.md).
  'GET /controls/policy', 'PUT /controls/policy', 'GET /hosts', 'POST /hosts/connect', 'POST /hosts/{host_id}/approve',
  'POST /hosts/{host_id}/disconnect', 'POST /items/{item_id}/scope-preview', 'POST /items/{item_id}/scope-promotions',
  // EX-162: standing instructions across projects.
  'GET /standing-default', 'PUT /standing-default', 'GET /standing-instructions', 'POST /standing-instructions',
  // EX-184: owner rules by kind of work, on the owner's own memory.
  'GET /owner-rules', 'PUT /owner-rules/setting', 'POST /owner-rules/sections/{section_id}',
]
const WITHDRAWN_EXTENSIONS = [
  'GET /receipts/{id}',
]
/** EX-63: Storage & recovery (`/api/v1/operations/backups...`). */
const OPERATIONS_ROUTES = [
  'GET /operations/backups', 'POST /operations/backups/run', 'GET /operations/backups/config', 'PUT /operations/backups/config',
  'POST /operations/backups/test-connection', 'POST /operations/backups/{backup_id}/restore-verified',
]

function operations(offer: Offer) {
  const source = (route: string) => route.replace(' /', ' /api/v1/memory/')
  const ext = (route: string) => route.replace(' /', ' /api/memory/v1/')
  const list = [...SOURCE_ROUTES.map(source), ...EXTENSIONS.map(ext), ...OPERATIONS_ROUTES.map((r) => r.replace(' /', ' /api/v1/'))]
  if (offer === 'all') list.push(...WITHDRAWN_SOURCE.map(source), ...WITHDRAWN_EXTENSIONS.map(ext))
  return list
}

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json', 'x-memory-request-id': crypto.randomUUID() },
  })
const refuse = (status: number, code: string) => json({ code, request_id: crypto.randomUUID() }, status)

export function createMemoryBackend(offer: Offer, now = Date.now()) {
  const world: World = buildWorld(now)
  const all = bindings(now)
  const iso = (msAgo: number) => new Date(now - msAgo).toISOString()
  const DAY = 86400000

  const fence = { policy_epochs: [7, 3], permission_revision: 12, deletion_watermark: 4, mode: 'learn' as const, paused: false }

  /** EX-162: the account-wide switch and each scope's designated instructions. */
  const standingDefault = { version: 'memory.standing-default/v1', revision: 3, enabled: true, max_bytes: 8000 }
  const instruction = (id: string, b: (typeof all)[number], content: string, reason: string, qualifications = '') => ({
    id, title: content.slice(0, 40), content, summary: '', kind: 'note', status: 'active', confidence: 'high', sensitivity: 'normal', tags: [], pinned: false,
    scope: { type: b.scope.scope_type, id: b.scope.upstream_project_id }, created_at: iso(9 * DAY), updated_at: iso(2 * DAY), revision: 2,
    trust_tier: 'owner', allowed_actions: ['edit'],
    durable_instruction: { version: 1, key: id, intent: 'owner_instruction', reason, qualifications },
  })
  const own = all.find((b) => b.scope.scope_type === 'global_user') ?? all[0]
  const firstProject = all.find((b) => b.scope.scope_type === 'project')
  const standing = new Map<string, ReturnType<typeof instruction>[]>([
    [own.scope.binding_id, [
      instruction('mem_standing_next_step', own, 'End every report with what you need from me, as one line starting "Needs you:".', 'I read the last line first.', 'Say "Needs you: nothing" when that is the case.'),
      instruction('mem_standing_single_writer', own, 'Only one memory home accepts writes at a time. Never write the same memory to two services.', 'Two writers diverge and cannot be merged afterwards.'),
    ]],
    ...(firstProject ? [[firstProject.scope.binding_id, [
      instruction('mem_standing_migrations', firstProject, 'Database migrations are additive: add columns and tables, never rewrite history in place.', 'Old releases must keep running against the new schema during a rollback.'),
    ]] as [string, ReturnType<typeof instruction>[]]] : []),
  ])

  /** EX-184: one proposed section and one accepted section that needs another look. */
  const ownerRules = {
    version: 'memory.owner-rules/v1',
    setting: { enabled: true, max_bytes: 4000, revision: 2 },
    themes: [
      { name: 'every task', description: 'Rules that apply whatever the work is.' },
      { name: 'Reporting to the owner', description: 'How results, questions and plans reach the owner.' },
      { name: 'Database changes', description: 'Schema, migrations and data copies.' },
    ],
    rules: { total: 42, tagged: 38, untagged: 4, by_save: 3, reviewed: 38, every_task: 6 },
    sections: [
      { id: '6f1c2a40-0d4e-4b7a-9a51-1c2f3e4d5a60', name: 'Reporting to the owner', theme: 'Reporting to the owner', state: 'proposed',
        proposed_text: '- Put anything the owner reads in an owner report, not in the terminal.\n- End every report with what you need from the owner, as one line starting "Needs you:".\n- Write in English; quote other languages as they are.',
        members: 9, revision: 1, item: null, needs_review: false, withheld: false, review_reasons: [], new_rules: 0 },
      { id: '0b9d7e21-5c3f-4a8e-8f02-7d6c5b4a3e19', name: 'Database changes', theme: 'Database changes', state: 'accepted', proposed_text: null,
        members: 5, revision: 3, item: { id: 'mem_rules_database', revision: 2, text: '- Migrations are additive: add columns and tables, never rewrite history in place.\n- Never run tests against a live database; use a disposable one.', designated: true },
        needs_review: true, withheld: false, review_reasons: [{ reason: 'member_changed' }], new_rules: 2 },
    ] as Record<string, unknown>[],
    limits: { max_rules: 12, max_rerank_calls: 4, floor: 0.3 },
  }

  function capabilities(binding: string): Capabilities {
    const b = all.find((x) => x.scope.binding_id === binding) ?? all[0]
    return {
      scope: b.scope,
      operations: operations(offer),
      fence,
      expires_at: Math.floor(Date.now() / 1000) + 3600,
      // The service never claims full coverage today (settings/memory.rs).
      // EX-65: the service computes coverage from its connected computers.
      coverage_complete: true,
    }
  }

  function page<T>(rows: T[], query: URLSearchParams, limit = 50) {
    const at = Number(query.get('cursor') ?? query.get('offset') ?? 0) || 0
    const size = Math.min(Number(query.get('limit') ?? limit) || limit, 200)
    const slice = rows.slice(at, at + size)
    const more = at + size < rows.length
    return { items: slice, total: rows.length, next_cursor: more ? String(at + size) : null, snapshot_revision: 'snap-42' }
  }

  function filterItems(items: Item[], q: URLSearchParams) {
    const text = (q.get('query') ?? '').toLowerCase()
    return items.filter(
      (i) =>
        (!q.get('status') || i.status === q.get('status')) &&
        (!q.get('kind') || i.kind === q.get('kind')) &&
        (!q.get('confidence') || i.confidence === q.get('confidence')) &&
        (!q.get('sensitivity') || i.sensitivity === q.get('sensitivity')) &&
        (!q.get('tag') || i.tags.includes(q.get('tag')!)) &&
        (!text || `${i.title} ${i.content}`.toLowerCase().includes(text)),
    )
  }

  function score(item: Item, words: string[]) {
    const hay = `${item.title} ${item.content} ${item.tags.join(' ')}`.toLowerCase()
    const hits = words.filter((w) => hay.includes(w)).length
    return words.length ? hits / words.length : 0
  }

  function recall(binding: string, body: { query?: string; limit?: number; relevance_threshold?: number }) {
    const words = (body.query ?? '').toLowerCase().split(/\W+/).filter((w) => w.length > 2)
    const r = rng(words.join('').length + 7)
    const scored = (world.items.get(binding) ?? [])
      .filter((i) => i.status === 'active')
      .map((i) => ({ ...i, relevance_score: Math.min(0.98, score(i, words) * 0.7 + r.next() * 0.25) }))
      .sort((a, b) => b.relevance_score - a.relevance_score)
    const threshold = body.relevance_threshold ?? 0.42
    const keep = scored.filter((i) => i.relevance_score >= threshold).slice(0, body.limit ?? 20)
    const rejected = scored.filter((i) => i.relevance_score < threshold).slice(0, 8)
    const scoredItems = keep.map((i, n) => ({
      ...i, semantic_similarity_score: Math.max(0, i.relevance_score - 0.05 + n * 0.004), retrieval_score: Math.max(0, i.relevance_score * 0.9 + (r.next() - 0.5) * 0.12),
      rerank_score: Math.max(0, i.relevance_score - n * 0.02),
    }))
    return {
      query: body.query ?? '', items: scoredItems, rejected, retriever_mode: 'hybrid', semantic_available: true,
      relevance_threshold: threshold, empty_reason: keep.length ? undefined : 'below_threshold',
      rerank: { applied: true, model: 'voyageai/rerank-2.5', latency_ms: 180 + Math.round(r.next() * 140) },
      provenance: { retrieval_version: 'tricktic.memory.retrieval.v2', model: 'voyage-4-large', space: 'voyage-4-large.1024', snapshot: 'snap-42' },
      effective_token_budget: 8000,
    }
  }

  function scoreSet(base: number, r: ReturnType<typeof rng>, spread = 0.6) {
    const m = (v: number) => ({ value: Math.round(Math.max(0, Math.min(10, v)) * 10) / 10, reason: null })
    return { overall: m(base), used: m(base + (r.next() - 0.5) * spread * 2), helping: m(base - 0.4 + r.next() * spread), looked_after: m(base + 0.3 + r.next() * spread) }
  }
  function trendSet(r: ReturnType<typeof rng>, size: number) {
    const m = () => ({ value: Math.round((r.next() - 0.35) * size * 10) / 10, reason: null })
    return { overall: m(), used: m(), helping: m(), looked_after: m() }
  }
  function scorecardSection(base: number, seed: number) {
    const r = rng(seed)
    return {
      scores: scoreSet(base, r), trends: { 1: trendSet(r, 0.4), 7: trendSet(r, 1.2), 30: trendSet(r, 2.4) },
      weekly: { saves: { value: r.int(40, 180), reason: null }, rejections: { value: r.int(5, 40), reason: null }, cleanup: { value: r.int(0, 25), reason: null } },
      reasons: base < 9 ? ['Helping is below target: fewer recalled memories were marked useful this week.', 'Some memories were not checked against their sources in 30 days.'] : [],
      latest_benchmark: { value: null, reason: 'No benchmark has been run for this account yet.' },
    }
  }
  function scorecard() {
    return {
      contract_version: 'memory.scorecard-report/v1', definitions_version: 'v1', target: 9, scale: 10, generated_at: iso(0), day: null, partial: false,
      summary: scorecardSection(8.4, 1),
      projects: [...PROJECTS.map((p, i) => ({ binding_id: `bind-${p.id}`, project: p.name, scope_type: 'project', ...scorecardSection(7.6 + i * 0.4, 10 + i) })),
        { binding_id: 'bind-personal', project: 'personal', scope_type: 'global_user', ...scorecardSection(9.1, 30) }],
    }
  }

  /** The shape `GET /health` has in the service (crates/tricktic-memory/src/memory/health/mod.rs). */
  function health(binding: string) {
    const items = world.items.get(binding) ?? []
    const pending = (world.candidates.get(binding) ?? []).length
    const overdue = Math.round(pending / 3)
    const injections = 233, activity = 61
    return {
      state: 'degraded', severity: 'warning', enabled: true, checked_at: iso(90000), pending_refresh: false, allowed_actions: [],
      configuration: { enabled: true, stale_after_hours: 6 },
      reasons: [
        { code: 'memory_review_queue_needs_attention', component: 'review_queue', observed_at: iso(5 * DAY) },
        { code: 'memory_jobs_failed', component: 'pipeline', observed_at: iso(40 * 60000) },
      ],
      components: {
        worker: { status: 'healthy', last_seen_at: iso(20000) },
        traffic: { status: 'healthy', injections_in_window: injections, activity_in_window: activity, last_injection_at: iso(40000), last_activity_at: iso(90000) },
        policy: { status: 'healthy', mode: 'learn', paused: false },
        review_queue: { status: 'needs_attention', pending, overdue, oldest_pending_at: iso(9 * DAY), slo_days: 7 },
        pipeline: { status: 'degraded', queued_jobs: 6, running_jobs: 2, failed_jobs_in_window: 3, failure_window_hours: 6, learning_waiting: 14, oldest_learning_waiting_at: iso(3 * 3600000) },
        quality: { status: 'healthy', active_alarms: 0 },
      },
      silence: { window_hours: 6, injections_in_window: injections, activity_in_window: activity, last_injection_at: iso(40000), last_activity_at: iso(90000) },
      alarm: { banner_snooze_hours: 12, renotify_after_hours: 24 },
      corpus: { active_items: items.filter((i) => i.status === 'active').length, archived_items: items.filter((i) => i.status === 'archived').length, expired_items: 0, pinned_items: items.filter((i) => i.pinned).length },
    }
  }

  function entityPage(binding: string, q: URLSearchParams) {
    const entities = world.entities.get(binding) ?? []
    const edges = world.edges.get(binding) ?? []
    const search = (q.get('search') ?? '').toLowerCase(), kind = q.get('kind') ?? ''
    const match = entities.filter((e) => (!search || e.canonical_name.toLowerCase().includes(search)) && (!kind || e.kind === kind))
    const at = Number(q.get('cursor') ?? 0) || 0
    const slice = match.slice(at, at + 100)
    const ids = new Set(slice.map((e) => e.id))
    const pageEdges = edges.filter((e) => ids.has(e.source_entity_id) && ids.has(e.target_entity_id)).slice(0, 200)
    const more = at + 100 < match.length
    return { entities: slice, edges: pageEdges, total_entities: match.length, total_edges: edges.length, page: { has_more: more, next_cursor: more ? String(at + 100) : null } }
  }
  function neighborhood(binding: string, q: URLSearchParams) {
    const entities = world.entities.get(binding) ?? []
    const edges = world.edges.get(binding) ?? []
    const focus = entities.find((e) => e.id === q.get('focus_entity_id'))
    if (!focus) return undefined
    const near: Edge[] = edges.filter((e) => e.source_entity_id === focus.id || e.target_entity_id === focus.id).slice(0, 49)
    const ids = new Set(near.flatMap((e) => [e.source_entity_id, e.target_entity_id]))
    ids.delete(focus.id)
    const neighbours: Entity[] = entities.filter((e) => ids.has(e.id))
    return { focus, entities: neighbours, edges: near, page: { has_more: false, next_cursor: null } }
  }
  function clusters(binding: string) {
    const entities = world.entities.get(binding) ?? []
    const kinds = [...new Set(entities.map((e) => e.kind))]
    return {
      clusters: kinds.map((kind) => {
        const members = entities.filter((e) => e.kind === kind)
        return { scope_type: members[0].scope_type, scope_id: members[0].scope_id, kind, entity_count: members.length, count_scope: 'authorized_scope', top_members: members.slice(0, 5) }
      }),
      page: { has_more: false, next_cursor: null },
    }
  }

  function recallCases(binding: string) {
    const items = (world.items.get(binding) ?? []).slice(0, 40)
    const r = rng(77)
    const questions = ['How do we release the billing service?', 'Which tests need a scratch database?', 'Who owns the auth gateway?', 'What is the export job timeout?',
      'Where does the search indexer start?', 'Why is the cache layer synchronous?', 'How are CI tool versions pinned?', 'What did the last session leave unfinished?',
      'Which file holds the GraphQL schema?', 'Is the webhook relay retried?', 'What should never be logged?', 'How do I run migrations locally?']
    return questions.map((query, n) => ({
      id: `case_${n + 1}`, revision: r.int(1, 3), query,
      expected: { evidence: n % 5 === 4 ? [] : [{ id: items[n].id, revision: String(items[n].revision) }], abstention: n % 5 === 4, reason: n % 5 === 4 ? 'No memory should answer this' : 'Owner-confirmed answer' },
      settings: { limit: 20, token_budget: 8000, as_of: '', workspace_id: '' },
      allowed_actions: ['replay', 'revise'], needs_review: n === 3,
    }))
  }

  function references(binding: string) {
    const b = all.find((x) => x.scope.binding_id === binding)
    return {
      repository_id: b?.scope.repository_id ?? null, snapshot_id: 'refsnap_9', source_revision: 'a1b2c3d', state: 'fresh', freshness_state: 'fresh',
      indexed_at: iso(3600000), derived_from_commit: '8f3e2a1', head_commit: '8f3e2a1', entry_count: 214, refresh_available: false,
    }
  }

  function scoreboard(binding: string, days: number) {
    const r = rng(days + 3)
    return {
      window: { generated_at: iso(0), window_start: iso(days * DAY), window_end: iso(0), window_days: days, bucket: 'day' },
      corpus: { active: (world.items.get(binding) ?? []).length, archived: 31, pending_candidates: (world.candidates.get(binding) ?? []).length, entities: (world.entities.get(binding) ?? []).length },
      usefulness: { injections: 3120, decided_injections: 1890, positive: 1240, negative: 210, mixed: 180, unknown: 260, usefulness_rate: 0.71, usefulness_coverage: 0.61 },
      promotion: { candidates: 640, pending: 48, deferred: 12, promoted: 420, rejected: 140, merged: 20, promotion_rate: 0.66 },
      retrieval: { latest: { status: 'completed', passed: true, regressed: false, evaluated_cases: 120, k: 5, f1_at_k: 0.78, hit_rate: 0.91, completed_at: iso(7200000) }, evals_in_window: 6, regressions_in_window: 0 },
      traffic_14d: Array.from({ length: 14 }, (_, i) => ({ day: new Date(now - (13 - i) * DAY).toISOString().slice(0, 10), hook: r.int(300, 900), run: r.int(40, 160), mcp: r.int(80, 320), cli: r.int(5, 60) })),
      population: { purpose: 'user', excluded: ['probe', 'internal', 'setup', 'replay'], retired_labels_excluded: true },
    }
  }

  function backups() {
    const r = rng(5)
    return {
      items: Array.from({ length: 14 }, (_, i) => ({
        id: `bkp_${i}`, backup_kind: 'database', status: i === 2 ? 'failed' : 'succeeded', started_at: iso(i * DAY + 3600000), finished_at: iso(i * DAY + 3000000),
        byte_count: 180_000_000 + r.int(0, 30_000_000), archive_digest: `sha256:${i}`, verified_archive_digest: i % 3 === 0 ? `sha256:${i}` : undefined,
        restore_verified_at: i % 3 === 0 ? iso(i * DAY) : null,
      })),
    }
  }

  /** The shape the service's `GET /operations/backups/config` answers (memory/safety/backups.rs). */
  function backupConfig() {
    return {
      revision: 3,
      allowed_actions: ['save', 'run', 'test_connection'],
      configuration: { enabled: true, backup_kind: 'database', interval_seconds: DAY / 1000, retention_count: 14, verify_restore: true, nextcloud: null },
      recovery_scope: 'memory_only',
      destination: { kind: 'local', local: "the service's private backup directory", offsite_allowed: true, credential_set: false },
      latest_backup: backups().items[0],
      latest_connection_check: { status: 'succeeded', checked_at: iso(3 * DAY), code: null },
    }
  }

  async function handle(method: string, path: string, query: URLSearchParams, binding: string, body: unknown): Promise<Response> {
    if (offer === 'live' && WITHDRAWN.some((re) => re.test(path))) return refuse(503, 'coverage_incomplete')
    const items = world.items.get(binding) ?? []
    let m: RegExpMatchArray | null
    if (path === '/bindings') return json({ contract_version: 'ade.memory.facade.v1', items: all })
    if (path === '/controls/capabilities') return json({ contract_version: 'ade.memory.facade.v1', ...capabilities(binding) })
    if (path === '/items' && method === 'GET') return json(page(filterItems(items, query), query))
    if (path === '/standing-default') {
      if (method === 'PUT') Object.assign(standingDefault, body, { revision: standingDefault.revision + 1 })
      return json(standingDefault)
    }
    if (path === '/owner-rules' || path.startsWith('/owner-rules/')) {
      if (binding !== own.scope.binding_id) return refuse(403, 'capability_denied')
      if (path === '/owner-rules/setting' && method === 'PUT') {
        Object.assign(ownerRules.setting, body, { revision: ownerRules.setting.revision + 1 })
        return json({ version: ownerRules.version, setting: ownerRules.setting, receipt_id: crypto.randomUUID() })
      }
      if (method === 'POST' && (m = path.match(/^\/owner-rules\/sections\/([^/]+)$/))) {
        const input = body as { action: string; expected_revision: number; text?: string }
        const at = ownerRules.sections.findIndex((x) => x.id === m![1])
        if (at < 0) return refuse(404, 'not_found')
        const section = ownerRules.sections[at] as { revision: number; item: unknown; proposed_text: string | null }
        if (section.revision !== input.expected_revision) return refuse(409, 'revision_conflict')
        if (input.action !== 'accept') {
          ownerRules.sections.splice(at, 1)
          return json({ version: ownerRules.version, section: { ...section, state: input.action === 'reject' ? 'rejected' : 'withdrawn' } })
        }
        const text = input.text ?? section.proposed_text ?? ''
        if (!text.trim() || new TextEncoder().encode(text).length > 4000) return refuse(400, 'invalid_request')
        const next = { ...section, state: 'accepted', proposed_text: null, revision: section.revision + 1, needs_review: false, withheld: false, review_reasons: [], new_rules: 0,
          item: { id: `mem_rules_${at}`, revision: 1, text, designated: true } }
        ownerRules.sections[at] = next
        return json({ version: ownerRules.version, section: next })
      }
      if (path === '/owner-rules' && method === 'GET') return json(ownerRules)
      return refuse(503, 'coverage_incomplete')
    }
    if (path === '/standing-instructions') {
      const b = all.find((x) => x.scope.binding_id === binding) ?? all[0]
      const list = standing.get(binding) ?? []
      if (method === 'POST') {
        const input = body as { content: string; durable_instruction: { reason: string; qualifications: string } }
        const added = instruction(`mem_standing_${list.length}_${now}`, b, input.content, input.durable_instruction.reason, input.durable_instruction.qualifications)
        standing.set(binding, [...list, added])
        return json({ item: added })
      }
      return json({ version: 'memory.standing-instructions/v1', scope: { type: b.scope.scope_type, id: b.scope.upstream_project_id }, truncated: false, items: list,
        delivery: { enabled: standingDefault.enabled, source: standingDefault.enabled ? 'account_default' : 'off' } })
    }
    if (method === 'PATCH' && (m = path.match(/^\/items\/(mem_standing_[^/]+)$/))) {
      const list = standing.get(binding) ?? []
      const input = body as { content?: string; durable_instruction: null | ReturnType<typeof instruction>['durable_instruction'] }
      const at = list.findIndex((i) => i.id === m![1])
      if (at < 0) return refuse(404, 'not_found')
      const next = { ...list[at], content: input.content ?? list[at].content, revision: list[at].revision + 1, ...(input.durable_instruction ? { durable_instruction: input.durable_instruction } : {}) }
      standing.set(binding, input.durable_instruction === null ? list.filter((_, i) => i !== at) : list.map((v, i) => (i === at ? next : v)))
      return json({ item: next })
    }
    if ((m = path.match(/^\/items\/([^/]+)$/))) {
      const item = items.find((i) => i.id === m![1])
      if (!item) return refuse(404, 'not_found')
      return json({ item, sources: world.sources.get(item.id) ?? [], reviews: [{ id: uuid(rng(1)), decision: 'promoted', notes: 'Judge kept it', created_at: item.created_at }], related_items: items.slice(0, 3).map((i) => ({ id: i.id, title: i.title })) })
    }
    if ((m = path.match(/^\/items\/([^/]+)\/history$/))) {
      const item = items.find((i) => i.id === m![1])
      return item ? json({ chain: [item], write_decisions: [{ id: 'wd1', operation: 'create', reason: 'New fact from session', created_at: item.created_at }] }) : refuse(404, 'not_found')
    }
    if (path === '/stats') {
      const active = items.filter((i) => i.status === 'active')
      const byKind: Record<string, number> = {}
      for (const i of active) byKind[i.kind] = (byKind[i.kind] ?? 0) + 1
      return json({ active_items: active.length, archived_items: items.length - active.length, expired_items: 0, pinned_items: active.filter((i) => i.pinned).length,
        pending_candidates: (world.candidates.get(binding) ?? []).length, active_by_kind: byKind })
    }
    if (path.startsWith('/health')) return json(health(binding))
    if (path === '/candidates' && method === 'GET') return json(page(world.candidates.get(binding) ?? [], query))
    if ((m = path.match(/^\/candidates\/([^/]+)$/))) {
      const c = (world.candidates.get(binding) ?? []).find((x) => x.id === m![1])
      return c ? json({ candidate: c, sources: [{ id: 's1', type: 'session', source_id: 'sess-1', created_at: c.created_at }], reviews: [] }) : refuse(404, 'not_found')
    }
    if (path === '/review-requests') return json({ items: [], next_cursor: null })
    if (path === '/graph/entities') return json(entityPage(binding, query))
    if (path === '/graph/neighborhood') return json(neighborhood(binding, query) ?? { entities: [], edges: [], page: { has_more: false, next_cursor: null } })
    if (path === '/graph/clusters') return json(clusters(binding))
    if ((m = path.match(/^\/entities\/([^/]+)\/items$/))) return json({ items: items.slice(0, 12), next_cursor: null })
    if (path === '/graph/rejected-for') return json({ items: [], next_cursor: null })
    if (path === '/recall-preview') return json(recall(binding, body as never))
    if (path === '/recall-cases' && method === 'GET') return json({ items: recallCases(binding), next_cursor: null })
    if (path === '/pointers') return json(page(world.pointers.get(binding) ?? [], query))
    if (path === '/procedures') return json(page(world.procedures.get(binding) ?? [], query))
    if (path === '/scorecard/report' || path === '/scorecard/daily-summary') return json(scorecard())
    if (path === '/quality/causal-ab') return json({ enabled: true, holdout_share: 0.1, revision: 2, account_default: { enabled: true, holdout_share: 0.1, revision: 4 } })
    if (path === '/context/workspaces') return json({ items: [{ workspace_id: 'ws-main', label: 'main', branch: 'main', observed_at: iso(60000) }], experimental_inclusion_available: false })
    if (path === '/references/status') return json(references(binding))
    if (path === '/scoreboard') return json(scoreboard(binding, Number(query.get('window_days') ?? 14)))
    if (path === '/injections') return json({ injections: [], next_cursor: null })
    if (path === '/controls/policy') {
      const level = query.get('level') ?? 'project'
      return json({
        contract_version: 'tricktic.memory.controls.v1', revision: 3, level, session_id: query.get('session_id') ?? undefined,
        desired: { mode: 'learn', paused: false, paused_until: null }, effective: { mode: 'learn', paused: false, paused_until: null },
        locked: false, application: 'enforced', application_reason: null, exclusions: level === 'account' ? ['**/.env', 'secrets/'] : ['*.pem'],
        inherited_exclusions: level === 'account' ? undefined : ['**/.env', 'secrets/'], allowed_processing_locations: ['local', 'cloud'],
        promote_sensitive: false, diagnostic_content_consent: false, coverage_complete: true,
      })
    }
    if (path === '/hosts')
      return json({
        contract_version: 'tricktic.memory.controls.v1', next_cursor: null, coverage_complete: true, coverage_state: 'Verified on all 2 connected computers.', coverage_reason: null,
        items: [
          { name: 'build-box', agents: ['claude', 'codex'], seen: 300000, own: { claude: 'off', codex: 'off' } },
          { name: 'laptop', agents: ['claude'], seen: 2 * DAY, own: { claude: 'unknown_version' } },
        ].map((h, i) => ({
          host: { id: uuid(rng(40 + i)), hostname: h.name }, kind: 'computer', daemon: { capabilities: [] }, agents: h.agents, builtin_memory: h.own,
          client_version: '0ec92312e3d6', state: 'connected', approved: true, connected_at: iso(30 * DAY), reported_at: iso(h.seen),
          last_seen_at: iso(h.seen), last_capture_at: iso(h.seen + 600000), allowed_actions: ['disconnect'],
        })),
      })
    if (path === '/hosts/connect')
      return json({ contract_version: 'tricktic.memory.controls.v1', command: 'curl -fsS https://memory.example/api/memory/v1/host/install.py | python3 - --url https://memory.example --code ABCDE-FGHJK-LMNPQ-RSTUV-WXYZ2', expires_at: Math.floor(now / 1000) + 1800, remote: false, approval_required: true })
    if ((m = path.match(/^\/items\/([^/]+)\/scope-preview$/))) {
      const target = (body as { target_scope?: { type: string; id: string } } | undefined)?.target_scope
      return json({ id: crypto.randomUUID(), digest: crypto.randomUUID(), expected_revision: 1, expires_at: new Date(now + 600000).toISOString(), target_scope: target, affected_ids: [m[1]], impact: 'Agents in every project will be able to recall this memory. Its history, sources and trust stay with it; this project keeps the earlier version as history.', conflicts: [] })
    }
    if (path === '/operations/backups') return json(backups())
    if (path === '/operations/backups/config') return json(backupConfig())
    if (path === '/operations/backups/run' && method === 'POST') return json(backups().items[0], 202)
    if (path === '/data/jobs') return json({ items: [] })
    return refuse(503, 'coverage_incomplete')
  }

  return {
    world,
    async fetch(url: string, init?: RequestInit): Promise<Response> {
      const u = new URL(url, 'http://preview.local/')
      const path = u.pathname.replace(/^.*api\/memory\/v1/, '')
      const headers = new Headers(init?.headers)
      const binding = headers.get('x-memory-binding') ?? all[0].scope.binding_id
      let body: unknown
      try { body = init?.body ? JSON.parse(String(init.body)) : undefined } catch { body = undefined }
      // A little latency so loading states and motion read as they would on a real service.
      await new Promise((resolve) => setTimeout(resolve, 60 + Math.random() * 120))
      return handle(init?.method ?? 'GET', path, u.searchParams, binding, body)
    },
  }
}
