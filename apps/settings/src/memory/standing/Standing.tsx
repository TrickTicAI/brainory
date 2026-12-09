/**
 * EX-162: the owner's standing instructions on one page, across every
 * project. The account-wide switch and each instruction's add, edit and remove
 * go through the owner routes of the scope they belong to; nothing here is a
 * setting of the project picked in the menu.
 */
import { useMemo, useState, type FormEvent } from 'react'
import { PlusIcon, RefreshIcon, SparkIcon } from '../../icons'
import { EmptyState, Notice, PageHeader, Pill } from '../../kit'
import { MemoryClient, MemoryError, extension, type Mutation } from '../client'
import type { PanelProps } from '../registry'
import { Failure, useResource } from '../resource'
import type { Binding, Capabilities, Fence, Item } from '../types'
import { OwnerRulesCard, loadOwnerRules, type OwnerRulesView } from './OwnerRules'
import './standing.css'

export interface Designation {
  version: 1
  key: string
  intent: 'owner_instruction' | 'owner_decision'
  reason: string
  qualifications: string
}
export type Instruction = Item & { durable_instruction: Designation }
export interface Delivery {
  enabled: boolean
  source: 'account_default' | 'project_policy' | 'project_policy_off' | 'off'
}
export interface StandingDefault {
  revision: number
  enabled: boolean
  max_bytes: number
}
/** One scope the owner may manage: its client, what it offers, and what it holds. */
export interface ScopeView {
  binding: Binding
  client: MemoryClient
  caps: Capabilities
  delivery?: Delivery
  items: Instruction[]
  truncated: boolean
  offered: boolean
}
export interface View {
  scopes: ScopeView[]
  own?: ScopeView
  standingDefault?: StandingDefault
  /** EX-184: owner rules by kind of work, read from the owner's own memory only. */
  rules?: OwnerRulesView
  rulesFailure?: unknown
}

const LIST = '/standing-instructions'
const DEFAULT = '/standing-default'
export const SIZES = [2000, 4000, 8000] as const
export const scopeName = (binding: Binding) =>
  binding.scope.scope_type === 'global_user' ? 'Every project' : binding.scope.upstream_project_id

const validDesignation = (d: unknown): d is Designation => {
  const v = d as Designation
  return Boolean(v) && typeof v.key === 'string' && typeof v.reason === 'string' && typeof v.qualifications === 'string'
}
const validDelivery = (d: unknown): d is Delivery =>
  Boolean(d) && typeof (d as Delivery).enabled === 'boolean' && typeof (d as Delivery).source === 'string'

/** A topic key the service accepts: letters, digits, `-`, `_` and `.`, at most 80. */
export function topicKey(text: string, suffix = crypto.randomUUID().slice(0, 6)) {
  const words = text.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 60).replace(/-+$/, '')
  return `${words || 'instruction'}-${suffix}`
}

export async function load(signal: AbortSignal): Promise<View> {
  const bindings = await new MemoryClient().bindings(signal)
  const scopes = await Promise.all(
    bindings.map(async (binding): Promise<ScopeView> => {
      const client = new MemoryClient(binding.scope.binding_id)
      const caps = await client.capabilities(signal)
      if (!extension(caps, 'GET', LIST)) return { binding, client, caps, items: [], truncated: false, offered: false }
      const reply = (await client.request<{ delivery?: unknown; items?: unknown; truncated?: unknown }>(LIST, signal)).data
      if (!Array.isArray(reply?.items) || !validDelivery(reply.delivery) ||
        !reply.items.every((item) => typeof item?.id === 'string' && validDesignation(item.durable_instruction)))
        throw new MemoryError('upstream_invalid_response')
      return { binding, client, caps, delivery: reply.delivery, items: reply.items as Instruction[], truncated: reply.truncated === true, offered: true }
    }),
  )
  const own = scopes.find((s) => s.binding.scope.scope_type === 'global_user')
  let standingDefault: StandingDefault | undefined
  if (own && extension(own.caps, 'GET', DEFAULT)) {
    const reply = (await own.client.request<StandingDefault>(DEFAULT, signal)).data
    if (typeof reply?.enabled !== 'boolean' || typeof reply.revision !== 'number' || typeof reply.max_bytes !== 'number')
      throw new MemoryError('upstream_invalid_response')
    standingDefault = reply
  }
  return { scopes, own, standingDefault, ...(await loadOwnerRules(own, signal)) }
}

