import { AskHeader, AskTabs } from '../recall/Recall'
import { Meter } from '../../ui/charts'
import { When } from '../../ui/parts'
import { useCallback, useEffect, useRef, useState } from 'react'
import { clearsContent, MemoryError, supports } from '../client'
import type { PanelProps } from '../registry'
import { Failure, useResource } from '../resource'
import { TaskReadyEvidence } from './TaskReady'
import { References } from './References'
import { sectionNames, validPack, type Pack } from './types'
import '../operational/operational.css'
export function Context({ client, caps, openItem, navigate }: PanelProps) {
  const [kind, setKind] = useState('board_unit'),
    [subject, setSubject] = useState(''),
    [budget, setBudget] = useState(4000)
  const [deliveryUnavailable, setDeliveryUnavailable] = useState(false)
  const redact = useCallback(() => {
    setPack(undefined)
    setDeliveryUnavailable(true)
  }, [])
  const [commit, setCommit] = useState('')
  const [workspace, setWorkspace] = useState(''),
    [experimental, setExperimental] = useState(false)
  const [workspaces, setWorkspaces] = useState<WorkspaceChoice[]>([])
  const [workspaceError, setWorkspaceError] = useState<unknown>()
  const [experimentalAllowed, setExperimentalAllowed] = useState(false)
  const workspaceSupported = supports(caps, 'GET', '/context/workspaces') && caps.fence?.mode !== 'off'
  useEffect(() => {
    active.current?.abort()
    setPending(false)
    setDeliveryUnavailable(false)
    setWorkspace('')
    setWorkspaces([])
    setExperimental(false)
    setExperimentalAllowed(false)
    setPack(undefined)
    setWorkspaceError(undefined)
    if (!workspaceSupported) return
    const abort = new AbortController()
    void client
      .request<{
        items: WorkspaceChoice[]
        experimental_inclusion_available?: boolean
      }>('/context/workspaces', abort.signal)
      .then(({ data }) => {
        if (!Array.isArray(data.items) || data.items.length > 50 || !data.items.every(validWorkspace))
          throw new MemoryError('upstream_invalid_response')
        if (!abort.signal.aborted) {
          setWorkspaces(data.items)
          setExperimentalAllowed(data.experimental_inclusion_available === true)
          setWorkspaceError(undefined)
        }
      })
      .catch((e) => {
        if (!abort.signal.aborted) setWorkspaceError(e)
      })
    return () => abort.abort()
  }, [client, workspaceSupported, caps.scope.binding_id])
  const [pack, setPack] = useState<Pack>(),
    [pending, setPending] = useState(false),
    [error, setError] = useState<unknown>()
  const active = useRef<AbortController | undefined>(undefined)
  useEffect(() => () => active.current?.abort(), [client])
  const allowed =
    supports(caps, 'POST', '/context-pack') &&
    caps.scope.capabilities.includes('recall') &&
    caps.fence &&
    caps.fence.mode !== 'off'
  const load = async () => {
    if (!allowed || pending || !subject.trim() || budget < 1 || budget > 16000 || !Number.isInteger(budget))
      return
    const controller = new AbortController()
    active.current = controller
    setPending(true)
    setError(undefined)
    setDeliveryUnavailable(false)
    setPack(undefined)
    try {
      const p = (
        await client.request<Pack>('/context-pack', controller.signal, {
          readOnly: true,
          method: 'POST',
          path: '/context-pack',
          key: crypto.randomUUID(),
          fence: caps.fence!,
          body: {
            subject: {
              kind,
              [kind === 'task' ? 'task_id' : kind === 'board_unit' ? 'unit_id' : 'text']: subject.trim(),
              path_hints: [],
            },
            repository: caps.scope.upstream_project_id,
            profile: 'custom',
            max_tokens: budget,
            ...(workspace
              ? {
                  source_id: workspace,
                  observation_id: workspaces.find((w) => w.source_id === workspace)?.observation_id,
                }
              : {}),
            include_historical_workspaces: experimental,
          },
        })
      ).data
      if (!validPack(p) || p.reference_snapshot.repository !== caps.scope.upstream_project_id)
        throw new MemoryError('upstream_invalid_response')
      if (!controller.signal.aborted) setPack(p)
    } catch (e) {
      if (!controller.signal.aborted) {
        setError(e)
        if (clearsContent(e)) {
          setPack(undefined)
          setSubject('')
          setCommit('')
        }
      }
    } finally {
      if (!controller.signal.aborted) setPending(false)
    }
  }
  return (
    <section className="ui-page" aria-label="Context evidence">
      <AskHeader>What an agent receives when it starts work: memories and code references, within a budget.</AskHeader>
      <AskTabs value="session" navigate={navigate} />
      <div className="st-card ui-pad ui-context-form">
      <div className="ui-chips">
        <WorkspaceControls
          items={workspaces}
          value={workspace}
          onChange={(v) => {
            setWorkspace(v)
            setPack(undefined)
          }}
          experimental={experimental}
          onExperimental={(v) => {
            setExperimental(v)
            setPack(undefined)
          }}
          experimentalAllowed={experimentalAllowed}
          disabled={pending || !allowed}
        />
        {workspaceError !== undefined && (
          <p role="status">
            Workspace evidence is unavailable. Project context still excludes experimental findings unless you
            choose to include them.
          </p>
        )}
        <label className="ui-filter">
          Subject kind
          <select value={kind} disabled={pending} onChange={(e) => setKind(e.target.value)}>
            <option value="board_unit">Board card</option>
            <option value="task">Task</option>
            <option value="free_text">Question</option>
          </select>
        </label>
        <label className="ui-filter ui-grow-input">
          Context subject
          <input
            value={subject}
            maxLength={kind === 'free_text' ? 8000 : 128}
            disabled={pending}
            onChange={(e) => setSubject(e.target.value)}
          />
        </label>
        <label className="ui-filter">
          Context token budget
          <input
            type="number"
            min="1"
            max="16000"
            value={budget}
            onChange={(e) => setBudget(Number(e.target.value))}
            disabled={pending}
          />
        </label>
        <label className="ui-filter">
          Compare with commit
          <input value={commit} maxLength={64} onChange={(e) => setCommit(e.target.value)} />
        </label>
      </div>
      <p className="ui-faint ui-small">The comparison commit is your choice for checking; it is not proof of what is checked out.</p>
      <button
        className="st-btn primary"
        disabled={
          !allowed || pending || !subject.trim() || !Number.isInteger(budget) || budget < 1 || budget > 16000
        }
        onClick={() => void load()}
      >
        Compose context pack
      </button>
      </div>
      {!allowed && (
        <p>
          Context retrieval unavailable: verify the source adapter, recall permission and inherited mode. Off
          prevents retrieval.
        </p>
      )}
      {pending && (
        <>
          <p role="status">Composing bounded context…</p>
          <button type="button" className="st-btn sm"
            onClick={() => {
              active.current?.abort()
              setPending(false)
            }}
          >
            Cancel context request
          </button>
        </>
      )}
      {error !== undefined && <Failure error={error} retry={() => void load()} />}
      {deliveryUnavailable && (
        <p role="status">
          Retained pack evidence is unavailable under the current policy or source state. Compose a new
          authorized pack.
        </p>
      )}
      {pack && (
        <>
          <PackEvidence pack={pack} commit={commit} openItem={openItem} />
          <DeliveryHistory client={client} caps={caps} packId={pack.pack_id} redact={redact} />
        </>
      )}
      <TaskReadyEvidence client={client} caps={caps} />
      <References client={client} caps={caps} />
    </section>
  )
}
interface Delivery {
  receipt_id: string
  surface: string
  sequence: number
  created_at: string
  task_ready?: { metric_version?: string; eligible?: boolean; first_mutation_sequence?: number | null } | null
}
interface Retained {
  evidence_state: string
  deliveries: Delivery[]
}
function DeliveryHistory({
  client,
  caps,
  packId,
  redact,
}: Pick<PanelProps, 'client' | 'caps'> & { packId: string; redact: () => void }) {
  const allowed = supports(caps, 'GET', '/context/packs/{pack_id}') && caps.fence?.mode !== 'off'
  const state = useResource<Retained>(
    `${caps.scope.binding_id}:${packId}:${allowed}:${JSON.stringify(caps.fence)}`,
    async (signal) => {
      if (!allowed) return { evidence_state: 'unsupported', deliveries: [] }
      const { data } = await client.request<Retained>(`/context/packs/${encodeURIComponent(packId)}`, signal)
      if (
        !['available', 'unavailable'].includes(data.evidence_state) ||
        !Array.isArray(data.deliveries) ||
        data.deliveries.length > 50 ||
        data.deliveries.some(
          (d) =>
            !d ||
            typeof d.receipt_id !== 'string' ||
            d.receipt_id.length > 128 ||
            !['prompt', 'managed_launch', 'proactive'].includes(d.surface) ||
            !Number.isSafeInteger(d.sequence) ||
            d.sequence < 0 ||
            typeof d.created_at !== 'string' ||
            d.created_at.length > 128,
        )
      )
        throw new MemoryError('upstream_invalid_response')
      return data
    },
  )
  useEffect(() => {
    if (state.data?.evidence_state === 'unavailable' || clearsContent(state.error)) redact()
  }, [state.data, state.error, redact])
  return (
    <section aria-label="Observed context delivery">
      <h3>Observed delivery evidence</h3>
      {allowed && (
        <button type="button" className="st-btn sm" disabled={state.loading} onClick={state.refresh}>
          Refresh delivery evidence
        </button>
      )}
      {state.loading && allowed && <p role="status">Loading delivery evidence…</p>}
      {state.error !== undefined && <Failure error={state.error} retry={state.refresh} />}
      {state.data && <DeliveryEvidence deliveries={state.data.deliveries} />}
      {!allowed && (
        <p>
          Delivery inspection is unavailable from this authority. Composition alone does not prove injection.
        </p>
      )}
    </section>
  )
}
export function DeliveryEvidence({ deliveries }: { deliveries: Delivery[] }) {
  return deliveries.length ? (
    <ul>
      {deliveries.map((d) => (
        <li key={d.receipt_id}>
          {d.surface.replaceAll('_', ' ')} · {d.created_at} · delivery sequence {d.sequence}
          <p>
            {d.task_ready?.metric_version === 'task-ready/v1' && d.task_ready.eligible === true
              ? 'Observed delivery before first mutation.'
              : 'Task readiness is unverified: complete ordered first-edit evidence is required.'}
          </p>
        </li>
      ))}
    </ul>
  ) : (
    <p>No recorded delivery. A composed pack is not injection evidence.</p>
  )
}
interface WorkspaceChoice {
  source_id: string
  observation_id: string
  session_id: string
  agent: string
  branch_ref?: string | null
  commit_oid?: string | null
}
function validWorkspace(w: WorkspaceChoice) {
  const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i
  return (
    w &&
    typeof w.source_id === 'string' &&
    uuid.test(w.source_id) &&
    typeof w.observation_id === 'string' &&
    uuid.test(w.observation_id) &&
    typeof w.session_id === 'string' &&
    w.session_id.length <= 128 &&
    typeof w.agent === 'string' &&
    w.agent.length <= 64 &&
    (w.branch_ref == null || (typeof w.branch_ref === 'string' && w.branch_ref.length <= 320))
  )
}
export function WorkspaceControls({
  items,
  value,
  onChange,
  experimental,
  onExperimental,
  experimentalAllowed,
  disabled,
}: {
  items: WorkspaceChoice[]
  value: string
  onChange: (v: string) => void
  experimental: boolean
  onExperimental: (v: boolean) => void
  experimentalAllowed: boolean
  disabled: boolean
}) {
  return (
    <>
      <label>
        Workspace context
        <select value={value} disabled={disabled} onChange={(e) => onChange(e.target.value)}>
          <option value="">Project context · no verified workspace selected</option>
          {items.map((w) => (
            <option key={w.source_id} value={w.source_id}>
              {w.agent} · {w.branch_ref ?? 'Detached or unknown branch'} · session {w.session_id.slice(0, 8)}
            </option>
          ))}
        </select>
      </label>
      <label>
        <input
          type="checkbox"
          checked={experimental}
          disabled={disabled || !experimentalAllowed}
          onChange={(e) => onExperimental(e.target.checked)}
        />
        Include authorized experimental workspaces
      </label>
      <p>
        Workspace selection uses enrolled source evidence. Branch names are labels; merging a branch does not
        promote its findings.
      </p>
    </>
  )
}
export function PackEvidence({
  pack: p,
  commit,
  openItem,
}: {
  pack: Pack
  commit: string
  openItem: (id: string) => void
}) {
  const snapshot = p.reference_snapshot
  return (
    <section aria-label="Context pack" className="st-card ui-pad ui-pack">
      <div className="ui-row-head"><h3>Pack {p.pack_id}</h3><span className="ui-faint ui-small">Generated <When at={p.generated_at} /> · {p.schema_version}</span></div>
      <PackBar pack={p} />
      <dl className="memory-operational-facts">
        <dt>Repository</dt>
        <dd>{snapshot.repository}</dd>
        <dt>Reference freshness</dt>
        <dd>
          {snapshot.freshness_state} · indexed {snapshot.indexed_at ?? 'Unavailable'}
        </dd>
        <dt>Derived from commit</dt>
        <dd>{snapshot.derived_from_commit ?? 'Unavailable'}</dd>
        <dt>Reported head</dt>
        <dd>{snapshot.head_commit ?? 'Unavailable'}</dd>
      </dl>
      <p>
        {!snapshot.derived_from_commit
          ? 'Reference source adapter unavailable; no current source evidence is claimed.'
          : !commit
            ? 'Workspace/commit applicability unverified. Compare against an observed commit before using this as revision evidence.'
            : snapshot.derived_from_commit === commit
              ? 'Matches the comparison commit; current workspace observation remains unverified.'
              : 'Wrong revision: reference snapshot differs from the comparison commit. Refresh the source index before relying on it.'}
      </p>
      <p>
        {p.budget.used_tokens} / {p.budget.max_tokens} tokens · estimator {p.budget.estimator} ·{' '}
        {p.budget.truncated ? 'Partial: budget truncated' : 'No budget truncation reported'}
      </p>
      <ul>
        {p.warnings.map((w, i) => (
          <li key={i}>{w}</li>
        ))}
      </ul>
      {sectionNames.map((name, index) => {
        const s = p.sections[name]
        return (
          <section key={name} className="ui-pack-section">
            <h4><i style={{ background: `var(--series-${(index % 7) + 1})` }} />{name.replaceAll('_', ' ')}</h4>
            {!s ? (
              <p>Unavailable: source adapter did not report this section.</p>
            ) : (
              <>
                <p>
                  {s.status}
                  {s.status_reason ? ` · ${s.status_reason.replaceAll('_', ' ')}` : ''} · {s.entries.length}{' '}
                  entries
                  {s.budget ? ` · ${s.budget.omitted_entries} omitted` : ''}
                </p>
                <ul>
                  {s.entries.map((e) => (
                    <li key={e.entry_id}>
                      <strong>{e.title ?? e.path ?? e.entry_id}</strong>
                      <p>{e.summary ?? 'Summary unavailable'}</p>
                      {e.memory_item_id && (
                        <button type="button" className="st-btn sm" data-memory-id={e.memory_item_id} onClick={() => openItem(e.memory_item_id!)}>
                          Open context memory detail
                        </button>
                      )}
                      <ul>
                        {e.provenance.map((r, i) => (
                          <li key={i}>
                            {r.plane} · {r.source_kind} · {r.source_ref} · revision {r.revision} · commit{' '}
                            {r.derived_from_commit ?? 'Unavailable'}
                            {r.path && ` · ${r.path}`}
                          </li>
                        ))}
                      </ul>
                      {!e.provenance.length && <p>Source provenance unavailable.</p>}
                    </li>
                  ))}
                </ul>
              </>
            )}
          </section>
        )
      })}
    </section>
  )
}

