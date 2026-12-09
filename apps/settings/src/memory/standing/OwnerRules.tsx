/**
 * EX-184: owner rules by kind of work, on the owner's own memory only. The
 * service proposes merged sections; nothing reaches a session until the owner
 * reads, edits and accepts one here.
 */
import { useState, type ReactNode } from 'react'
import { Pill } from '../../kit'
import { MemoryError, extension, type Mutation } from '../client'
import { Failure } from '../resource'
import type { ScopeView } from './Standing'

export const RULES = '/owner-rules'
const SETTING = '/owner-rules/setting'
const SECTION = '/owner-rules/sections/{section_id}'
export const RULE_SIZES = [1000, 2000, 4000] as const
export const MAX_SECTION_BYTES = 4000

export interface RulesSetting { enabled: boolean; max_bytes: number; revision: number }
export interface ReviewReason { reason: 'member_changed' | 'member_removed' | 'member_erased' | string }
export interface RuleSection {
  id: string
  name: string
  theme: string | null
  state: 'proposed' | 'accepted'
  proposed_text: string | null
  members: number
  revision: number
  item: null | { id: string; revision: number; text: string; designated: boolean }
  needs_review: boolean
  withheld: boolean
  review_reasons: ReviewReason[]
  new_rules: number
}
export interface OwnerRulesView {
  version: string
  setting: RulesSetting
  themes: { name: string; description: string }[]
  rules: { total: number; tagged: number; untagged: number }
  sections: RuleSection[]
}

const validSection = (s: unknown): s is RuleSection => {
  const v = s as RuleSection
  return Boolean(v) && typeof v.id === 'string' && typeof v.name === 'string' && typeof v.revision === 'number' &&
    (v.state === 'proposed' || v.state === 'accepted') && Array.isArray(v.review_reasons)
}
/** The service's answer, or a refusal to show a shape this page cannot read. */
export function ownerRules(reply: unknown): OwnerRulesView {
  const v = reply as OwnerRulesView
  if (!v || typeof v.setting?.enabled !== 'boolean' || typeof v.setting.revision !== 'number' ||
    typeof v.setting.max_bytes !== 'number' || !Array.isArray(v.themes) || typeof v.rules?.total !== 'number' ||
    !Array.isArray(v.sections) || !v.sections.every(validSection))
    throw new MemoryError('upstream_invalid_response')
  return v
}

/** Loads the panel on the owner's own memory; a project scope is never asked. */
export async function loadOwnerRules(own: ScopeView | undefined, signal: AbortSignal) {
  if (!own || !extension(own.caps, 'GET', RULES)) return {}
  try {
    return { rules: ownerRules((await own.client.request<unknown>(RULES, signal)).data) }
  } catch (failure) {
    if (signal.aborted) throw failure
    return { rulesFailure: failure }
  }
}

const bytes = (text: string) => new TextEncoder().encode(text).length
export const sectionProblem = (text: string) =>
  !text.trim() ? 'Write the section text.'
    : bytes(text) > MAX_SECTION_BYTES ? 'The section is longer than 4,000 bytes.'
      : undefined

const plural = (n: number, one: string, many: string) => (n === 1 ? one : many.replace('#', n.toLocaleString('en-US')))
/** Why an accepted section needs another look, in plain words. */
export function reviewLines(section: RuleSection) {
  const count = (reason: string) => section.review_reasons.filter((r) => r.reason === reason).length
  const lines: string[] = []
  const changed = count('member_changed'), removed = count('member_removed'), erased = count('member_erased')
  if (changed) lines.push(plural(changed, 'A merged rule changed.', '# merged rules changed.'))
  if (removed) lines.push(plural(removed, 'A merged rule was removed.', '# merged rules were removed.'))
  if (erased) lines.push(plural(erased, 'A merged rule was erased.', '# merged rules were erased.'))
  if (section.new_rules > 0)
    lines.push(plural(section.new_rules, '1 new rule with this theme is not in it.', '# new rules with this theme are not in it.'))
  return lines
}

