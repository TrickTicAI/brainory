import { useEffect, useRef, useState, type FormEvent, type ReactNode } from 'react'
import type { SettingsApi } from '../api/client'
import type { AddressChange, AddressStep, FirstRun, InstallCheck, InstallStep, Overview } from '../api/types'
import { useAction, useApp, useLoad, usePoll, type Loaded } from '../app-context'
import { clockTime, shortDate } from '../format'
import { AgentsIcon, ArrowIcon, BrandMark, CheckIcon, RefreshIcon, StorageIcon, WarningIcon } from '../icons'
import { Card, CopyButton, Loading, Notice, PageHeader, Pill, Row, Segmented, type Tone } from '../kit'
import { AccountsPage } from '../pages/Accounts'
import { GateFrame } from '../pages/Gate'
import { ModelsPage } from '../pages/Models'
import { BackgroundWork } from '../pages/Overview'
import { pageHref, useRoute } from '../router'
import { errorWords, listRoles } from '../words'
import { FIRST_RUN_COMMAND, agentNames, problemWords, setupWords } from './words'

/**
 * The first-run guide (EX-39): a new owner goes from a fresh install to
 * working memory here, with no agent and no hand-edited file.
 *
 * It replaces the site's pages until the owner finishes or leaves it, as
 * Metrix Writer's onboarding does, and it stays reachable from the menu.
 * Nothing in it is a setting of its own: accounts and models are the site's
 * ordinary pages shown inside a step, and every step's state is read from the
 * service, so a guide that was closed half way opens where it stopped.
 */
const STEPS = [
  { id: 'password', label: 'Password' },
  { id: 'database', label: 'Database' },
  { id: 'address', label: 'Address' },
  { id: 'account', label: 'Account' },
  { id: 'models', label: 'Models' },
  { id: 'agent', label: 'Coding agent' },
  { id: 'ready', label: 'Ready' },
] as const
type StepId = typeof STEPS[number]['id']
type StepState = 'done' | 'current' | 'todo' | 'waiting' | 'failed'
const STATE_WORDS: Record<StepState, { words: string; tone: Tone }> = {
  done: { words: 'Done', tone: 'ok' }, current: { words: 'Now', tone: 'info' }, todo: { words: 'To do', tone: 'off' },
  waiting: { words: 'Waiting for you', tone: 'warn' }, failed: { words: 'Needs attention', tone: 'bad' },
}
const stepHref = (step: StepId) => pageHref('setup', step)

/** Before sign-in, when the install cannot take a password yet: what is wrong, and the one thing to do. */
export function NotReadyPage({ check, onRetry, busy, foot }: { check: InstallCheck; onRetry: () => void; busy: boolean; foot?: ReactNode }) {
  const database = check.database === 'unavailable'
  return <GateFrame title="Memory is not ready yet" lead="One thing is missing before you can set your password." foot={foot}>
    <div className="st-form" data-testid="not-ready">
      <Notice tone="bad" role="alert">
        {database
          ? 'Memory cannot reach its database. Start the database on the computer where Memory is installed, then press Try again.'
          : check.database === 'needs_update'
            ? 'Memory\'s database has not been prepared for this version yet. Run this command on the computer where Memory is installed, then press Try again.'
            : 'This install has no owner yet. Run this command on the computer where Memory is installed, then press Try again. It also prints your setup code.'}
      </Notice>
      {!database && <CommandBox command={FIRST_RUN_COMMAND} />}
      <button type="button" className="st-btn primary" disabled={busy} onClick={onRetry}><RefreshIcon size={14} />{busy ? 'Checking…' : 'Try again'}</button>
    </div>
  </GateFrame>
}

function CommandBox({ command, label = 'Copy' }: { command: string; label?: string }) {
  return <div className="su-command"><code data-testid="command">{command}</code><CopyButton text={command} label={label} /></div>
}