/** Whether this scope's owner routes may be written right now. */
export const writable = (scope: ScopeView, method: 'POST' | 'PATCH' | 'PUT', path: string) =>
  Boolean(scope.caps.fence) && !scope.caps.scope.read_only &&
  (path.startsWith('/items/')
    ? scope.caps.operations.includes('PATCH /api/v1/memory/items/{item_id}')
    : extension(scope.caps, method, path))

interface Draft {
  binding: string
  content: string
  reason: string
  qualifications: string
}
const empty = (binding = ''): Draft => ({ binding, content: '', reason: '', qualifications: '' })
export const draftProblem = (draft: Draft) =>
  !draft.content.trim() ? 'Write the instruction.'
    : new TextEncoder().encode(draft.content).length > 4000 ? 'The instruction is longer than 4,000 bytes.'
      : !draft.reason.trim() ? 'Say why, so an agent can judge edge cases.'
        : draft.reason.length > 1000 || draft.qualifications.length > 1000 ? 'Why and Exceptions take up to 1,000 characters each.'
          : undefined

export function Standing(_: PanelProps) {
  const view = useResource('standing', load)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()
  const [done, setDone] = useState('')
  const [adding, setAdding] = useState(false)
  const [editing, setEditing] = useState<string>()
  const [removing, setRemoving] = useState<string>()
  // Which card the last change came from, so its outcome shows beside it.
  const [origin, setOrigin] = useState<'instructions' | 'rules'>('instructions')

  const send = async (scope: ScopeView, request: Omit<Mutation, 'key' | 'fence'>, message: string, from: typeof origin = 'instructions') => {
    if (busy || !scope.caps.fence) return false
    setBusy(true)
    setError(undefined)
    setDone('')
    setOrigin(from)
    try {
      await scope.client.request(request.path, new AbortController().signal,
        { ...request, key: crypto.randomUUID(), fence: scope.caps.fence as Fence })
      setDone(message)
      setAdding(false)
      setEditing(undefined)
      setRemoving(undefined)
      view.refresh()
      return true
    } catch (failure) {
      setError(failure)
      // The list may have moved on under a refused or unconfirmed write.
      view.refresh()
      return false
    } finally {
      setBusy(false)
    }
  }

  const data = view.data
  const rows = useMemo(
    () => (data?.scopes ?? []).flatMap((scope) => scope.items.map((item) => ({ scope, item })))
      .sort((a, b) => Number(b.scope === data?.own) - Number(a.scope === data?.own) ||
        scopeName(a.scope.binding).localeCompare(scopeName(b.scope.binding)) ||
        a.item.durable_instruction.key.localeCompare(b.item.durable_instruction.key)),
    [data],
  )
  const offered = data?.scopes.filter((s) => s.offered) ?? []
  const targets = offered.filter((s) => writable(s, 'POST', LIST))
  const outcome = (
    <div aria-live="polite" className="memory-standing-outcome">
      {done && <Notice tone="ok" role="status">{done}</Notice>}
      {error !== undefined && <Failure error={error} />}
    </div>
  )

  return (
    <section className="ui-page memory-standing" aria-label="Standing instructions">
      <PageHeader icon={<SparkIcon />} tone="agents" title="Standing instructions"
        actions={<button type="button" className="st-btn sm ghost" onClick={view.refresh}><RefreshIcon size={13} />Refresh</button>}>
        Rules every new agent session gets at its first task, without anyone repeating them.
      </PageHeader>
      {view.loading && !data && <p role="status" className="ui-muted">Loading standing instructions…</p>}
      {view.error !== undefined && <Failure error={view.error} retry={view.refresh} />}
      {data && !offered.length && (
        <Notice tone="info" role="status">This memory service does not offer standing instructions yet. Nothing was changed.</Notice>
      )}
      {data && offered.length > 0 && (
        <>
          <DeliveryCard view={data} busy={busy}
            save={(enabled, max_bytes) => data.own && data.standingDefault && send(data.own, {
              method: 'PUT', path: DEFAULT, revision: data.standingDefault.revision, body: { enabled, max_bytes },
            }, enabled ? 'Delivery is on for every project. New sessions get these instructions from their next task.'
              : 'Delivery is off. New sessions no longer get these instructions.')} />
          {origin === 'instructions' && outcome}
          <section className="st-card ui-pad">
            <div className="ui-row-head">
              <h3 className="ui-card-title">Instructions ({rows.length})</h3>
              {!adding && (
                <button type="button" className="st-btn sm primary" disabled={!targets.length || busy}
                  onClick={() => { setAdding(true); setEditing(undefined); setDone('') }}>
                  <PlusIcon size={13} />Add instruction
                </button>
              )}
            </div>
            {adding && (
              <InstructionForm title="New instruction" targets={targets} initial={empty(data.own && targets.includes(data.own) ? data.own.binding.scope.binding_id : targets[0]?.binding.scope.binding_id)}
                busy={busy} submit="Add instruction" cancel={() => setAdding(false)}
                save={(draft) => {
                  const scope = targets.find((s) => s.binding.scope.binding_id === draft.binding)
                  if (!scope) return
                  void send(scope, {
                    method: 'POST', path: LIST,
                    body: { content: draft.content.trim(), durable_instruction: {
                      version: 1, key: topicKey(draft.content), intent: 'owner_instruction',
                      reason: draft.reason.trim(), qualifications: draft.qualifications.trim() } },
                  }, `Added for ${scopeName(scope.binding)}. The next new session receives it.`)
                }} />
            )}
            {!rows.length && !adding && (
              <EmptyState title="No standing instructions yet">
                Add a rule you keep repeating to agents, such as how to end a report or what never to touch.
              </EmptyState>
            )}
            <ul className="ui-rows memory-standing-list">
              {rows.map(({ scope, item }) => {
                const d = item.durable_instruction
                const canEdit = writable(scope, 'PATCH', `/items/${item.id}`) && item.revision !== undefined
                const patch = (body: Record<string, unknown>, message: string) => send(scope, {
                  method: 'PATCH', path: `/items/${encodeURIComponent(item.id)}`, revision: item.revision,
                  body: { operation: 'edit', expected_revision: Number(item.revision), ...body },
                }, message)
                return (
                  <li key={item.id} data-standing-id={item.id}>
                    {editing === item.id ? (
                      <InstructionForm title="Edit instruction" fixedScope={scopeName(scope.binding)} busy={busy} submit="Save changes"
                        initial={{ binding: scope.binding.scope.binding_id, content: item.content, reason: d.reason, qualifications: d.qualifications }}
                        cancel={() => setEditing(undefined)}
                        save={(draft) => void patch({
                          content: draft.content.trim(),
                          durable_instruction: { ...d, reason: draft.reason.trim(), qualifications: draft.qualifications.trim() },
                        }, 'Saved. The next new session receives the new wording.')} />
                    ) : (
                      <article className="memory-standing-item">
                        <div className="ui-inline">
                          <Pill tone={scope === data.own ? 'info' : 'off'}>{scopeName(scope.binding)}</Pill>
                          {scope.delivery && !scope.delivery.enabled && <Pill tone="warn">Not being delivered</Pill>}
                        </div>
                        <p className="memory-standing-text">{item.content}</p>
                        <p className="ui-small ui-muted"><b>Why:</b> {d.reason}</p>
                        {d.qualifications && <p className="ui-small ui-muted"><b>Exceptions:</b> {d.qualifications}</p>}
                        <div className="ui-inline">
                          <button type="button" className="st-btn sm" disabled={!canEdit || busy}
                            onClick={() => { setEditing(item.id); setAdding(false); setRemoving(undefined); setDone('') }}>Edit</button>
                          {removing === item.id ? (
                            <>
                              <button type="button" className="st-btn sm danger" disabled={busy}
                                onClick={() => void patch({ durable_instruction: null },
                                  'Removed. New sessions no longer receive it; the memory stays in your Library.')}>
                                Confirm remove
                              </button>
                              <button type="button" className="st-btn sm ghost" onClick={() => setRemoving(undefined)}>Keep</button>
                            </>
                          ) : (
                            <button type="button" className="st-btn sm ghost" disabled={!canEdit || busy}
                              onClick={() => setRemoving(item.id)}>Remove</button>
                          )}
                        </div>
                      </article>
                    )}
                  </li>
                )
              })}
            </ul>
            {offered.some((s) => s.truncated) && (
              <Notice tone="warn">A project holds more than 64 instructions. Only the first 64 are listed, and none are delivered there until some are removed.</Notice>
            )}
          </section>
          {data.own && (data.rules || data.rulesFailure !== undefined) && (
            <OwnerRulesCard own={data.own} rules={data.rules} failure={data.rulesFailure} busy={busy}
              notice={origin === 'rules' && outcome}
              send={(request, message) => data.own && send(data.own, request, message, 'rules')} />
          )}
        </>
      )}
    </section>
  )
}

