import { useState } from 'react'
import { AgentsIcon, ArrowIcon, BotIcon, PlusIcon, RefreshIcon } from '../../icons'
import { PageHeader } from '../../kit'
import { Ghost, NeedsUpdate } from '../../ui/parts'
import type { PanelProps } from '../registry'
import { Failure, useResource } from '../resource'
import { Action, available, checked, fresh, Unavailable, type Versioned } from '../settings/operations'
interface Host {
  host: { id: string; hostname: string }
  daemon: { capabilities: string[] }
  /** EX-79: whether each agent's own built-in memory is off, as its installer last reported. */
  builtin_memory?: Record<string, unknown> | null
}
const OWN_MEMORY: [string, string][] = [['claude', 'Claude'], ['codex', 'Codex']]
const OWN_MEMORY_STATE: Record<string, string> = {
  off: 'off',
  on: 'still on — run the installer again',
  unknown_version: "can't confirm for this version",
}
/** The agents' own memory, in words, for a computer whose installer reported it; nothing otherwise. */
export function ownMemory(reported: Host['builtin_memory']) {
  if (!reported || typeof reported !== 'object') return null
  const parts = OWN_MEMORY.flatMap(([key, name]) => {
    const state = reported[key]
    return typeof state === 'string' && Object.hasOwn(OWN_MEMORY_STATE, state)
      ? [{ text: `${name}'s own memory: ${OWN_MEMORY_STATE[state]}`, on: state === 'on' }]
      : []
  })
  if (!parts.length) return null
  return { text: parts.map((p) => p.text).join(' · '), on: parts.some((p) => p.on) }
}
interface ClientStatus {
  host_id: string
  overall_state: string
  client_home?: string | null
  client_account?: string | null
  checked_at: string
  reported_at: string
  components: Record<string, { state: string; installed?: boolean; current?: boolean; working?: boolean }>
  capability_revision?: number
  bundle_revision?: string | null
  workspaces?: { workspace_id: string; observation_id: string; agent: string; session_id: string }[]
}
interface ClientReport extends Versioned {
  host_id: string
  status?: ClientStatus | null
  host_state?: string
  command_ready?: boolean
  target_home?: string
  target_account?: string
  supported_clients?: string[]
  coverage_state?: string
  server_revoked?: boolean
  cleanup_complete?: boolean
  verification?: { status?: string; result?: { status?: string }; expires_at?: string }
}
const source = '/api/v1/hosts/{host_id}/memory-client'
export function clientEvidence(r: ClientReport) {
  const s = r.status
  if (!s) return 'Not installed or not yet reported. Request a status refresh.'
  if (!s.client_home || !s.client_account) return 'Inspected account and client home are unreported.'
  if (
    (r.target_home && s.client_home !== r.target_home) ||
    (r.target_account && s.client_account !== r.target_account)
  )
    return 'This report checked another client home or account. Refresh the intended client; it is not verified by this report.'
  if (!fresh(s.checked_at) || !fresh(s.reported_at))
    return 'Stale status — request a fresh report. Cached health is not current verification.'
  return `Reported ${s.overall_state}. This report applies only to the displayed account and home.`
}
export function Clients(props: PanelProps) {
  const { client, caps } = props
  const [id, setId] = useState('')
  const hosts = useResource('memory-hosts', async (signal) => {
    if (!available(caps, 'GET', '/api/memory/v1/hosts')) return null
    const d = (await client.request<{ items: Host[] }>('/hosts?limit=50', signal)).data
    return checked(
      d,
      Array.isArray(d?.items) &&
        d.items.length <= 50 &&
        d.items.every((h) => typeof h.host?.id === 'string' && typeof h.host.hostname === 'string'),
    )
  })
  const items = hosts.data?.items ?? []
  return (
    <section className="memory-operations ui-page">
      <PageHeader icon={<AgentsIcon />} tone="work" title="Connected agents"
        actions={<button type="button" className="st-btn sm primary" onClick={() => props.navigate('setup')}><PlusIcon size={14} />Connect or resume setup</button>}>
        The computers and coding agents that use this memory. Each one is set up on its own; a name here never grants access to another.
      </PageHeader>
      {hosts.loading && <p role="status" className="ui-muted">Loading authorized hosts…</p>}
      {hosts.error !== undefined && <Failure error={hosts.error} retry={hosts.refresh} />}
      {hosts.data === null && (
        <>
          <ConnectCard navigate={props.navigate} />
          <NeedsUpdate part="agents">
            <div className="ui-grid ui-cols-3">
              {['Claude Code', 'Codex', 'Desktop'].map((n) => (
                <div key={n} className="st-card ui-pad ui-host-ghost"><b>{n}</b><Ghost w="70%" /><Ghost w="45%" h={12} /><Ghost w="90%" h={30} /></div>
              ))}
            </div>
          </NeedsUpdate>
        </>
      )}
      {hosts.data && items.length === 0 && <ConnectCard navigate={props.navigate} empty />}
      {items.length > 0 && (
        <div className="ui-grid ui-split">
          <div className="st-card ui-pad">
            <label className="ui-filter ui-host-pick">
              <span>Agent host</span>
              <select value={id} onChange={(e) => setId(e.target.value)}>
                <option value="">Choose a host</option>
                {items.map((h) => (
                  <option key={h.host.id} value={h.host.id}>
                    {h.host.hostname}
                  </option>
                ))}
              </select>
            </label>
            <ul className="ui-rows">
              {items.map((h) => (
                <li key={h.host.id}>
                  <button type="button" className={`ui-item${h.host.id === id ? ' on' : ''}`} aria-pressed={h.host.id === id} onClick={() => setId(h.host.id)}>
                    <span className="ui-host-dot" aria-hidden="true"><AgentsIcon size={15} /></span>
                    <span className="ui-item-main"><span className="ui-item-title">{h.host.hostname}</span>
                      <span className="ui-item-sub">{h.daemon.capabilities.length} capabilities</span>
                      <OwnMemory reported={h.builtin_memory} /></span>
                  </button>
                </li>
              ))}
            </ul>
          </div>
          <div className="st-card ui-pad ui-host-detail">
            {id && items.some((h) => h.host.id === id) ? <HostDetail key={id} {...props} id={id} /> : <p className="ui-muted">Choose a computer to see its client, its checks and what you can do with it.</p>}
          </div>
        </div>
      )}
    </section>
  )
}
function OwnMemory({ reported }: { reported: Host['builtin_memory'] }) {
  const own = ownMemory(reported)
  if (!own) return null
  return (
    <span className="ui-item-sub">
      {own.on && <span className="st-pill tone-warn"><i />Needs attention</span>} {own.text}
    </span>
  )
}
function ConnectCard({ navigate, empty }: { navigate: PanelProps['navigate']; empty?: boolean }) {
  return (
    <section className="st-card ui-pad ui-connect">
      <span className="ui-connect-icon" aria-hidden="true"><BotIcon size={22} /></span>
      <div>
        <h3>{empty ? 'No agent is connected yet' : 'Connect an agent'}</h3>
        <p className="ui-muted">The Setup guide installs the memory client for Claude Code or Codex on a computer, checks it can recall and remember, and tells you when it is done.</p>
        <ol className="ui-steps">
          <li>Open the Setup guide on the computer you code on.</li>
          <li>Pick Claude Code, Codex or both.</li>
          <li>Run the one command it shows; the check runs by itself.</li>
        </ol>
      </div>
      <button type="button" className="st-btn primary" onClick={() => navigate('setup')}>Open the Setup guide<ArrowIcon size={14} /></button>
    </section>
  )
}
function HostDetail({ id, ...props }: PanelProps & { id: string }) {
  const { client, caps } = props
  const [showSnippet, setShowSnippet] = useState(false)
  const path = `/hosts/${encodeURIComponent(id)}/memory-client`
  const report = useResource(id, async (signal) => {
    if (!available(caps, 'GET', source)) return null
    const d = (await client.request<ClientReport>(path, signal)).data
    return checked(
      d,
      d?.host_id === id &&
        (!d.status ||
          (d.status.host_id === id &&
            Boolean(d.status.components) &&
            typeof d.status.components === 'object' &&
            Object.values(d.status.components).every((c) => c && typeof c.state === 'string'))),
    )
  })
  const r = report.data
  const wrongHome = Boolean(
    r?.status &&
      ((r.target_home && r.target_home !== r.status.client_home) ||
        (r.target_account && r.target_account !== r.status.client_account)),
  )
  return (
    <>
      <div className="ui-row-head"><h3>Client</h3><button type="button" className="st-btn sm" onClick={report.refresh}><RefreshIcon size={13} />Reload client report</button></div>
      {report.loading && <p>Loading client status…</p>}
      {report.error !== undefined && <Failure error={report.error} retry={report.refresh} />}
      {r === null && <Unavailable />}
      {r && (
        <>
          <p>{clientEvidence(r)}</p>
          <p>
            Host: {r.host_state ?? 'unverified'} · Command channel:{' '}
            {r.command_ready ? 'ready' : 'unavailable'}
          </p>
          <dl className="ui-facts">
            <dt>Actual client account</dt>
            <dd>{r.status?.client_account ?? 'Not reported'}</dd>
            <dt>Actual client home</dt>
            <dd>{r.status?.client_home ?? 'Not reported'}</dd>
            <dt>Last checked / reported</dt>
            <dd>
              {r.status?.checked_at ?? 'Never'} / {r.status?.reported_at ?? 'Never'}
            </dd>
            <dt>Intended account / home</dt>
            <dd>
              {r.target_account ?? 'Not attested'} / {r.target_home ?? 'Not attested'}
            </dd>
          </dl>
          <p>
            Supported clients: {r.supported_clients?.join(', ') || 'not reported'}. A healthy service home
            does not verify the owner home.
          </p>
          <p>
            Installed capability revision: {r.status?.capability_revision ?? 'unsupported or unreported'}.
            Policy coverage: {r.coverage_state ?? 'unverified'}.
          </p>
          {r.server_revoked && <p>Server access revoked. Local cleanup: {r.cleanup_complete ? 'confirmed' : 'pending on this client'}.</p>}
          {r.status?.workspaces?.slice(0, 8).map((w) => <p key={w.workspace_id}>
            {w.agent} client · workspace {w.workspace_id} · observation {w.observation_id}. Session {w.session_id}.
          </p>)}
          {r.verification && <p role="status">{verificationEvidence(r.verification)}</p>}
          {Object.entries(r.status?.components ?? {})
            .slice(0, 32)
            .map(([name, c]) => (
              <p key={name}>
                {name}: {c.state} · installed {String(c.installed ?? 'unknown')} · current{' '}
                {String(c.current ?? 'unknown')} · working {String(c.working ?? 'unknown')}
              </p>
            ))}
          <p>
            Revocation blocks server access immediately; an offline client may still need local cleanup.
            Repair preserves unrelated client configuration. Codex hook trust must be granted by the owner in
            the intended configuration source.
          </p>
          {(['install', 'repair', 'refresh', 'rotate', 'revoke', 'verify'] as const).map((action) => (
            <Action
              key={`${action}:${r.revision}`}
              {...props}
              value={r}
              action={action}
              path={`${path}/${action}`}
              source={action === 'verify' ? '/api/memory/v1/hosts/{host_id}/memory-client/verify' : `${source}/${action}`}
              coverageRequired={false}
              label={
                {
                  install: 'Install client',
                  repair: 'Repair client',
                  refresh: 'Request fresh status',
                  rotate: 'Rotate client credential',
                  revoke: 'Revoke client credential',
                  verify: 'Verify memory path',
                }[action]
              }
              disabled={
                action !== 'revoke' &&
                (!r.command_ready ||
                  r.host_state !== 'online' ||
                  (action !== 'refresh' && (wrongHome || !r.target_home || !r.target_account)))
              }
              confirm={
                ['install', 'repair', 'rotate', 'revoke'].includes(action)
                  ? `Apply ${action} to ${r.target_account ?? 'this client'} at ${r.target_home ?? 'the authorized home'}? Other homes are separate clients.`
                  : undefined
              }
              refresh={report.refresh}
            />
          ))}
          {(!r.allowed_actions?.length || !r.command_ready) && <Unavailable />}
          <button
            aria-expanded={showSnippet}
            disabled={!available(caps, 'GET', `${source}/connection-snippet`)}
            onClick={() => setShowSnippet(!showSnippet)}
          >
            {showSnippet ? 'Hide connection instructions' : 'Show connection instructions'}
          </button>
          {showSnippet && <Snippet {...props} path={`${path}/connection-snippet`} host={id} />}
        </>
      )}
    </>
  )
}
export function verificationEvidence(v: NonNullable<ClientReport['verification']>) {
  if (v.status === 'invalidated') return 'Client or policy changed. Verify again before applying setup.'
  if (v.expires_at && Date.parse(v.expires_at) <= Date.now()) return 'Verification expired. Verify again before applying setup.'
  switch (v.result?.status) {
    case 'configured_off': return 'Configured but Off. Recall and capture were not tested.'
    case 'recall_verified_write_skipped_by_policy': return 'Recall path verified. Capture verification skipped by policy.'
    case 'remember_accept_recall_cleanup_verified': return 'Remember, permitted acceptance, retrieval and cleanup verified. Provider checks are separate.'
    default: return 'Verification is pending or interrupted. Retry the same step; active settings are preserved.'
  }
}
const CLIENT = '$HOME/.local/share/tricktic-memory/memory-client/tricktic_memory_mcp.py'
const CLI = `claude mcp add --scope user tricktic-memory -- python3 "${CLIENT}"`
// What services from before the TrickTic names answer; shown as they name it.
const LEGACY_CLIENT = '$HOME/.local/share/metrix/memory-client/metrix_memory_mcp.py'
const LEGACY_CLI = `claude mcp add --scope user metrix-memory -- python3 "${LEGACY_CLIENT}"`
function config(name: string, client: string) {
  return { mcpServers: { [name]: { type: 'stdio', command: 'sh', args: ['-lc', `exec python3 "${client}"`] } } }
}
const SNIPPETS = new Map([
  [CLI, [CLI, JSON.stringify(config('tricktic-memory', CLIENT), null, 2)]],
  [LEGACY_CLI, [LEGACY_CLI, JSON.stringify(config('metrix-memory', LEGACY_CLIENT), null, 2)]],
])
/** The fixed instructions for a connection command the service answered, or nothing for any other text. */
export function connectionSnippet(command: string) {
  return SNIPPETS.get(command)
}
function Snippet({ client, path, host }: PanelProps & { path: string; host: string }) {
  const [copy, setCopy] = useState('')
  const resource = useResource(path, async (signal) => {
    const d = (
      await client.request<{ schema_version: string; host_id: string; claude_cli_command: string }>(
        path,
        signal,
      )
    ).data
    // The source v1 schema fixes the command. Never render arbitrary response strings or embedded keys.
    return checked(
      d,
      d?.schema_version === 'memory-client-mcp-connection/v1' &&
        d.host_id === host &&
        connectionSnippet(d.claude_cli_command) !== undefined,
    )
  })
  return (
    <section>
      <h3>Connect a CLI or desktop client</h3>
      <p>
        Run as the displayed Linux/WSL user after installation. The wrapper reads its private credential file;
        no credential is copied. A Windows desktop client needs this host-side client.
      </p>
      {resource.loading && <p>Checking connection instructions…</p>}
      {resource.error !== undefined && <Failure error={resource.error} retry={resource.refresh} />}
      {resource.data && (
        <>
          {(connectionSnippet(resource.data.claude_cli_command) ?? []).map((s, i) => (
            <div key={i}>
              <label>
                {i ? 'Desktop MCP configuration' : 'CLI registration command'}
                <textarea readOnly value={s} rows={i ? 10 : 3} />
              </label>
              <button
                onClick={() =>
                  void navigator.clipboard.writeText(s).then(
                    () => setCopy('Copied connection instructions.'),
                    () => setCopy('Clipboard unavailable. Select and copy the text.'),
                  )
                }
              >
                Copy {i ? 'desktop configuration' : 'CLI command'}
              </button>
            </div>
          ))}
          <p role="status">{copy}</p>
        </>
      )}
    </section>
  )
}