function stateOf(run: Loaded<FirstRun>, overview: Loaded<Overview>): Record<Exclude<StepId, 'ready'>, StepState> {
  const guide = run.status === 'ready' ? run.data : undefined
  const models = overview.status === 'ready' ? overview.data : undefined
  return {
    password: 'done',
    database: guide ? (guide.database.state === 'needs_update' ? 'failed' : 'done') : run.status === 'error' ? 'failed' : 'todo',
    address: guide ? guide.address.state : 'todo',
    account: models ? (models.setup.account_connected ? 'done' : 'todo') : overview.status === 'error' ? 'failed' : 'todo',
    models: models ? (models.roles.every(role => role.state !== 'off') && models.worker.models === 'on' ? 'done'
      : models.roles.some(role => role.state === 'failing') ? 'failed' : 'todo') : 'todo',
    agent: guide ? (guide.agent.state === 'connected' ? 'done' : guide.agent.state) : 'todo',
  }
}

export function Guide({ foot, onFinished }: {
  foot?: ReactNode
  /** The owner finished or left the guide: the site opens on its ordinary pages. */
  onFinished: () => void
}) {
  const { api } = useApp()
  const route = useRoute()
  const run = useLoad(app => app.api.firstRun())
  const overview = useLoad(app => app.api.overview())
  const states = stateOf(run.state, overview.state)
  const order = STEPS.map(step => step.id)
  const firstOpen = order.find(id => id !== 'ready' && states[id] !== 'done') ?? 'ready'
  const loaded = run.state.status !== 'loading' && overview.state.status !== 'loading'
  // Opened without naming a step, the guide starts on the first one that is
  // not done and stays there: a step that turns done under the owner's eyes
  // says so, and moving on is theirs to do.
  const [start, setStart] = useState<StepId>()
  useEffect(() => { if (loaded) setStart(current => current ?? firstOpen) }, [loaded, firstOpen])
  // A link inside the Accounts or Models page leads to that page: here, that is its step.
  const linked: StepId | undefined = route.page === 'accounts' ? 'account' : route.page === 'models' ? 'models' : undefined
  const named = route.page === 'setup' && (order as string[]).includes(route.anchor ?? '') ? route.anchor as StepId : undefined
  const step: StepId = named ?? linked ?? start ?? firstOpen
  const index = order.indexOf(step)
  useEffect(() => { document.title = 'Set up Memory' }, [])
  // Each step opens on what the service holds now, not on what an earlier step last read.
  const { reload: reloadRun } = run
  const { reload: reloadOverview } = overview
  const opened = useRef(step)
  useEffect(() => {
    if (opened.current === step) return
    opened.current = step
    reloadRun()
    reloadOverview()
  }, [step, reloadRun, reloadOverview])

  // While a step waits for something outside this page, ask again by itself.
  const guide = run.state.status === 'ready' ? run.state.data : undefined
  usePoll((step === 'agent' && guide?.agent.state === 'waiting') || (step === 'address' && guide?.address.state === 'waiting'), run.reload)
  usePoll((step === 'account' || step === 'models') && states[step] !== 'done', overview.reload)

  const finish = useAction()
  const leave = () => finish.run('finish', async () => { await api.finishFirstRun(); window.location.hash = pageHref('models'); onFinished() })
  const shown = (id: StepId): StepState => id === 'ready' ? (step === 'ready' ? 'current' : 'todo') : states[id] === 'todo' && id === step ? 'current' : states[id]
  const next = order[index + 1]
  const done = step === 'ready' || states[step] === 'done'

  return <div className="settings-page guide">
    <header className="st-nav-head">
      <span className="st-brand st-brand-img" aria-hidden="true"><BrandMark size={26} /></span>
      <h1>Set up Memory</h1>
    </header>
    <nav className="st-nav-scroll" aria-label="Setup steps">
      <ol className="su-rail">
        {STEPS.map((item, at) => {
          const state = shown(item.id)
          return <li key={item.id}>
            <a href={stepHref(item.id)} className={`settings-nav-item ${item.id === step ? 'active' : ''}`} aria-current={item.id === step ? 'step' : undefined}
              data-step={item.id} data-state={state}>
              <span className={`su-mark ${state}`} aria-hidden="true">{state === 'done' ? <CheckIcon size={13} /> : state === 'failed' ? <WarningIcon size={13} /> : at + 1}</span>
              <span className="st-nav-label">{item.label}</span>
              <span className="sr-only"> ({STATE_WORDS[state].words})</span>
            </a>
          </li>
        })}
      </ol>
    </nav>
    <main className="settings-content" key={step} data-testid={`step-${step}`}>
      {!loaded ? <Loading>Checking what is already set up…</Loading> : <>
        {step === 'password' && <PasswordStep />}
        {step === 'database' && <DatabaseStep run={run.state} onChanged={run.set} onRetry={run.reload} busy={run.busy} />}
        {step === 'address' && guide && <AddressStepPage address={guide.address} onChanged={run.set} onRetry={run.reload} />}
        {step === 'account' && <Embedded state={states.account} title="Connect an account" error={overview.state.status === 'error' ? overview.state.error : undefined}
          words="Memory's models come from an account of yours: an API key, or a subscription you sign in to. One is enough to start; OpenRouter covers every role with a single key.">
          <AccountsPage />
        </Embedded>}
        {step === 'models' && <Embedded state={states.models} title="Pick and test a model for each role" error={overview.state.status === 'error' ? overview.state.error : undefined}
          words={modelsWords(overview.state)}>
          {overview.state.status === 'ready' && overview.state.data.worker.models !== 'on' && overview.state.data.roles.some(role => role.state !== 'off')
            && <div className="st-page"><BackgroundWork worker={overview.state.data.worker} onChanged={overview.reload} /></div>}
          <ModelsPage guide />
        </Embedded>}
        {step === 'agent' && guide && <AgentStepPage guide={guide} onChanged={run.set} onRetry={run.reload} />}
        {(step === 'address' || step === 'agent') && !guide && <DatabaseStep run={run.state} onChanged={run.set} onRetry={run.reload} busy={run.busy} />}
        {step === 'ready' && <ReadyStep states={states} finished={guide?.finished ?? false} busy={!!finish.busy} onFinish={leave}
          problem={finish.error && errorWords(finish.error.error)} />}
        {step !== 'ready' && <footer className="su-next">
          {index > 0 && <a className="st-btn ghost" href={stepHref(order[index - 1])}>Back</a>}
          <a className={`st-btn ${done ? 'primary' : ''}`} href={stepHref(next)} data-testid="continue">
            {done ? 'Continue' : 'Skip for now'}<ArrowIcon size={14} />
          </a>
        </footer>}
      </>}
    </main>
    {foot && <footer className="st-nav-foot">{foot}</footer>}
  </div>
}

