/**
 * Parts of the model status that the Models page shows above its role cards:
 * sign-in-again banners, the first-visit checklist, the one-line status,
 * background work and re-index progress. The old Overview page is now Models.
 */
import { useAction, useApp } from '../app-context'
import type { Account, Overview, Reindex, Worker } from '../api/types'
import { count, money } from '../format'
import { ArrowIcon, CheckIcon, PowerIcon, WarningIcon } from '../icons'
import { Bar, Card, Facts, Notice, Row, StatusHeader } from '../kit'
import { pageHref } from '../router'
import { errorWords, listRoles, roleName } from '../words'

/** The provider ended a device sign-in. One button starts a new one right here. */
export function SignedOut({ account, onSignIn }: { account: Account; onSignIn: () => void }) {
  return <Card title={`${account.name} needs you to sign in again`} testId={`signed-out-${account.provider}`}>
    <Row label={account.used_by.length ? `${listRoles(account.used_by)} ${account.used_by.length === 1 ? 'is' : 'are'} waiting` : 'No role uses it right now'}
      description={`${account.name} signed this install out. Its models stay chosen and start working again as soon as you sign in.`}>
      <button type="button" className="st-btn primary" onClick={onSignIn}>Sign in again</button>
    </Row>
  </Card>
}

/** The first visit, in three steps. Each step links to the page that does it. */
export function Checklist({ setup }: { setup: Overview['setup'] }) {
  const steps = [
    {
      done: setup.account_connected, title: 'Connect an account',
      words: 'Paste an API key or sign in with a subscription. OpenRouter covers every role with one key.',
      href: pageHref('accounts'), action: 'Connect an account',
    },
    {
      done: setup.models_chosen, title: 'Pick models',
      words: 'Choose a model for each of the four roles: Search, Ranking, Writer and Judge.',
      href: pageHref('models'), action: 'Pick models',
    },
    {
      done: setup.working, title: 'Test and apply',
      words: 'Each choice is tested with a real call first. Apply then turns it on for every project.',
      href: pageHref('models'), action: 'Test and apply',
    },
  ]
  const current = steps.findIndex(step => !step.done)
  return <>
    <StatusHeader icon={<PowerIcon />} tone="info" title="Memory has no models yet">
      Memory still saves and finds notes by their exact words. Three steps turn on search by meaning and automatic memories.
    </StatusHeader>
    <Card title="Get started" testId="checklist">
      <ol className="st-steps">
        {steps.map((step, index) => {
          const kind = step.done ? 'done' : index === current ? 'current' : 'todo'
          return <li key={step.title} className={`st-step ${kind}`} data-step={kind}>
            <span className="st-step-mark" aria-hidden="true">{step.done && <CheckIcon size={15} />}</span>
            <span className="st-step-words">
              <strong>{step.title}{step.done && <span className="sr-only"> (done)</span>}</strong>
              <span>{step.words}</span>
            </span>
            {index === current && <a className="st-btn primary" href={step.href}>{step.action}<ArrowIcon size={14} /></a>}
          </li>
        })}
      </ol>
    </Card>
  </>
}

/** The four roles in one line: all working, some off, or which need attention. */
export function ModelsStatus({ overview }: { overview: Overview }) {
  const failing = overview.roles.filter(role => role.state === 'failing')
  const off = overview.roles.filter(role => role.state === 'off')
  const calls = overview.roles.reduce((sum, role) => sum + role.today.calls, 0)
  const metered = overview.roles.filter(role => role.today.cost_usd !== null)
  const cost = metered.reduce((sum, role) => sum + (role.today.cost_usd ?? 0), 0)
  const side = <Facts items={[{ label: 'Calls today', value: count(calls) }, { label: 'Cost today', value: money(metered.length ? cost : null) }]} />
  return failing.length > 0
    ? <StatusHeader icon={<WarningIcon />} tone="bad" side={side}
        title={failing.length === 1 ? `${roleName(failing[0].role)} needs attention` : `${failing.length} roles need attention`}>
        The other roles keep working. The fix is on {failing.length === 1 ? 'its card' : 'each card'} below.
      </StatusHeader>
    : off.length > 0
      ? <StatusHeader icon={<CheckIcon />} tone="warn" side={side} title={`Working, with ${listRoles(off.map(role => role.role))} off`}>
          Memory works without {off.length === 1 ? 'it' : 'them'}, with less. Choose a model below to turn {off.length === 1 ? 'it' : 'them'} on.
        </StatusHeader>
      : <StatusHeader icon={<CheckIcon />} tone="ok" side={side} title="Memory's models are working">
          All four roles have a model and answered their last call.
        </StatusHeader>
}

/** Background jobs write memories and re-index them. They call models only where this is on. */
export function BackgroundWork({ worker, onChanged }: { worker: Worker; onChanged: () => void }) {
  const { api } = useApp()
  const action = useAction()
  const where = worker.models === 'off' ? 'every project' : `${count(worker.projects.total - worker.projects.on)} of ${count(worker.projects.total)} projects`
  const turnOn = () => action.run('worker', async () => { await api.setWorker(true); onChanged() })
  return <Card title="Background work is off" testId="background-work">
    <Row label={`Off for ${where}`}
      description="Memory writes memories and re-indexes them in the background. There, those jobs may not call models, so nothing is written or re-indexed."
      after={action.error && <Notice tone="bad" role="alert">{errorWords(action.error.error)}</Notice>}>
      <button type="button" className="st-btn primary" disabled={!!action.busy} onClick={turnOn}>
        {action.busy ? 'Turning on…' : 'Turn on for every project'}
      </button>
    </Row>
  </Card>
}

export function ReindexProgress({ reindex }: { reindex: Reindex }) {
  const { memories, projects } = reindex
  const [done, total] = memories.total > 0 ? [memories.indexed, memories.total] : [projects.ready, projects.total]
  const percent = total > 0 ? Math.floor((done / total) * 100) : 0
  return <div className="st-progress" data-testid="reindex-progress">
    <Bar value={done} max={total} label={`${percent}% re-indexed`} />
    <span className="st-hint">
      {count(memories.indexed)} of {count(memories.total)} memories, {count(projects.ready)} of {count(projects.total)} projects done ({percent}%).
      {' '}Search keeps using each project's old index until its new one is ready.
    </span>
  </div>
}

/** Projects the re-index could not do, each with the service's reason. */
export function ReindexProblems({ reindex }: { reindex: Reindex }) {
  if (!reindex.problems.length) return null
  return <ul className="st-problems" data-testid="reindex-problems">
    {reindex.problems.map(problem => <li key={problem.project}><b>{problem.project}</b>: {problem.reason ?? (problem.state === 'failed' ? 'It could not be re-indexed.' : 'It is waiting.')}</li>)}
  </ul>
}

