import { useState } from 'react'
import { extension, MemoryError } from '../client'
import { MutationStatus, useMutation } from '../mutation'
import type { PanelProps } from '../registry'
import { Failure, useResource } from '../resource'
import type { Page } from '../types'
import type { RecallCase, RecallInput } from './types'
import { ReplayCase } from './Replay'
const caseValid = (c: RecallCase) =>
  c &&
  typeof c.id === 'string' &&
  c.revision !== undefined &&
  typeof c.query === 'string' &&
  c.expected &&
  Array.isArray(c.expected.evidence) &&
  c.settings
export function Cases({
  client,
  caps,
  openItem,
  draft,
  closeDraft,
}: Pick<PanelProps, 'client' | 'caps' | 'openItem'> & { draft?: RecallInput; closeDraft: () => void }) {
  const [cursor, setCursor] = useState(''),
    [selected, select] = useState<RecallCase>()
  const available = extension(caps, 'GET', '/recall-cases')
  const cases = useResource(cursor, async (signal) => {
    if (!available) return undefined
    const result = (
      await client.request<Page<RecallCase>>(
        `/recall-cases?limit=50${cursor ? `&cursor=${encodeURIComponent(cursor)}` : ''}`,
        signal,
      )
    ).data
    if (!Array.isArray(result?.items) || result.items.length > 50 || !result.items.every(caseValid))
      throw new MemoryError('upstream_invalid_response')
    return result
  })
  return (
    <section aria-label="Regression cases" className="ui-page">
      <p className="ui-muted">Questions with a known right answer. Run them again whenever memory or its models change.</p>
      {!available && (
        <p>
          Case storage and replay are unavailable in this authority. You can review/redact locally; no case
          will persist until supported.
        </p>
      )}
      {cases.error !== undefined && <Failure error={cases.error} retry={cases.refresh} />}
      {cases.data && cases.data.items.length > 0 && (
        <section className="st-card ui-list" aria-label="Saved test questions">
          {cases.data.items.map((c) => (
            <button type="button" key={c.id} className={`ui-item${selected?.id === c.id ? ' on' : ''}`}
              onClick={() => { select(c); closeDraft() }}>
              <span className="ui-item-main">
                <span className="ui-item-title">{c.query}</span>
                <span className="ui-item-sub">{c.expected.abstention ? 'Should find nothing' : `Expects ${c.expected.evidence.length} ${c.expected.evidence.length === 1 ? 'memory' : 'memories'}`} · {c.id} · version {c.revision}</span>
              </span>
              {c.needs_review && <span className="st-pill tone-warn"><i />Needs review</span>}
            </button>
          ))}
        </section>
      )}
      {cases.data?.items.length === 0 && <p>No reviewed regression cases in this scope.</p>}
      {cases.data?.next_cursor && (
        <button type="button" className="st-btn sm" onClick={() => setCursor(cases.data!.next_cursor!)}>Next cases</button>
      )}
      <button type="button" className="st-btn sm"
        onClick={() => {
          select(undefined)
          cases.refresh()
        }}
      >
        Refresh cases
      </button>
      {draft ? (
        <CaseEditor
          key={JSON.stringify(draft)}
          client={client}
          caps={caps}
          draft={draft}
          saved={() => {
            closeDraft()
            cases.refresh()
          }}
        />
      ) : (
        selected && (
          <>
            <CaseEditor
              key={`${selected.id}:${selected.revision}`}
              client={client}
              caps={caps}
              draft={{ query: selected.query, ...selected.settings }}
              existing={selected}
              saved={() => {
                select(undefined)
                cases.refresh()
              }}
            />
            <ReplayCase
              key={`${selected.id}:${selected.revision}`}
              client={client}
              caps={caps}
              openItem={openItem}
              value={selected}
            />
          </>
        )
      )}
    </section>
  )
}
function CaseEditor({
  client,
  caps,
  draft,
  existing,
  saved,
}: Pick<PanelProps, 'client' | 'caps'> & { draft: RecallInput; existing?: RecallCase; saved: () => void }) {
  const [query, setQuery] = useState(draft.query),
    [reason, setReason] = useState(existing?.expected.reason ?? '')
  const [refs, setRefs] = useState(
    existing?.expected.evidence.map((e) => `${e.id}@${e.revision}`).join('\n') ?? '',
  )
  const [abstention, setAbstention] = useState(existing?.expected.abstention ?? true),
    [reviewed, setReviewed] = useState(false)
  const mutation = useMutation(client, saved, saved)
  const evidence = refs
    .split('\n')
    .filter(Boolean)
    .map((line) => {
      const [id, revision] = line.trim().split('@')
      return { id, revision }
    })
  const valid =
    query.trim() &&
    query.length <= 8000 &&
    (abstention
      ? Boolean(reason.trim())
      : evidence.length > 0 &&
        evidence.length <= 50 &&
        evidence.every(
          (e) => /^[a-zA-Z0-9_-]{1,128}$/.test(e.id) && /^[a-zA-Z0-9_.-]{1,128}$/.test(e.revision ?? ''),
        ))
  const allowed =
    extension(caps, existing ? 'PATCH' : 'POST', existing ? '/recall-cases/{id}' : '/recall-cases') &&
    !caps.scope.read_only &&
    caps.scope.capabilities.includes('memory.manage_cases') &&
    caps.fence &&
    (!existing || existing.allowed_actions?.includes('revise'))
  const save = () => {
    if (!reviewed || !valid || !allowed || !caps.fence) return
    const settings = {
      limit: draft.limit,
      token_budget: draft.token_budget,
      as_of: draft.as_of ? new Date(draft.as_of).toISOString() : undefined,
      workspace_id: draft.workspace_id,
      relevance_threshold: draft.relevance_threshold,
    }
    void mutation.run({
      method: existing ? 'PATCH' : 'POST',
      path: existing ? `/recall-cases/${encodeURIComponent(existing.id)}` : '/recall-cases',
      revision: existing?.revision,
      key: crypto.randomUUID(),
      fence: caps.fence,
      body: {
        query,
        expected: { evidence: abstention ? [] : evidence, abstention, reason },
        settings,
        reviewed: true,
        purpose: 'recall_test',
        expected_revision: existing?.revision,
      },
    })
  }
  return (
    <article aria-label="Review regression case" className="st-card ui-pad ui-form-card">
      <h4>{existing ? `Review new version of ${existing.id}` : 'Review and redact before saving'}</h4>
      <p>
        Only the fields below and the displayed retrieval settings will be retained. Remove secrets and
        private text. Evidence references remain subject to current access and erasure.
      </p>
      <label>
        Reviewed question
        <textarea
          maxLength={8000}
          value={query}
          onChange={(e) => {
            setQuery(e.target.value)
            setReviewed(false)
          }}
        />
      </label>
      <label>
        <input
          type="checkbox"
          checked={abstention}
          onChange={(e) => {
            setAbstention(e.target.checked)
            setReviewed(false)
          }}
        />
        Expect abstention
      </label>
      {!abstention && (
        <label>
          Expected evidence IDs and versions (one id@revision per line)
          <textarea
            maxLength={13000}
            value={refs}
            onChange={(e) => {
              setRefs(e.target.value)
              setReviewed(false)
            }}
          />
        </label>
      )}
      <label>
        Reviewed expectation reason
        <textarea
          maxLength={2000}
          value={reason}
          onChange={(e) => {
            setReason(e.target.value)
            setReviewed(false)
          }}
        />
      </label>
      <p>
        Settings: {draft.limit} items, {draft.token_budget} tokens, as of {draft.as_of || 'current'},
        workspace {draft.workspace_id || 'selected scope'}, threshold{' '}
        {draft.relevance_threshold ?? 'server default'}.
      </p>
      <label>
        <input type="checkbox" checked={reviewed} onChange={(e) => setReviewed(e.target.checked)} />I reviewed
        and redacted all retained fields and expectations
      </label>
      <button type="button" className="st-btn sm"
        disabled={!reviewed || !valid || !allowed || mutation.pending || mutation.error !== undefined}
        onClick={save}
      >
        {existing ? 'Save reviewed case version' : 'Save regression case'}
      </button>
      <MutationStatus mutation={mutation} client={client} />
    </article>
  )
}