/** The strip every step starts with: what the step is for and how it stands. */
function StepHead({ icon, title, state, children }: { icon?: ReactNode; title: string; state: StepState; children: ReactNode }) {
  const shown = state === 'todo' ? 'current' : state
  return <PageHeader icon={icon ?? <BrandMark size={42} />} tone="app" title={title} actions={<Pill tone={STATE_WORDS[shown].tone}>{STATE_WORDS[shown].words}</Pill>}>
    {children}
  </PageHeader>
}

function PasswordStep() {
  return <div className="st-page">
    <StepHead title="Your password" state="done">You set it and are signed in with it.</StepHead>
    <Card><Row label="Password set" description='If you ever forget it, run "memory-service settings-setup-code --reset" on the computer where Memory is installed. It gives a new setup code; your memories and settings stay.'><Pill tone="ok">Done</Pill></Row></Card>
  </div>
}

function DatabaseStep({ run, onChanged, onRetry, busy }: { run: Loaded<FirstRun>; onChanged: (run: FirstRun) => void; onRetry: () => void; busy: boolean }) {
  const { api } = useApp()
  const action = useAction()
  const again = <button type="button" className="st-btn sm" disabled={busy} onClick={onRetry}><RefreshIcon size={13} />Check again</button>
  if (run.status !== 'ready') {
    return <div className="st-page">
      <StepHead icon={<StorageIcon />} title="Database" state={run.status === 'error' ? 'failed' : 'todo'}>Where your memories are kept.</StepHead>
      {run.status === 'error'
        ? <Notice tone="bad" role="alert" action={again}>Memory cannot reach its database right now. Check that the database is running on the computer where Memory is installed, then press Check again.</Notice>
        : <Loading>Checking the database…</Loading>}
    </div>
  }
  const { database } = run.data
  const waiting = (database.total ?? 0) - (database.applied ?? 0)
  const update = () => action.run('update', async () => onChanged(await api.updateDatabase()))
  return <div className="st-page">
    <StepHead icon={<StorageIcon />} title="Database" state={database.state === 'needs_update' ? 'failed' : 'done'}>Where your memories are kept.</StepHead>
    <Card testId="database">
      <Row label="Memory can reach its database" description="It answered just now."><Pill tone="ok">Reachable</Pill></Row>
      {database.state === 'ready'
        ? <Row label="The database is up to date" description={`All ${database.total} updates of this version are in place.`}><Pill tone="ok">Up to date</Pill></Row>
        : database.state === 'unchecked'
          ? <Row label="Updates are handled by whoever installs Memory here"
              description="On this install Memory's own database sign-in may not read or change the update history, so new versions bring their updates when they are installed. Nothing to do here." />
        : <Row label="The database needs an update" align="top"
            description={`${waiting} of this version's ${database.total} updates are not in place yet. Nothing is lost by applying them; memory keeps its contents.`}
            after={action.error && <Notice tone="bad" role="alert" action={again}>{setupWords(action.error.error)}</Notice>}>
            <button type="button" className="st-btn primary" disabled={!!action.busy} onClick={update}>{action.busy ? 'Updating…' : 'Update the database'}</button>
          </Row>}
    </Card>
  </div>
}

