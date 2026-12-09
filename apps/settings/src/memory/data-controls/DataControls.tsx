import { useEffect, useRef, useState } from 'react'
import type { PanelProps } from '../registry'
import { MemoryError, ROOT } from '../client'
import { Failure } from '../resource'
import { MutationStatus, useMutation } from '../mutation'
import { available, permitted, Unavailable } from '../settings/operations'
import { type Preview, type Selector, selector, validPreview } from './types'
import { Jobs } from './Jobs'
import '../settings/settings.css'
import { ArchiveIcon, DataIcon, WarningIcon } from '../../icons'
import { PageHeader } from '../../kit'
import { Ghost, NeedsUpdate } from '../../ui/parts'
export function DataControls(props: PanelProps) {
  const { client, caps } = props
  const [operation, setOperation] = useState<'export' | 'erase'>('export')
  const [kind, setKind] = useState<Selector['kind']>('scope')
  const [input, setInput] = useState('')
  const [preview, setPreview] = useState<Preview>()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()
  const [confirmation, setConfirmation] = useState('')
  const [generation, setGeneration] = useState(0)
  const controller = useRef<AbortController | undefined>(undefined)
  const mutation = useMutation(
    client,
    () => {
      setPreview(undefined)
      setGeneration((g) => g + 1)
    },
    () => setGeneration((g) => g + 1),
  )
  useEffect(() => () => controller.current?.abort(), [])
  const selected = selector(kind, input)
  const source = `${ROOT}/data/${operation === 'erase' ? 'erasures' : 'exports'}`
  const previewAvailable = Boolean(
    caps.fence &&
      !caps.scope.read_only &&
      caps.coverage_complete &&
      caps.scope.capabilities.includes(`memory.${operation === 'erase' ? 'erase' : 'export'}`) &&
      available(caps, 'POST', source) &&
      available(caps, 'POST', `${ROOT}/data/previews`),
  )
  const clear = () => {
    controller.current?.abort()
    setBusy(false)
    setPreview(undefined)
    setConfirmation('')
    setError(undefined)
    mutation.clear()
  }
  const load = async () => {
    if (!selected || !previewAvailable || !caps.fence) return
    controller.current?.abort()
    const active = new AbortController()
    controller.current = active
    setBusy(true)
    setError(undefined)
    setPreview(undefined)
    setConfirmation('')
    mutation.clear()
    try {
      const p = (
        await client.request<Preview>('/data/previews', active.signal, {
          method: 'POST',
          path: '/data/previews',
          readOnly: true,
          key: crypto.randomUUID(),
          fence: caps.fence,
          body: { operation, selector: selected },
        })
      ).data
      if (!validPreview(p, operation, selected)) throw new MemoryError('upstream_invalid_response')
      if (!active.signal.aborted) setPreview(p)
    } catch (e) {
      if (!active.signal.aborted) setError(e)
    } finally {
      if (!active.signal.aborted) setBusy(false)
    }
  }
  const canConfirm = Boolean(
    preview &&
      preview.complete &&
      preview.expires_at * 1000 > Date.now() &&
      permitted(caps, preview, operation, 'POST', source) &&
      (operation !== 'erase' || confirmation === 'ERASE'),
  )
  return (
    <section className="memory-operations ui-page">
      <PageHeader icon={<DataIcon />} tone="work" title="Your data">
        Take a copy of your memory, or remove it for good. The project picked in the menu limits every step.
      </PageHeader>
      <div className="ui-grid ui-cols-3 ui-data-ways">
        <section className="st-card ui-pad ui-data-way">
          <span className="ui-data-icon" aria-hidden="true"><ArchiveIcon size={18} /></span>
          <h3>Archive</h3>
          <p className="ui-muted ui-small">Archive removes an item from normal recall and retains recoverable history. You can bring it back.</p>
          <button type="button" className="st-btn sm" onClick={() => props.navigate('library')}>Archive in Library</button>
        </section>
        <section className="st-card ui-pad ui-data-way">
          <span className="ui-data-icon" aria-hidden="true"><DataIcon size={18} /></span>
          <h3>Export</h3>
          <p className="ui-muted ui-small">A portable copy of the memories you choose. Portable exports exclude credentials and private client homes.</p>
        </section>
        <section className="st-card ui-pad ui-data-way bad">
          <span className="ui-data-icon" aria-hidden="true"><WarningIcon size={18} /></span>
          <h3>Erase for good</h3>
          <p className="ui-muted ui-small">Permanent erasure fences selected data and removes owned copies; it cannot be undone.</p>
        </section>
      </div>
      {!previewAvailable && (
        <NeedsUpdate part="data">
          <section className="st-card ui-pad ui-grid"><Ghost w="35%" /><Ghost w="80%" h={34} /><Ghost w="25%" h={30} /></section>
        </NeedsUpdate>
      )}
      {!previewAvailable && (
        <div className="ui-muted ui-small"><Unavailable>
          Export and erasure require the authority's data-control capabilities. No operation is simulated when
          this backend is unavailable.
        </Unavailable></div>
      )}
      {previewAvailable && <section className="st-card ui-pad">
      <fieldset className="ui-data-pick" disabled={mutation.pending || Boolean(mutation.error) || Boolean(mutation.reply)}>
        <legend>Data selection</legend>
        <label>
          Data operation
          <select
            value={operation}
            onChange={(e) => {
              clear()
              setOperation(e.target.value as typeof operation)
            }}
          >
            <option value="export">Export</option>
            <option value="erase">Permanent erasure</option>
          </select>
        </label>
        <label>
          Selection
          <select
            value={kind}
            onChange={(e) => {
              clear()
              setKind(e.target.value as Selector['kind'])
            }}
          >
            <option value="scope">All authorized data in this scope</option>
            <option value="source">Source IDs</option>
            <option value="item">Item IDs</option>
          </select>
        </label>
        {kind !== 'scope' && (
          <label>
            Selected IDs
            <textarea
              maxLength={12900}
              value={input}
              onChange={(e) => {
                clear()
                setInput(e.target.value)
              }}
            />
          </label>
        )}
        {!selected && <p>Enter up to 100 source or item IDs separated by spaces or commas.</p>}
      </fieldset>
      <button
        type="button"
        className="st-btn sm primary"
        disabled={
          !previewAvailable ||
          !selected ||
          busy ||
          mutation.pending ||
          Boolean(mutation.error) ||
          Boolean(mutation.reply)
        }
        onClick={() => void load()}
      >
        {busy ? 'Preparing preview…' : 'Preview selected data'}
      </button>
      {error !== undefined && <Failure error={error} retry={() => void load()} />}
      {preview && (
        <article className="memory-operation">
          <h3>{operation === 'erase' ? 'Erasure impact preview' : 'Export manifest preview'}</h3>
          <p>
            Preview revision {preview.revision} · expires{' '}
            {new Date(preview.expires_at * 1000).toLocaleString()}
          </p>
          {preview.families.map((f) => (
            <p key={f.family}>
              {f.family}: {f.count} · {f.disposition}
            </p>
          ))}
          <p>Shared records: {preview.shared_records}</p>
          <p>Backup retention: {preview.backup_retention}</p>
          <p>Managed client copies: {preview.managed_copies}</p>
          <p>External copies: {preview.external_copies}</p>
          <p>Model artifacts: {preview.model_artifacts}</p>
          {!preview.complete && (
            <p>
              Family coverage is incomplete. Execution is blocked until every affected family is accounted
              for.
            </p>
          )}
          {operation === 'erase' && (
            <label>
              Type ERASE to confirm this preview
              <input
                autoComplete="off"
                value={confirmation}
                disabled={mutation.pending || Boolean(mutation.error) || Boolean(mutation.reply)}
                onChange={(e) => setConfirmation(e.target.value)}
              />
            </label>
          )}
          <button
            disabled={!canConfirm || mutation.pending || Boolean(mutation.error) || Boolean(mutation.reply)}
            onClick={() => {
              if (!canConfirm || !caps.fence || preview.expires_at * 1000 <= Date.now()) {
                setError(new MemoryError('preview_stale'))
                return
              }
              void mutation.run({
                method: 'POST',
                path: `/data/${operation === 'erase' ? 'erasures' : 'exports'}`,
                revision: preview.revision,
                key: crypto.randomUUID(),
                fence: caps.fence,
                body: {
                  preview_id: preview.id,
                  expected_revision: preview.revision,
                  digest: preview.digest,
                  confirmation: operation === 'erase' ? 'ERASE' : 'export',
                },
              })
            }}
          >
            {operation === 'erase' ? 'Permanently erase reviewed data' : 'Create reviewed export'}
          </button>
          <MutationStatus mutation={mutation} client={client} />
          {mutation.reply && (
            <p role="status">
              Job accepted. Inspect progress and per-family receipts below; acceptance is not completion.
            </p>
          )}
          {mutation.error !== undefined &&
            !(mutation.error instanceof MemoryError && mutation.error.code === 'outcome_unknown') && (
              <button
                onClick={() => {
                  mutation.clear()
                  void load()
                }}
              >
                Refresh impact and review again
              </button>
            )}
          {mutation.reply && <button onClick={clear}>Start a new selection</button>}
        </article>
      )}
      </section>}
      <Jobs {...props} generation={generation} />
    </section>
  )
}