type Send = (request: Omit<Mutation, 'key' | 'fence'>, message: string) => Promise<boolean> | false | undefined

export function OwnerRulesCard({ own, rules, failure, busy, send, notice }: {
  own: ScopeView
  rules?: OwnerRulesView
  failure?: unknown
  busy: boolean
  send: Send
  notice: ReactNode
}) {
  const canSet = writable(own, 'PUT', SETTING)
  const canReview = writable(own, 'POST', SECTION)
  const [size, setSize] = useState<number>()
  if (!rules)
    return (
      <section className="st-card ui-pad memory-rules" aria-label="Owner rules by kind of work">
        <h3 className="ui-card-title">Owner rules by kind of work</h3>
        {failure !== undefined ? <Failure error={failure} /> : <p className="ui-muted">Loading…</p>}
      </section>
    )
  const { setting } = rules
  const allowance = size ?? setting.max_bytes
  const save = (enabled: boolean, max_bytes: number) => send({ method: 'PUT', path: SETTING, revision: setting.revision, body: { enabled, max_bytes } },
    enabled ? 'Owner rules are on. New sessions get the accepted sections that fit their work.' : 'Owner rules are off. New sessions no longer get them.')
  const proposed = rules.sections.filter((s) => s.state === 'proposed')
  const accepted = rules.sections.filter((s) => s.state === 'accepted')
  return (
    <section className="st-card ui-pad memory-rules" aria-label="Owner rules by kind of work">
      <div className="ui-row-head">
        <h3 className="ui-card-title">Owner rules by kind of work</h3>
        <Pill tone={setting.enabled ? 'ok' : 'off'}>{setting.enabled ? 'On' : 'Off'}</Pill>
      </div>
      <p>Your saved rules, grouped by the kind of work they apply to. Each new session gets the groups that fit its task.</p>
      <p className="ui-small"><b>Nothing is delivered until you review it: a group is sent only after you accept it below.</b></p>
      <div className="ui-inline">
        <label className="ui-filter">
          <span>Room in each session</span>
          <select value={allowance} disabled={!canSet || busy} onChange={(e) => setSize(Number(e.target.value))}>
            {[...new Set([...RULE_SIZES, setting.max_bytes])].sort((a, b) => a - b).map((n) => (
              <option key={n} value={n}>{`${n.toLocaleString('en-US')} bytes`}</option>
            ))}
          </select>
        </label>
        <button type="button" className={`st-btn sm${setting.enabled ? '' : ' primary'}`} disabled={!canSet || busy}
          onClick={() => void save(!setting.enabled, allowance)}>
          {setting.enabled ? 'Turn off' : 'Turn on'}
        </button>
        {allowance !== setting.max_bytes && (
          <button type="button" className="st-btn sm" disabled={!canSet || busy} onClick={() => void save(setting.enabled, allowance)}>Save size</button>
        )}
      </div>
      <p className="ui-small ui-muted memory-rules-counts">
        {`${plural(rules.rules.total, '1 rule', '# rules')}: ${rules.rules.tagged.toLocaleString('en-US')} sorted by kind of work, ${rules.rules.untagged.toLocaleString('en-US')} not sorted yet.`}
      </p>
      {rules.themes.length > 0 && (
        <div className="ui-inline memory-rules-themes" aria-label="Kinds of work">
          {rules.themes.map((t) => <span key={t.name} title={t.description}><Pill tone="info">{t.name}</Pill></span>)}
        </div>
      )}
      {notice}
      <h4 className="memory-rules-heading">Waiting for review ({proposed.length})</h4>
      {!proposed.length && <p className="ui-small ui-muted">No proposed groups right now.</p>}
      <ul className="ui-rows memory-standing-list">
        {proposed.map((s) => <SectionRow key={`${s.id}:${s.revision}`} section={s} busy={busy} canReview={canReview} send={send} />)}
      </ul>
      <h4 className="memory-rules-heading">Accepted ({accepted.length})</h4>
      {!accepted.length && <p className="ui-small ui-muted">No accepted groups yet.</p>}
      <ul className="ui-rows memory-standing-list">
        {accepted.map((s) => <SectionRow key={`${s.id}:${s.revision}`} section={s} busy={busy} canReview={canReview} send={send} />)}
      </ul>
    </section>
  )
}