/** Accounts and Models are the site's own pages; the guide only says why the owner is on them. */
function Embedded({ state, title, words, error, children }: { state: StepState; title: string; words: string; error?: unknown; children: ReactNode }) {
  return <div className="su-embedded">
    <div className="st-page su-strip">
      <Notice tone={state === 'done' ? 'ok' : state === 'failed' ? 'bad' : 'info'} role="status">
        <b>{title}.</b> {state === 'done' ? 'Done. Continue below, or change anything here first.' : error ? errorWords(error) : words}
      </Notice>
    </div>
    {children}
  </div>
}

function modelsWords(overview: Loaded<Overview>): string {
  if (overview.status !== 'ready') return 'For each of the four roles pick a model, press Test, then Apply.'
  const off = overview.data.roles.filter(role => role.state === 'off').map(role => role.role)
  const failing = overview.data.roles.filter(role => role.state === 'failing').map(role => role.role)
  if (failing.length) return `${listRoles(failing)} ${failing.length === 1 ? 'is' : 'are'} failing. Open ${failing.length === 1 ? 'it' : 'them'} below, pick another model or fix the account, then Test and Apply.`
  if (off.length) return `Still to do: ${listRoles(off)}. For each role pick a model, press Test, then Apply. Apply needs a test that passed.`
  return 'Every role has a model. One thing is left: turn background work on, so memories are written and indexed by themselves.'
}

const MODES: { value: NonNullable<AddressStep['mode']>; label: string }[] = [
  { value: 'local', label: 'This computer only' }, { value: 'address', label: 'I have a secure address' }, { value: 'certificate', label: 'Install my certificate' },
]