/** The pack by section: entries per section as one bar, and the token budget it used. */
function PackBar({ pack }: { pack: Pack }) {
  const rows = sectionNames.map((name, index) => ({ name, count: pack.sections[name]?.entries.length ?? 0, series: (index % 7) + 1 }))
  const total = rows.reduce((s, r) => s + r.count, 0)
  return (
    <div className="ui-packbar">
      <div className="ui-kindbar ui-packbar-bar" role="img" aria-label={rows.map((r) => `${r.name.replaceAll('_', ' ')}: ${r.count}`).join(', ')}>
        {rows.filter((r) => r.count).map((r) => <i key={r.name} className="ui-grow" style={{ width: `${(r.count / Math.max(1, total)) * 100}%`, background: `var(--series-${r.series})` }} />)}
      </div>
      <div className="ui-kindbar-legend">{rows.map((r) => <span key={r.name}><i style={{ background: `var(--series-${r.series})` }} />{r.name.replaceAll('_', ' ')} {r.count}</span>)}</div>
      <div className="ui-progress-line">
        <Meter value={pack.budget.used_tokens / Math.max(1, pack.budget.max_tokens)} label="Tokens used" />
        <span className="ui-faint ui-small">{pack.budget.used_tokens.toLocaleString('en-US')} of {pack.budget.max_tokens.toLocaleString('en-US')} tokens{pack.budget.truncated ? ' · cut to fit' : ''}</span>
      </div>
    </div>
  )
}