function DeliveryCard({ view, busy, save }: {
  view: View
  busy: boolean
  save: (enabled: boolean, max_bytes: number) => unknown
}) {
  const current = view.standingDefault
  const [size, setSize] = useState<number>()
  const canSave = Boolean(view.own && current && writable(view.own, 'PUT', DEFAULT))
  const exceptions = view.scopes.filter((s) => s.delivery?.source === 'project_policy' || s.delivery?.source === 'project_policy_off')
  if (!current)
    return (
      <section className="st-card ui-pad">
        <h3 className="ui-card-title">Delivery</h3>
        <p className="ui-muted">The switch for every project lives on your own memory, which this sign-in cannot manage.</p>
      </section>
    )
  const bytes = size ?? current.max_bytes
  return (
    <section className="st-card ui-pad memory-standing-delivery">
      <div className="ui-row-head">
        <h3 className="ui-card-title">Delivery</h3>
        <Pill tone={current.enabled ? 'ok' : 'off'}>{current.enabled ? 'On for every project' : 'Off'}</Pill>
      </div>
      <p>
        {current.enabled
          ? 'Every project, and your own memory, sends these instructions to each new session at its first task.'
          : 'Instructions are saved but not sent. Turn delivery on once and every project gets them, new projects included.'}
      </p>
      <div className="ui-inline">
        <label className="ui-filter">
          <span>Room in each session</span>
          <select value={bytes} disabled={!canSave || busy} onChange={(e) => setSize(Number(e.target.value))}>
            {[...new Set([...SIZES, current.max_bytes])].sort((a, b) => a - b).map((n) => (
              <option key={n} value={n}>{`${(n / 2).toLocaleString('en-US')} bytes`}</option>
            ))}
          </select>
        </label>
        <button type="button" className={`st-btn sm${current.enabled ? '' : ' primary'}`} disabled={!canSave || busy}
          onClick={() => save(!current.enabled, bytes)}>
          {current.enabled ? 'Turn off' : 'Turn on for every project'}
        </button>
        {bytes !== current.max_bytes && (
          <button type="button" className="st-btn sm" disabled={!canSave || busy} onClick={() => save(current.enabled, bytes)}>Save size</button>
        )}
      </div>
      {exceptions.length > 0 && (
        <ul className="ui-small ui-muted memory-standing-exceptions">
          {exceptions.map((s) => (
            <li key={s.binding.scope.binding_id}>
              <b>{scopeName(s.binding)}</b> keeps its own setting: {s.delivery?.enabled ? 'on' : 'off'}. This switch does not change it.
            </li>
          ))}
        </ul>
      )}
    </section>
  )
}

