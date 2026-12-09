/**
 * Synthetic memory at realistic volume, for the preview only. Everything here
 * is invented: no name, path or fact comes from a real memory. The same seed
 * always gives the same data, so screenshots are repeatable.
 */
import type { Binding, Item, Source } from '../src/memory/types'
import type { Edge, Entity } from '../src/memory/graph/types'
import type { Candidate } from '../src/memory/review/types'
import type { Activity } from '../src/memory/health/types'
import type { Pointer, Procedure } from '../src/memory/operational/types'

export function rng(seed: number) {
  let a = seed >>> 0
  const next = () => {
    a = (a + 0x6d2b79f5) >>> 0
    let t = a
    t = Math.imul(t ^ (t >>> 15), t | 1)
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61)
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296
  }
  return {
    next,
    int: (lo: number, hi: number) => lo + Math.floor(next() * (hi - lo + 1)),
    pick: <T,>(list: readonly T[]) => list[Math.floor(next() * list.length)],
    chance: (p: number) => next() < p,
  }
}

const hex = (r: ReturnType<typeof rng>, n: number) => Array.from({ length: n }, () => r.int(0, 15).toString(16)).join('')
export const uuid = (r: ReturnType<typeof rng>) => `${hex(r, 8)}-${hex(r, 4)}-4${hex(r, 3)}-a${hex(r, 3)}-${hex(r, 12)}`

export const PROJECTS = [
  { id: 'aurora-api', name: 'aurora-api', weight: 1 },
  { id: 'harbor-web', name: 'harbor-web', weight: 0.7 },
  { id: 'lumen-mobile', name: 'lumen-mobile', weight: 0.45 },
  { id: 'atlas-infra', name: 'atlas-infra', weight: 0.3 },
] as const

const TENANT = '0b6f1c9e-2d4a-4c7e-9f11-5a8b3c2d1e00'
const ACTOR = '6f9135f6-3d10-4f8c-9359-6ce0b94c5817'

export function bindings(now: number): Binding[] {
  const scope = (type: string, id: string, n: number) => ({
    tenant_id: TENANT,
    actor_id: ACTOR,
    authority_id: `auth-${id}`,
    authority_epoch: 3,
    binding_id: `bind-${id}`,
    binding_revision: 4 + n,
    grant_revision: 2,
    repository_id: type === 'project' ? `repo-${id}` : null,
    scope_type: type,
    upstream_owner_id: ACTOR,
    upstream_project_id: id,
    capabilities: ['memory.inspect', 'memory.manage_content', 'memory.recall'],
    sensitivities: ['normal', 'internal', 'sensitive'],
    read_only: false,
  })
  return [
    ...PROJECTS.map((p, i) => ({ scope: scope('project', p.id, i), expires_at: Math.floor(now / 1000) + 3600 })),
    { scope: scope('global_user', 'personal', 9), expires_at: Math.floor(now / 1000) + 3600 },
  ]
}

/* --- Vocabulary for believable memories about a software project. --- */
const COMPONENTS = [
  'billing service', 'auth gateway', 'search indexer', 'notification worker', 'session store', 'rate limiter',
  'feature flag client', 'upload pipeline', 'audit log', 'GraphQL schema', 'webhook relay', 'export job',
  'settings page', 'onboarding flow', 'payments adapter', 'cache layer', 'migration runner', 'CI pipeline',
  'release script', 'error reporter', 'image resizer', 'email templates', 'tenant router', 'metrics exporter',
]
const FILES = [
  'src/billing/invoice.rs', 'src/auth/session.ts', 'src/search/indexer.py', 'migrations/0042_tenants.sql',
  'apps/web/src/routes/settings.tsx', 'scripts/release.sh', 'docker/compose.dev.yml', '.github/workflows/ci.yml',
  'src/payments/stripe.rs', 'src/cache/redis.ts', 'apps/mobile/lib/sync.dart', 'infra/terraform/vpc.tf',
  'src/notify/worker.go', 'src/export/csv.rs', 'apps/web/vite.config.ts', 'src/flags/client.ts',
]
const TOOLS = ['pnpm', 'cargo', 'Playwright', 'Terraform', 'Postgres 17', 'Redis', 'Stripe', 'Sentry', 'Vite', 'Docker', 'k6', 'Grafana']
const PEOPLE = ['the owner', 'the release captain', 'the platform team', 'the mobile team', 'design review']