function AddressStepPage({ address, onChanged, onRetry }: { address: AddressStep; onChanged: (run: FirstRun) => void; onRetry: () => void }) {
  const { api } = useApp()
  const action = useAction()
  const [mode, setMode] = useState<NonNullable<AddressStep['mode']>>(address.mode ?? 'local')
  const [site, setSite] = useState(address.mode === 'address' ? address.site_origin ?? '' : '')
  const [agents, setAgents] = useState(address.mode === 'address' ? address.agent_origin ?? '' : '')
  const [host, setHost] = useState(address.mode === 'certificate' && address.site_origin ? new URL(address.site_origin).hostname : '')
  const [certificate, setCertificate] = useState('')
  const [key, setKey] = useState('')
  const [sitePort, setSitePort] = useState(String(address.site_port ?? address.defaults.site_port))
  const [agentPort, setAgentPort] = useState(String(address.agent_port ?? address.defaults.agent_port))
  const [problem, setProblem] = useState<string>()

  const save = (change: AddressChange) => { setProblem(undefined); return action.run('save', async () => { onChanged(await api.setAddress(change)); setCertificate(''); setKey('') }) }
  const submit = (event: FormEvent) => {
    event.preventDefault()
    if (mode === 'local') return save({ mode })
    if (mode === 'address') {
      if (!site.trim()) return setProblem('Enter the secure address first, for example https://memory.example.com.')
      return save({ mode, site_origin: site.trim(), agent_origin: agents.trim() || undefined })
    }
    if (!host.trim()) return setProblem('Enter the name the certificate is for, such as memory.example.com.')
    if (!certificate.trim() || !key.trim()) return setProblem('Paste both the certificate and its private key.')
    return save({ mode, host: host.trim(), certificate, private_key: key, site_port: Number(sitePort) || undefined, agent_port: Number(agentPort) || undefined })
  }
  const shown = problem ?? (action.error ? setupWords(action.error.error) : undefined)
  const field = (id: string, label: string, hint: string, control: ReactNode) => <div className="st-field-wide">
    <label htmlFor={id}>{label}</label>{control}<span id={`${id}-hint`}>{hint}</span>
  </div>
  const saved = address.mode === mode && address.state !== 'todo'

  return <div className="st-page">
    <StepHead title="How you reach Memory" state={address.state}>
      Memory answers on this computer only until you choose otherwise. Other devices need a secure (https) address.
    </StepHead>
    {address.state !== 'todo' && <AddressStatus address={address} onRetry={onRetry} />}
    <Card title="Choose one" testId="address">
      <form className="st-form" onSubmit={submit} noValidate>
        <Segmented label="How you reach Memory" value={mode} options={MODES} onChange={value => { setMode(value); setProblem(undefined); action.clear() }} />
        {mode === 'local' && <p className="st-hint">Nothing to set up. You open Memory in a browser on the computer it runs on, and coding agents on that computer use it. You can change this later.</p>}
        {mode === 'address' && <>
          <p className="st-hint">Use this when something of yours already gives Memory a secure address, such as Tailscale or your own web server in front of it. That part keeps its own certificate; Memory only needs to know the address.</p>
          {field('site-address', 'Address of this site', 'The https:// address you will type in your browser, with nothing after the name.',
            <input id="site-address" type="text" inputMode="url" placeholder="https://memory.example.com" spellCheck={false} value={site} onChange={event => setSite(event.target.value)} aria-describedby="site-address-hint" />)}
          {field('agent-address', 'Address for coding agents on other computers (optional)', 'The https:// address that leads to Memory\'s agent port. Leave empty if your agents run on this computer.',
            <input id="agent-address" type="text" inputMode="url" placeholder="https://memory-agents.example.com" spellCheck={false} value={agents} onChange={event => setAgents(event.target.value)} aria-describedby="agent-address-hint" />)}
        </>}
        {mode === 'certificate' && <>
          <p className="st-hint">Use this when you have a certificate for your own name, from your domain provider or your organisation. Memory serves https itself with it and never issues or renews one: when it runs out, you paste the new one here.</p>
          {field('certificate-name', 'Name the certificate is for', 'The name your devices will use, without https://.',
            <input id="certificate-name" type="text" placeholder="memory.example.com" spellCheck={false} autoCapitalize="none" value={host} onChange={event => setHost(event.target.value)} aria-describedby="certificate-name-hint" />)}
          {field('certificate-text', 'Certificate', 'The certificate text, with any chain after it. It starts with -----BEGIN CERTIFICATE-----.',
            <textarea id="certificate-text" rows={5} spellCheck={false} value={certificate} onChange={event => setCertificate(event.target.value)} aria-describedby="certificate-text-hint" />)}
          {field('certificate-key', 'Private key', 'Sent once to Memory on this connection, kept in a private file on its computer and never shown again.',
            <textarea id="certificate-key" rows={5} spellCheck={false} autoComplete="off" value={key} onChange={event => setKey(event.target.value)} aria-describedby="certificate-key-hint" />)}
          <div className="su-ports">
            {field('site-port', 'Port for this site', 'Part of the address you will open.',
              <input id="site-port" type="text" inputMode="numeric" value={sitePort} onChange={event => setSitePort(event.target.value)} aria-describedby="site-port-hint" />)}
            {field('agent-port', 'Port for coding agents', 'Used by agents on other computers.',
              <input id="agent-port" type="text" inputMode="numeric" value={agentPort} onChange={event => setAgentPort(event.target.value)} aria-describedby="agent-port-hint" />)}
          </div>
        </>}
        {shown && <Notice tone="bad" role="alert">{shown}</Notice>}
        <button type="submit" className="st-btn primary" disabled={!!action.busy}>
          {action.busy ? 'Saving…' : mode === 'local' ? (saved ? 'Keep this computer only' : 'Use this computer only')
            : mode === 'address' ? 'Save this address' : address.mode === 'certificate' ? 'Replace the certificate' : 'Install the certificate'}
        </button>
      </form>
    </Card>
  </div>
}