function SectionRow({ section, busy, canReview, send }: { section: RuleSection; busy: boolean; canReview: boolean; send: Send }) {
  const isAccepted = section.state === 'accepted'
  const [text, setText] = useState((isAccepted ? section.item?.text : section.proposed_text) ?? '')
  const [withdrawing, setWithdrawing] = useState(false)
  const problem = sectionProblem(text)
  const act = (action: 'accept' | 'reject' | 'withdraw', message: string) => send({
    method: 'POST', path: `/owner-rules/sections/${encodeURIComponent(section.id)}`,
    body: { action, expected_revision: section.revision, ...(action === 'accept' ? { text } : {}) },
  }, message)
  const reasons = isAccepted && section.needs_review ? reviewLines(section) : []
  return (
    <li data-rule-section={section.id}>
      <article className="memory-standing-item" aria-label={section.name}>
        <div className="ui-row-head">
          <h4 className="memory-rules-name">{section.name}</h4>
          <div className="ui-inline">
            <Pill tone={isAccepted ? 'ok' : 'info'}>{isAccepted ? 'Accepted' : 'Proposed'}</Pill>
            {isAccepted && section.needs_review && <Pill tone="warn">Needs review</Pill>}
            {section.withheld && <Pill tone="bad">Withheld until reviewed</Pill>}
          </div>
        </div>
        <p className="ui-small ui-muted">
          {plural(section.members, 'Merges 1 rule', 'Merges # rules')}{section.theme ? ` · Kind of work: ${section.theme}` : ''}
        </p>
        {section.withheld && (
          <p className="ui-small">Withheld until reviewed: sessions do not get this group until you accept it again.</p>
        )}
        {reasons.length > 0 && (
          <ul className="ui-small memory-standing-exceptions" aria-label="Why it needs review">
            {reasons.map((line) => <li key={line}>{line}</li>)}
          </ul>
        )}
        <label className="st-field-wide memory-rules-field">
          <span>{isAccepted ? 'Text sessions get' : 'Proposed text'}</span>
          <textarea value={text} rows={6} disabled={busy || !canReview} onChange={(e) => setText(e.target.value)} />
        </label>
        <p className="ui-small ui-muted" role={problem ? 'status' : undefined}>
          {problem ?? `${bytes(text).toLocaleString('en-US')} of 4,000 bytes`}
        </p>
        <div className="ui-inline">
          <button type="button" className="st-btn sm primary" disabled={Boolean(problem) || busy || !canReview}
            onClick={() => void act('accept', isAccepted ? `Reviewed "${section.name}". Sessions get this text from their next task.`
              : `Accepted "${section.name}". Sessions get it from their next task.`)}>
            {isAccepted ? 'Accept again' : 'Accept'}
          </button>
          {!isAccepted && (
            <button type="button" className="st-btn sm ghost" disabled={busy || !canReview}
              onClick={() => void act('reject', `Rejected "${section.name}". It will not be sent.`)}>Reject</button>
          )}
          {isAccepted && (withdrawing ? (
            <>
              <button type="button" className="st-btn sm danger" disabled={busy}
                onClick={() => void act('withdraw', `Withdrew "${section.name}". New sessions no longer get it.`)}>Confirm withdraw</button>
              <button type="button" className="st-btn sm ghost" onClick={() => setWithdrawing(false)}>Keep</button>
            </>
          ) : (
            <button type="button" className="st-btn sm ghost" disabled={busy || !canReview} onClick={() => setWithdrawing(true)}>Withdraw</button>
          ))}
        </div>
      </article>
    </li>
  )
}

/** The same rule as the page's `writable`, for this panel's routes. */
const writable = (scope: ScopeView, method: 'POST' | 'PUT', path: string) =>
  Boolean(scope.caps.fence) && !scope.caps.scope.read_only && extension(scope.caps, method, path)
