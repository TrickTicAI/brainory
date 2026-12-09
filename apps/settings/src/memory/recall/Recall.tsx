import { useEffect, useRef, useState } from 'react'
import { RecallIcon } from '../../icons'
import { PageHeader } from '../../kit'
import { NeedsUpdate, Tabs } from '../../ui/parts'
import { setIntent, takeIntent } from '../../ui/intent'
import { extension, supports } from '../client'
import type { Destination } from '../navigation'
import type { PanelProps } from '../registry'
import { Failure } from '../resource'
import { preview, validInput } from './client'
import { Results } from './Results'
import { Cases } from './Cases'
import { Traces } from './Traces'
import type { RecallInput, RecallResult } from './types'

export type AskTab = 'ask' | 'cases' | 'session' | 'deliveries'

/** Ask memory's four views; Session start keeps its own address (the Context screen). */
export function AskTabs({ value, onChange, navigate }: { value: AskTab; onChange?: (tab: Exclude<AskTab, 'session'>) => void; navigate: (page: Destination) => void }) {
  return (
    <Tabs label="Ask memory" value={value}
      tabs={[{ id: 'ask', label: 'Ask' }, { id: 'cases', label: 'Test questions' }, { id: 'session', label: 'Session start' }, { id: 'deliveries', label: 'Deliveries' }]}
      onChange={(tab) => {
        if (tab === 'session') navigate('context')
        else if (onChange) onChange(tab)
        else { setIntent({ askTab: tab }); navigate('recall') }
      }} />
  )
}

export function AskHeader({ children }: { children?: React.ReactNode }) {
  return <PageHeader icon={<RecallIcon />} tone="work" title="Ask memory">{children ?? 'See exactly what an agent would get back, and why.'}</PageHeader>
}

export function Recall({ client, caps, openItem, navigate }: PanelProps) {
  const intent = useRef({ ask: takeIntent('ask'), tab: takeIntent('askTab') })
  const [tab, setTab] = useState<Exclude<AskTab, 'session'>>(intent.current.tab ?? 'ask')
  const [input, setInput] = useState<RecallInput>({ query: intent.current.ask ?? '', limit: 20, token_budget: 8000, workspace_id: '', as_of: '' })
  const [result, setResult] = useState<RecallResult>(),
    [error, setError] = useState<unknown>(),
    [pending, setPending] = useState(false)
  const [review, setReview] = useState<RecallInput>()
  const active = useRef<AbortController | undefined>(undefined)
  useEffect(() => () => active.current?.abort(), [])
  const run = async () => {
    if (!validInput(input)) return
    active.current?.abort()
    const controller = new AbortController()
    active.current = controller
    setPending(true)
    setError(undefined)
    setResult(undefined)
    try {
      const value = await preview(client, caps, input, controller.signal)
      if (!controller.signal.aborted) setResult(value)
    } catch (e) {
      if (!controller.signal.aborted) setError(e)
    } finally {
      if (!controller.signal.aborted) setPending(false)
    }
  }
  const enabled = supports(caps, 'POST', '/recall-preview') && caps.fence?.mode !== 'off' && Boolean(caps.fence)
  // A question handed over from Ctrl K runs at once.
  useEffect(() => {
    if (intent.current.ask && enabled) void run()
  }, []) // eslint-disable-line react-hooks/exhaustive-deps
  const setting = (label: string, field: keyof RecallInput, props: React.InputHTMLAttributes<HTMLInputElement>, value: string | number | undefined, parse: (v: string) => unknown) => (
    <label className="ui-setting">
      <span>{label}</span>
      <input {...props} value={value ?? ''} onChange={(e) => setInput({ ...input, [field]: parse(e.target.value) })} />
    </label>
  )
  return (
    <section aria-label="Recall lab" className="ui-page">
      <AskHeader />
      <AskTabs value={tab} onChange={setTab} navigate={navigate} />
      <div hidden={tab !== 'ask'} className="ui-page">
        <form
          className="ui-ask"
          onSubmit={(e) => {
            e.preventDefault()
            void run()
          }}
        >
          <div className="ui-search ui-ask-box">
            <RecallIcon size={18} />
            <textarea
              aria-label="Recall question"
              placeholder="Ask what an agent would ask, for example: how do we run the billing tests?"
              maxLength={8000}
              rows={1}
              value={input.query}
              onChange={(e) => setInput({ ...input, query: e.target.value })}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); void run() }
              }}
            />
            {pending ? (
              <button type="button" className="st-btn" onClick={() => { active.current?.abort(); setPending(false) }}>Cancel recall</button>
            ) : (
              <button className="st-btn primary" disabled={!enabled || !validInput(input)}>Run recall</button>
            )}
          </div>
          <div className="ui-chips ui-settings">
            {setting('Up to', 'limit', { type: 'number', min: 1, max: 50, 'aria-label': 'Item budget' }, input.limit, Number)}
            {setting('Tokens', 'token_budget', { type: 'number', min: 1, max: 16000, 'aria-label': 'Token budget' }, input.token_budget, Number)}
            {setting('Cutoff', 'relevance_threshold', { type: 'number', min: 0, max: 1, step: 0.01, placeholder: 'service default', 'aria-label': 'Relevance threshold override' },
              input.relevance_threshold, (v) => (v === '' ? undefined : Number(v)))}
            {setting('As of', 'as_of', { type: 'datetime-local', 'aria-label': 'As of' }, input.as_of, String)}
            {setting('Workspace', 'workspace_id', { maxLength: 128, placeholder: 'current', 'aria-label': 'Recall workspace' }, input.workspace_id, String)}
          </div>
        </form>
        {!enabled && <div className="ui-strip warn">Asking is not possible right now: memory is Off for this project, or this service does not offer it.</div>}
        {pending && <p role="status" className="ui-muted">Asking memory…</p>}
        {error !== undefined && <Failure error={error} />}
        {result && (
          <Results result={result} openItem={openItem} budget={input.token_budget}
            save={extension(caps, 'POST', '/recall-cases') ? () => { setReview({ ...input }); setTab('cases') } : undefined} />
        )}
        {!result && !pending && (
          <div className="ui-ask-empty">
            <p className="ui-muted">This shows the memories an agent would receive for a question, best first, and the ones that were considered but left out. Nothing is saved or sent to an agent.</p>
          </div>
        )}
      </div>
      {tab === 'cases' && <Cases client={client} caps={caps} openItem={openItem} draft={review} closeDraft={() => setReview(undefined)} />}
      {tab === 'deliveries' && (supports(caps, 'GET', '/injections') || supports(caps, 'GET', '/write-decisions')
        ? <Traces client={client} caps={caps} openItem={openItem} />
        : <NeedsUpdate part="deliveries"><div className="st-card ui-pad">{[0, 1, 2, 3, 4].map((i) => <div key={i} className="ui-ghost-row" />)}</div></NeedsUpdate>)}
    </section>
  )
}