const FACTS: ((r: ReturnType<typeof rng>) => [string, string, string, string[]])[] = [
  (r) => { const c = r.pick(COMPONENTS), t = r.pick(TOOLS); return [`${cap(c)} runs on ${t}`, `The ${c} depends on ${t}; upgrading ${t} needs a matching change in the ${c} config.`, 'semantic', [slug(c), slug(t)]] },
  (r) => { const f = r.pick(FILES); return [`Edit ${f} through the generator`, `${f} is generated. Change the template and run the generator, or the next build overwrites the edit.`, 'procedural', ['codegen', 'gotcha']] },
  (r) => { const c = r.pick(COMPONENTS); return [`${cap(c)} tests need a scratch database`, `Run the ${c} tests against a disposable database; the shared one is read-only and the tests fail with a permissions error otherwise.`, 'procedural', ['tests', slug(c)]] },
  (r) => { const c = r.pick(COMPONENTS), p = r.pick(PEOPLE); return [`${cap(p)} owns the ${c}`, `Changes to the ${c} go through ${p}; open the PR as a draft and tag them before asking for review.`, 'semantic', ['ownership', slug(c)]] },
  (r) => { const c = r.pick(COMPONENTS), n = r.int(2, 30); return [`${cap(c)} timeout is ${n}s`, `The ${c} gives up after ${n} seconds. Long exports must be split into pages instead of raising the timeout.`, 'semantic', [slug(c), 'limits']] },
  (r) => { const t = r.pick(TOOLS); return [`Pin ${t} in CI`, `CI pins ${t}. A floating version broke the build twice; bump it in one PR with the lockfile.`, 'procedural', ['ci', slug(t)]] },
  (r) => { const c = r.pick(COMPONENTS); return [`Decision: keep the ${c} synchronous`, `We chose a synchronous ${c} for now: the queue added latency for no measured gain. Revisit above 200 requests per second.`, 'semantic', ['decision', slug(c)]] },
  (r) => { const f = r.pick(FILES), c = r.pick(COMPONENTS); return [`${cap(c)} lives in ${f}`, `Start reading the ${c} at ${f}; the rest of the folder is adapters.`, 'pointer', ['map', slug(c)]] },
  (r) => { const c = r.pick(COMPONENTS); return [`Session handoff: ${c} refactor`, `Stopped halfway through the ${c} refactor: the read path is done, the write path still uses the old client. Tests pass on both.`, 'episodic', ['handoff', slug(c)]] },
  (r) => { const t = r.pick(TOOLS), c = r.pick(COMPONENTS); return [`${t} flag for the ${c}`, `Use the --frozen flag with ${t} when building the ${c}; without it the lockfile drifts.`, 'procedural', [slug(t), 'build']] },
  (r) => { const c = r.pick(COMPONENTS); return [`${cap(c)} logs are sampled`, `Only one in ten ${c} requests is logged in production. Use the trace id to find the rest.`, 'semantic', ['observability', slug(c)]] },
  (r) => { const p = r.pick(PEOPLE); return [`Prefer small PRs`, `${cap(p)} prefers pull requests under 400 lines with the reason in the first sentence.`, 'note', ['preference', 'review']] },
]
const cap = (s: string) => s[0].toUpperCase() + s.slice(1)
const slug = (s: string) => s.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '')

export interface World {
  items: Map<string, Item[]>
  sources: Map<string, Source[]>
  entities: Map<string, Entity[]>
  edges: Map<string, Edge[]>
  candidates: Map<string, Candidate[]>
  activity: Activity[]
  pointers: Map<string, Pointer[]>
  procedures: Map<string, Procedure[]>
}

