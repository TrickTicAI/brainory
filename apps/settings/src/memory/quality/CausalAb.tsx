import { useState } from 'react'
import { MemoryError, supports } from '../client'
import type { PanelProps } from '../registry'
import { Failure, useResource } from '../resource'
import { MutationStatus, useMutation } from '../mutation'

const path = '/quality/causal-ab'
interface Setting { enabled: boolean; holdout_share: number; revision: number }
interface Configuration extends Setting { account_default: Setting }
function valid(value: Setting) {
  return value && typeof value.enabled === 'boolean' && Number.isFinite(value.holdout_share)
    && value.holdout_share >= 0.01 && value.holdout_share <= 0.5 && Number.isInteger(value.revision)
}
export function CausalAb(props: PanelProps) {
  if (!supports(props.caps, 'GET', path)) return null
  return <ConfigurationView {...props} />
}
function ConfigurationView(props: PanelProps) {
  const data = useResource(`causal-ab:${props.caps.scope.binding_id}`, async signal => {
    const value = (await props.client.request<Configuration>(path, signal)).data
    if (!valid(value) || !valid(value.account_default)) throw new MemoryError('upstream_invalid_response')
    return value
  })
  return <section aria-label="Memory A/B test" className="st-card ui-pad">
    <h3>Memory A/B test</h3>
    <p className="ui-muted ui-small">Compare sessions with automatic memory against a holdout group. The holdout share is the percentage of new sessions that receive no automatic memory.</p>
    {data.loading && <p role="status">Loading A/B settings…</p>}
    {data.error !== undefined && <Failure error={data.error} retry={data.refresh} />}
    {data.data && <>
      <SettingForm key={`account:${data.checked}`} {...props} setting={data.data.account_default} account refresh={data.refresh} />
      {props.caps.scope.scope_type === 'project' && <SettingForm key={`project:${data.checked}`} {...props} setting={data.data} account={false} refresh={data.refresh} />}
    </>}
    <button type="button" className="st-btn sm ghost" onClick={data.refresh}>Reload A/B settings</button>
  </section>
}
function SettingForm({ setting, account, refresh, ...props }: PanelProps & { setting: Setting; account: boolean; refresh: () => void }) {
  const [enabled, setEnabled] = useState(setting.enabled)
  const [share, setShare] = useState(String(Math.round(setting.holdout_share * 10000) / 100))
  const mutation = useMutation(props.client, refresh, refresh)
  const canEdit = supports(props.caps, 'POST', path) && !props.caps.scope.read_only && !!props.caps.fence
  const validShare = share.trim() !== '' && Number.isFinite(Number(share)) && Number(share) >= 1 && Number(share) <= 50
  const title = account ? 'Account default for new projects' : `Project: ${props.caps.scope.upstream_project_id}`
  return <form className="ui-ab-form" aria-label={account ? title : `A/B test for ${props.caps.scope.upstream_project_id}`} onSubmit={event => {
    event.preventDefault()
    if (canEdit && validShare && props.caps.fence) void mutation.run({ method: 'POST', path,
      body: { enabled, holdout_share: Number(share) / 100, account_default: account },
      key: crypto.randomUUID(), fence: props.caps.fence })
  }}>
    <h4>{title}</h4>
    <p>Current status: {setting.enabled ? 'On' : 'Off'} · holdout {setting.holdout_share * 100}%.</p>
    {account && <p>New projects, including projects created automatically, copy this default. Existing project settings stay as shown for each project.</p>}
    {!canEdit && <p>Read only. An owner with permission to manage memory can change this setting.</p>}
    <label className="ui-check"><input type="checkbox" checked={enabled} disabled={!canEdit || mutation.pending} onChange={event => setEnabled(event.target.checked)} />Enable A/B test</label>
    <label className="ui-filter">Holdout share (%)<input type="number" min="1" max="50" step="0.01" value={share} disabled={!canEdit || mutation.pending} onChange={event => setShare(event.target.value)} /></label>
    <button type="submit" className="st-btn sm primary" disabled={!canEdit || !validShare || mutation.pending || !!mutation.error}>Save {account ? 'account default' : 'project A/B settings'}</button>
    <MutationStatus mutation={mutation} client={props.client} />
  </form>
}