function AddressStatus({ address, onRetry }: { address: AddressStep; onRetry: () => void }) {
  const again = <button type="button" className="st-btn sm" onClick={onRetry}><RefreshIcon size={13} />Check again</button>
  const expiry = address.certificate?.expires_at && <Row label="Certificate" testId="certificate"
    description={address.certificate.expires_soon
      ? 'It runs out soon. Get a new one from whoever issued it and install it below; nothing else changes.'
      : 'Memory warns here three weeks before it runs out. Whoever issued it renews it; you then install the new one below.'}>
    <Pill tone={address.certificate.expires_soon ? 'warn' : 'ok'}>
      Runs out {shortDate(address.certificate.expires_at)}{address.certificate.days_left !== undefined && ` (${address.certificate.days_left} days)`}
    </Pill>
  </Row>
  if (address.state === 'failed') {
    return <Notice tone="bad" role="alert" action={again}>
      {address.problem === 'certificate_expired' ? 'The installed certificate has run out, so Memory is not answering at your address. Install the new certificate below.'
        : address.problem === 'port_unavailable' ? 'Memory could not open its https ports when it started, so it is not answering at your address. Install the certificate again below, with other ports if something else uses these.'
          : `${problemWords(address.problem ?? '') ?? 'The installed certificate could not be used.'}`}
    </Notice>
  }
  if (address.mode === 'local') return <Card testId="address-status"><Row label="This computer only" description="Memory answers in a browser on the computer it runs on."><Pill tone="ok">Chosen</Pill></Row></Card>
  return <Card testId="address-status">
    {address.state === 'done'
      ? <Row label={address.here ? 'You are using this address now' : 'Your address works'} description={address.site_origin}><Pill tone="ok">Working</Pill></Row>
      : <Row label="Now open the new address and sign in there" align="top"
          description="This step turns done as soon as you do. If the page does not open, the address does not lead to Memory yet: check it, or choose This computer only below."
          after={<Notice tone="warn" role="status" action={again}>Waiting for you to sign in at {address.site_origin}.</Notice>}>
          <a className="st-btn primary" href={`${address.site_origin}/#/setup/address`} target="_blank" rel="noreferrer">Open {address.site_origin}</a>
        </Row>}
    {address.agent_origin && <Row label="Coding agents on other computers" description={address.agent_origin} />}
    {expiry}
  </Card>
}

function AgentStepPage({ guide, onChanged, onRetry }: { guide: FirstRun; onChanged: (run: FirstRun) => void; onRetry: () => void }) {
  const { api, now } = useApp()
  const action = useAction()
  const { agent } = guide
  // The command holds a one-time code the service never repeats: it lives only in this page.
  const [install, setInstall] = useState<InstallStep>()
  const [remote, setRemote] = useState(false)
  const create = () => action.run('create', async () => { const reply = await api.newInstallStep(remote && agent.remote); setInstall(reply.install); onChanged(reply) })
  const expired = install !== undefined && Date.parse(install.expires_at) <= now()
  const again = <button type="button" className="st-btn sm" onClick={onRetry}><RefreshIcon size={13} />Check again</button>

  return <div className="st-page">
    <StepHead icon={<AgentsIcon />} title="Connect your coding agent" state={agent.state === 'connected' ? 'done' : agent.state}>
      One command on the computer where you use Claude Code, Codex or another coding agent. From then on it remembers across sessions.
    </StepHead>
    {agent.state === 'connected' && <Notice tone="ok" role="status">
      {agentNames(agent.agents) ? `Connected and checked: ${agentNames(agent.agents)}. Start a new session there and memory is in it.` : 'A computer is connected. Start a new session there and memory is in it.'}
    </Notice>}
    {agent.state === 'failed' && <Notice tone="bad" role="alert">
      The command ran, but {agentNames(agent.failed) ? `${agentNames(agent.failed)} could not be set up` : 'the install did not finish'} on that computer. Create a new step below and run it again there; it is safe to repeat.
    </Notice>}
    <Card title={agent.state === 'connected' ? 'Connect another computer' : 'The install step'} testId="agent">
      {agent.remote && <Row label="Where is the agent?" description="A computer other than this one uses your secure address.">
        <Segmented label="Where the agent runs" value={remote ? 'other' : 'here'} options={[{ value: 'here', label: 'This computer' }, { value: 'other', label: 'Another computer' }]}
          onChange={value => { setRemote(value === 'other'); setInstall(undefined) }} />
      </Row>}
      {install && !expired && agent.state === 'waiting'
        ? <Row label="Run this in a terminal on that computer" align="top"
            description={`It needs Python 3 and curl, installs memory for the agents it finds and reports back here. The code inside works once, until ${clockTime(install.expires_at)}.`}
            after={<>
              <CommandBox command={install.command} label="Copy the command" />
              <Notice tone="info" role="status" action={again}>Waiting for the command to run. This page updates by itself when it has.</Notice>
            </>} />
        : <Row label={expired ? 'That step ran out' : agent.state === 'waiting' ? 'A step is already waiting' : 'Create the install step'}
            description={expired ? 'Its code worked for 30 minutes. Create a new one.'
              : agent.state === 'waiting' ? 'Its code was shown only once. If you no longer have the command, create a new step; the earlier one stops working.'
                : 'You get one command to copy. It carries a code that works once, so nothing secret stays in your clipboard.'}
            after={action.error && <Notice tone="bad" role="alert">{setupWords(action.error.error)}</Notice>}>
            <button type="button" className="st-btn primary" disabled={!!action.busy} onClick={create}>{action.busy ? 'Creating…' : agent.state !== 'todo' || expired ? 'Create a new step' : 'Create the step'}</button>
          </Row>}
    </Card>
  </div>
}