export function buildWorld(now: number, seed = 20261014): World {
  const r = rng(seed)
  const iso = (msAgo: number) => new Date(now - msAgo).toISOString()
  const DAY = 86400000
  const world: World = {
    items: new Map(), sources: new Map(), entities: new Map(), edges: new Map(),
    candidates: new Map(), activity: [], pointers: new Map(), procedures: new Map(),
  }
  const scopes = [...PROJECTS.map((p) => ({ id: p.id, type: 'project', weight: p.weight })), { id: 'personal', type: 'global_user', weight: 0.35 }]
  for (const s of scopes) {
    const binding = `bind-${s.id}`
    const count = Math.round(640 * s.weight)
    const items: Item[] = []
    for (let i = 0; i < count; i++) {
      const [title, content, kind, tags] = r.pick(FACTS)(r)
      const created = r.int(0, 120) * DAY + r.int(0, DAY)
      const id = `mem_${hex(r, 8)}-${hex(r, 4)}-${hex(r, 4)}`
      const status = r.chance(0.06) ? 'archived' : 'active'
      const confidence = r.pick(['confirmed', 'confirmed', 'confirmed', 'likely', 'likely', 'uncertain', ...(r.chance(0.1) ? ['outdated'] : [])])
      items.push({
        id, title, content, summary: content.split('. ')[0] + '.', kind, status, confidence,
        sensitivity: r.chance(0.08) ? 'internal' : r.chance(0.02) ? 'sensitive' : 'normal',
        tags, pinned: r.chance(0.04),
        scope: { type: s.type, id: s.id },
        created_at: iso(created), updated_at: iso(Math.max(0, created - r.int(0, 20) * DAY)),
        revision: r.int(1, 4), is_latest: true, trust_tier: r.pick(['owner', 'agent', 'agent', 'imported']),
        valid_from: iso(created), recorded_from: iso(created),
        staleness_flag: r.chance(0.05) ? 'source_changed' : null,
        allowed_actions: ['edit', 'archive', 'revise', 'scope_promote'],
      })
      world.sources.set(id, Array.from({ length: r.int(1, 3) }, () => ({
        id: uuid(r), type: r.pick(['session', 'session', 'commit', 'document', 'review']), source_id: `src-${hex(r, 10)}`,
        evidence_note: r.pick(['Said by the owner in session', 'Seen in a failing CI run', 'From the PR description', null]),
        created_at: iso(created + r.int(0, 3600000)),
      })))
    }
    items.sort((a, b) => b.created_at.localeCompare(a.created_at))
    world.items.set(binding, items)

    /* Graph: entities clustered by kind with hubs, so the layout has shape. */
    const kinds = ['feature', 'file', 'resource', 'person', 'task', 'concept', 'service']
    const pools: Record<string, string[]> = {
      feature: COMPONENTS, file: FILES, resource: TOOLS, person: PEOPLE,
      task: COMPONENTS.map((c) => `move ${c} to v2`), concept: ['idempotency', 'tenancy', 'rate limits', 'retries', 'feature flags', 'caching', 'pagination', 'observability', 'migrations', 'access control', 'backpressure', 'schemas'],
      service: ['Postgres', 'Redis', 'S3 bucket', 'Stripe API', 'Sentry', 'SMTP relay', 'CDN', 'Auth0', 'OpenSearch'],
    }
    // `?entities=300` sizes every project's graph, for measuring the graph at the service's cap.
    const sized = typeof location === 'undefined' ? NaN : Number(new URLSearchParams(location.search).get('entities'))
    const entityCount = sized > 0 ? Math.min(300, sized) : Math.round(240 * s.weight)
    const entities: Entity[] = []
    const seen = new Set<string>()
    for (let i = 0; entities.length < entityCount && i < entityCount * 12; i++) {
      const kind = r.pick(kinds)
      let name = r.pick(pools[kind]) + (r.chance(0.25) ? ` ${r.pick(['v2', 'client', 'jobs', 'api', 'tests', 'config'])}` : '')
      if (sized > 0 && seen.has(kind + name)) name = `${name} ${r.pick(['eu', 'us', 'beta', 'legacy', 'next', 'canary', 'shard'])} ${r.int(2, 99)}`
      if (seen.has(kind + name)) continue
      seen.add(kind + name)
      entities.push({
        id: `ent_${hex(r, 12)}`, canonical_name: name, kind, scope_type: s.type, scope_id: s.id,
        item_count: Math.max(1, Math.round(Math.pow(r.next(), 3) * 60)), revision: r.int(1, 3),
        allowed_actions: ['rename', 'merge'], updated_at: iso(r.int(0, 60) * DAY),
      })
    }
    entities.sort((a, b) => b.item_count - a.item_count)
    world.entities.set(binding, entities)
    const relations = ['uses', 'depends_on', 'owned_by', 'part_of', 'replaces', 'configured_by', 'calls', 'tested_by']
    const edges: Edge[] = []
    const keyOf = new Set<string>()
    for (let i = 0; i < entities.length * 2.4; i++) {
      // Preferential attachment: well-known entities collect more links.
      const a = entities[Math.floor(Math.pow(r.next(), 1.8) * entities.length)]
      const b = entities[r.int(0, entities.length - 1)]
      if (a.id === b.id || keyOf.has(a.id + b.id)) continue
      keyOf.add(a.id + b.id)
      const evidence = items[r.int(0, items.length - 1)]
      edges.push({
        id: `edge_${hex(r, 12)}`, source_entity_id: b.id, target_entity_id: a.id, relation_kind: r.pick(relations),
        confidence: r.pick(['confirmed', 'likely', 'likely', 'uncertain']), valid_from: evidence.created_at,
        valid_until: r.chance(0.05) ? iso(r.int(0, 10) * DAY) : null, evidence_memory_item_id: evidence.id,
        provenance: { quote: evidence.summary },
      })
    }
    world.edges.set(binding, edges)

    /* Review queue. */
    const candidates: Candidate[] = []
    for (let i = 0; i < Math.round(48 * s.weight); i++) {
      const [title, content, kind, tags] = r.pick(FACTS)(r)
      const verdict = r.pick(['keep', 'keep', 'unsure', 'reject', null])
      candidates.push({
        id: `memcand_${hex(r, 8)}-${hex(r, 4)}`, title, content, summary: content.split('. ')[0] + '.', kind,
        status: 'pending', confidence: r.pick(['likely', 'uncertain', 'confirmed']), sensitivity: 'normal', tags,
        scope: { type: s.type, id: s.id }, created_at: iso(r.int(0, 9) * DAY + r.int(0, DAY)), updated_at: iso(r.int(0, 2) * DAY),
        revision: 1, review_reason: r.pick(['Judge unsure about the claim', 'Conflicts with an existing memory', 'New fact from session', 'Low distill score']),
        judge_verdict: verdict, judge_rationale: verdict ? r.pick(['Specific, verifiable and useful for later sessions.', 'Repeats an existing memory with a different number.', 'Too tied to one session to help later.', 'Claim is plausible but the source is a guess.']) : null,
        metadata: { distill_quality_judge: { score: Math.round(r.next() * 100) / 100 } },
        allowed_actions: ['promote', 'reject', 'defer', 'merge'],
      })
    }
    world.candidates.set(binding, candidates)

    /* Pointers and procedures. */
    world.pointers.set(binding, Array.from({ length: Math.round(36 * s.weight) }, (_, i) => {
      const f = r.pick(FILES)
      const broken = r.chance(0.12)
      return {
        id: `ptr_${hex(r, 10)}`, label: `${cap(r.pick(COMPONENTS))} entry point`, scope: { type: s.type, id: s.id },
        status: broken ? 'broken' : 'active', revision: r.int(1, 5), allowed_actions: ['repair', 'validate'],
        updated_at: iso(r.int(0, 30) * DAY), current_revision_id: `ptrrev_${i}_${hex(r, 6)}`, resolver_kind: 'repository_path',
        resolver_target_id: `repo-${s.id}`, paths: [f], object_refs: [{ type: 'file', id: f }],
        broken_reason: broken ? 'Path no longer exists at main' : null, host_state: r.pick(['online', 'online', 'offline']),
      }
    }))
    world.procedures.set(binding, Array.from({ length: Math.round(20 * s.weight) }, () => {
      const c = r.pick(COMPONENTS)
      const ok = r.int(0, 14), bad = r.int(0, 4)
      const id = `proc_${hex(r, 10)}`
      return {
        id, title: `Release the ${c}`, scope: { type: s.type, id: s.id }, status: 'active',
        revision: r.int(1, 4), allowed_actions: ['repair', 'record_outcome'], updated_at: iso(r.int(0, 40) * DAY),
        steps: [`Run the ${c} tests`, 'Bump the version', 'Open the PR with the changelog', 'Wait for checks', 'Merge and tag'],
        success_criteria: ['Checks pass on the merge commit', 'Tag pushed'], successful_outcomes: ok, failed_outcomes: bad,
        latest_outcome: ok + bad ? { id: `out_${hex(r, 8)}`, procedure_id: id, run_id: `run_${hex(r, 8)}`, status: r.chance(0.8) ? 'succeeded' : 'failed', usefulness_score: Math.round(r.next() * 100) / 100, created_at: iso(r.int(0, 10) * DAY) } : null,
        linkage_state: 'linked',
      }
    }))
  }

  /* Pipeline activity across the account. */
  const stages = ['capture', 'distill', 'judge', 'promote', 'embed', 'entities', 'recall']
  for (let i = 0; i < 60; i++) {
    const stage = r.pick(stages)
    world.activity.push({
      id: `act_${hex(r, 10)}`, stage, state: r.chance(0.9) ? 'succeeded' : r.pick(['failed', 'retrying']), purpose: 'user',
      at: iso(i * r.int(8, 40) * 60000), job_id: `job_${hex(r, 8)}`,
    })
  }
  return world
}
