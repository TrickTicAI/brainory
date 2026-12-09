import { useState } from 'react'
import { PrivacyIcon } from '../../icons'
import { PageHeader } from '../../kit'
import { Ghost, NeedsUpdate } from '../../ui/parts'
import { extension, type MemoryClient } from '../client'
import { Failure, useResource } from '../resource'
import { MutationStatus, useMutation } from '../mutation'
import type { Capabilities, Mode, Policy } from '../types'
const label = (v: string) => v.charAt(0).toUpperCase() + v.slice(1).replaceAll('_', ' ')
export const modeName = (mode?: string) =>
  ({ learn: 'Learn', read_only: 'Read only', off: 'Off', inherit: 'Inherit' })[mode ?? ''] ?? 'Unknown'
export function Coverage({ caps }: { caps: Capabilities }) {
  const fresh = Boolean(caps.expires_at && caps.expires_at * 1000 > Date.now())
  return (
    <div className="memory-coverage ui-grid ui-cols-3">
      <div className="ui-stat-mini">
        <span className="ui-eyebrow">Server mode</span>
        <b>
          {modeName(caps.fence?.mode)}
          {caps.fence?.paused ? ' · capture paused at server' : ''}
        </b>
      </div>
      <div className="ui-stat-mini">
        <span className="ui-eyebrow">Coverage</span>
        <b>
          {fresh && caps.coverage_complete
            ? 'Verified on every part'
            : (caps.state ?? 'Pending: full protection is not confirmed')}
        </b>
        {caps.coverage?.map((row, i) => (
          <span key={row.component_id} className="ui-small ui-muted">
            Component {i + 1}: {row.expires_at * 1000 < Date.now() ? 'stale' : row.state}
          </span>
        ))}
      </div>
      <div className="ui-stat-mini">
        <span className="ui-eyebrow">Last check good until</span>
        <b>
          {caps.expires_at ? new Date(caps.expires_at * 1000).toLocaleString() : 'unavailable'}
        </b>
      </div>
    </div>
  )
}
export function Privacy({
  client,
  caps,
  sessionId,
  invalidate,
  settings,
}: {
  client: MemoryClient
  caps: Capabilities
  sessionId?: string
  invalidate: () => void
  settings: () => void
}) {
  const [level, setLevel] = useState('project')
  const policy = useResource(`${level}:${sessionId ?? ''}`, (signal) =>
    extension(caps, 'GET', '/controls/policy') ? client.policy(level, sessionId, signal) : Promise.resolve(undefined),
  )
  const supported = extension(caps, 'GET', '/controls/policy')
  return (
    <section className="ui-page">
      <PageHeader icon={<PrivacyIcon />} tone="work" title="Capture & privacy"
        actions={<button type="button" className="st-btn sm ghost" onClick={settings}>Advanced settings</button>}>
        What memory may learn from your sessions. It does not control your coding provider's own traffic or transcripts kept elsewhere; Read only can still use allowed cloud retrieval.
      </PageHeader>
      <section className="st-card ui-pad">
        <h3 className="ui-card-title">Right now</h3>
        <Coverage caps={caps} />
      </section>
      {!supported && (
        <>
          <p className="ui-sr-note sr-only">
            Policy controls unsupported by this authority. Verify compatible clients before claiming Off or paused
            protection.
          </p>
          <NeedsUpdate part="privacy">
            <section className="st-card ui-pad ui-grid">
              <div className="ui-mode-cards">
                {MODES.map((m) => (
                  <div key={m.id} className="ui-mode-card"><b>{m.title}</b><span className="ui-small ui-muted">{m.words}</span></div>
                ))}
              </div>
              <Ghost w="40%" /><Ghost w="65%" h={12} />
            </section>
          </NeedsUpdate>
        </>
      )}
      {supported && (
        <section className="st-card ui-pad">
          <label className="ui-filter">
            <span>Policy context</span>
            <select value={level} onChange={(e) => setLevel(e.target.value)}>
              <option value="account">Account defaults</option>
              <option value="project">Selected project</option>
              <option value="session" disabled={!sessionId}>
                Selected session
              </option>
            </select>
          </label>
          {policy.loading && <p role="status" className="ui-muted">Loading policy…</p>}
          {policy.error !== undefined && <Failure error={policy.error} retry={policy.refresh} />}
          {policy.data && (
            <PolicyForm
              key={`${level}:${policy.data.revision}`}
              policy={policy.data}
              client={client}
              caps={caps}
              invalidate={invalidate}
              refresh={policy.refresh}
            />
          )}
        </section>
      )}
    </section>
  )
}
const MODES = [
  { id: 'learn', title: 'Learn', words: 'Recall and keep new facts after review.' },
  { id: 'read_only', title: 'Read only', words: 'Recall what is known; learn nothing new.' },
  { id: 'off', title: 'Off', words: 'No recall and no capture.' },
] as const
function PolicyForm({
  policy,
  client,
  caps,
  invalidate,
  refresh,
}: {
  policy: Policy
  client: MemoryClient
  caps: Capabilities
  invalidate: () => void
  refresh: () => void
}) {
  const [mode, setMode] = useState<Mode | 'inherit'>(policy.desired.mode)
  const [paused, setPaused] = useState(policy.desired.paused)
  const mutation = useMutation(client, invalidate)
  const locked = Boolean(policy.locked) || !extension(caps, 'PUT', '/controls/policy')
  const dirty = mode !== policy.desired.mode || paused !== policy.desired.paused
  const saved = mutation.reply?.data as { application?: string; fence?: { mode: Mode; paused: boolean } } | undefined
  return (
    <form
      className="ui-policy-form"
      onSubmit={(e) => {
        e.preventDefault()
        if (!caps.fence || locked) return
        void mutation.run({
          method: 'PUT',
          path: '/controls/policy',
          revision: policy.revision,
          key: crypto.randomUUID(),
          fence: caps.fence,
          body: {
            expected_revision: policy.revision,
            level: policy.level,
            session_id: policy.session_id,
            mode,
            paused,
          },
        })
      }}
    >
      <h3 className="ui-card-title">{label(policy.level)} policy</h3>
      <p>
        Saved request: {modeName(policy.desired.mode)}
        {policy.desired.paused ? ' · pause requested' : ''}
      </p>
      <p>
        Server enforced: {modeName(saved?.fence?.mode ?? policy.effective.mode)} · application:{' '}
        {saved?.application ?? policy.application}
      </p>
      {policy.inherited && (
        <p>
          Inherited restriction from {policy.inherited.from}: {modeName(policy.inherited.mode)}
          {policy.inherited.paused ? ' · capture paused' : ''}. A child cannot weaken it.
        </p>
      )}
      {locked && <p>Locked or unsupported for this credential. No policy changes can be submitted.</p>}
      <fieldset className="ui-mode-cards" disabled={locked || mutation.pending}>
        <legend className="sr-only">Requested mode</legend>
        {[{ id: 'inherit', title: 'Inherit', words: 'Use the setting above this one.' }, ...MODES].map((m) => (
          <label key={m.id} className={`ui-mode-card${mode === m.id ? ' on' : ''}`}>
            <input type="radio" name={`mode-${policy.level}`} value={m.id} checked={mode === m.id} onChange={() => setMode(m.id as Mode | 'inherit')} />
            <b>{m.title}</b><span className="ui-small ui-muted">{m.words}</span>
          </label>
        ))}
      </fieldset>
      <label className="ui-check">
        <input
          disabled={locked || mutation.pending}
          type="checkbox"
          checked={paused}
          onChange={(e) => setPaused(e.target.checked)}
        />{' '}
        Pause capture
      </label>
      <p>
        Pausing retains existing memories. Resuming does not import material produced during a disabled interval.
        In-flight external bytes cannot be recalled.
      </p>
      <p>Exclusions: {policy.exclusions?.join(', ') || 'None reported'}</p>
      <p>Allowed processing locations: {policy.allowed_processing_locations?.join(', ') || 'Unavailable'}</p>
      <p>
        Diagnostic content:{' '}
        {policy.diagnostic_content_consent === true
          ? 'Consented'
          : policy.diagnostic_content_consent === false
            ? 'Off'
            : 'Unknown'}
      </p>
      {dirty && <p>Unsaved draft</p>}
      <div className="ui-inline">
      <button
        className="st-btn sm primary"
        disabled={locked || !dirty || mutation.pending || Boolean(mutation.error) || Boolean(mutation.reply)}
        type="submit"
      >
        Save policy
      </button>
      <button
        type="button"
        className="st-btn sm"
        onClick={() => {
          setMode(policy.desired.mode)
          setPaused(policy.desired.paused)
          mutation.clear()
        }}
      >
        Discard draft
      </button>
      <button type="button" className="st-btn sm ghost" onClick={refresh}>
        Reload policy
      </button>
      </div>
      <MutationStatus mutation={mutation} client={client} />
    </form>
  )
}