const SUMMARY: { id: Exclude<StepId, 'ready'>; done: string; open: string }[] = [
  { id: 'password', done: 'Your password is set.', open: '' },
  { id: 'database', done: 'The database is reachable and up to date.', open: 'The database needs attention.' },
  { id: 'address', done: 'How you reach Memory is chosen.', open: 'Memory answers on this computer only; no other choice is finished.' },
  { id: 'account', done: 'An account is connected.', open: 'No account is connected, so memory has no models.' },
  { id: 'models', done: 'Every role has a tested model and background work is on.', open: 'Some roles have no working model yet, or background work is off.' },
  { id: 'agent', done: 'A coding agent is connected.', open: 'No coding agent is connected yet.' },
]

function ReadyStep({ states, finished, busy, onFinish, problem }: {
  states: Record<Exclude<StepId, 'ready'>, StepState>; finished: boolean; busy: boolean; onFinish: () => void; problem?: string
}) {
  const open = SUMMARY.filter(item => states[item.id] !== 'done')
  return <div className="st-page">
    <StepHead title={open.length ? 'Almost there' : 'Memory is ready'} state={open.length ? 'current' : 'done'}>
      {open.length ? 'You can open Memory now and finish the rest later; this guide stays in the menu as Setup guide.' : 'Everything is set up. Your coding agent remembers from its next session on.'}
    </StepHead>
    <Card title="Where things stand" testId="summary">
      {SUMMARY.map(item => {
        const done = states[item.id] === 'done'
        return <Row key={item.id} testId={`summary-${item.id}`} label={done ? item.done : item.open}>
          {done ? <Pill tone="ok">Done</Pill> : <a className="st-btn sm" href={stepHref(item.id)}>Finish this step</a>}
        </Row>
      })}
    </Card>
    <Card title="Where to change things later">
      <Row label="Accounts and Models" description="The same pages you just used, under Models in the menu." />
      <Row label="Connected agents" description="Every computer and agent that uses this memory, under Connections." />
      <Row label="Setup guide" description="This guide, to change your address, replace a certificate or connect another computer." />
    </Card>
    {problem && <Notice tone="bad" role="alert">{problem}</Notice>}
    <footer className="su-next">
      <a className="st-btn ghost" href={stepHref('agent')}>Back</a>
      <button type="button" className="st-btn primary" disabled={busy} onClick={onFinish} data-testid="finish">
        {busy ? 'Opening…' : finished ? 'Back to Memory' : 'Open Memory'}<ArrowIcon size={14} />
      </button>
    </footer>
  </div>
}

/** For the pages that decide whether to show the guide: the install's guide state, or nothing when it cannot be read. */
export async function guideOpen(api: SettingsApi): Promise<boolean> {
  try { return !(await api.firstRun()).finished } catch { return false }
}