function InstructionForm({ title, targets, fixedScope, initial, busy, submit, save, cancel }: {
  title: string
  targets?: ScopeView[]
  fixedScope?: string
  initial: Draft
  busy: boolean
  submit: string
  save: (draft: Draft) => void
  cancel: () => void
}) {
  const [draft, setDraft] = useState(initial)
  const problem = draftProblem(draft)
  const set = (field: keyof Draft) => (e: { target: { value: string } }) => setDraft({ ...draft, [field]: e.target.value })
  return (
    <form className="memory-standing-form" aria-label={title}
      onSubmit={(e: FormEvent) => { e.preventDefault(); if (!problem && !busy) save(draft) }}>
      <h4>{title}</h4>
      <label className="st-field-wide">
        <span>Applies to</span>
        {targets ? (
          <select value={draft.binding} onChange={set('binding')} disabled={busy}>
            {targets.map((s) => <option key={s.binding.scope.binding_id} value={s.binding.scope.binding_id}>{scopeName(s.binding)}</option>)}
          </select>
        ) : <b>{fixedScope}</b>}
      </label>
      <label className="st-field-wide">
        <span>Instruction</span>
        <textarea value={draft.content} onChange={set('content')} rows={3} maxLength={4000} disabled={busy}
          placeholder="End every report with what you need from me." />
      </label>
      <label className="st-field-wide">
        <span>Why</span>
        <input value={draft.reason} onChange={set('reason')} maxLength={1000} disabled={busy} placeholder="I read the last line first." />
      </label>
      <label className="st-field-wide">
        <span>Exceptions (optional)</span>
        <input value={draft.qualifications} onChange={set('qualifications')} maxLength={1000} disabled={busy} placeholder="Not for one-line answers." />
      </label>
      {problem && (draft.content || draft.reason) && <p className="ui-small ui-muted" role="status">{problem}</p>}
      <div className="ui-inline">
        <button type="submit" className="st-btn sm primary" disabled={Boolean(problem) || busy}>{busy ? 'Saving…' : submit}</button>
        <button type="button" className="st-btn sm ghost" onClick={cancel} disabled={busy}>Cancel</button>
      </div>
    </form>
  )
}
