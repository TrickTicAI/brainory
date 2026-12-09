import { useState } from 'react'
import { ROLES, type Role, type Usage, type UsageRow } from '../api/types'
import { useApp, useLoad } from '../app-context'
import { count, dayLabel, lastDays, money } from '../format'
import { UsageIcon } from '../icons'
import { Bar, Card, EmptyState, LoadError, Loading, Notice, PageHeader, Segmented } from '../kit'
import { pageHref } from '../router'
import { StackedBars, StatTile } from '../ui/charts'
import { roleName } from '../words'

type Kind = Role | 'other'
type Filter = Kind | 'all'

/** Search, Ranking, Writer, Judge, then other jobs: the same colours as on Models. */
const CHART_SERIES = [1, 7, 2, 4, 6]
const nothing: Usage = { calls: 0, failures: 0, cost_usd: null }
/** Flat-rate calls have no cost; a total is metered as soon as one part is. */
function add(sum: Usage, row: UsageRow): Usage {
  return {
    limit_refusals: (sum.limit_refusals ?? 0) + row.limit_refusals,
    calls: sum.calls + row.calls, failures: sum.failures + row.failures,
    cost_usd: sum.cost_usd === null && row.cost_usd === null ? null : (sum.cost_usd ?? 0) + (row.cost_usd ?? 0),
  }
}
const total = (rows: UsageRow[]) => rows.reduce(add, nothing)
const kindName = (kind: Kind) => kind === 'other' ? 'Other memory jobs' : roleName(kind)

function Cells({ usage }: { usage: Usage }) {
  return <>
    <td>{count(usage.calls)}</td>
    <td className={usage.failures ? 'bad' : 'quiet'}>{count(usage.failures)}</td>
    <td className={usage.limit_refusals ? 'bad' : 'quiet'}>{count(usage.limit_refusals ?? 0)}</td>
    <td className={usage.cost_usd === null ? 'quiet' : ''}>{usage.calls ? money(usage.cost_usd) : '–'}</td>
  </>
}

/** Read-only: what memory's models did and what the metered ones cost. There is no spending control here. */
export function UsagePage() {
  const { now } = useApp()
  const [days, setDays] = useState(14)
  const [filter, setFilter] = useState<Filter>('all')
  const { state, busy, reload } = useLoad(app => app.api.usage(days), String(days))

  const rows = state.status === 'ready' ? state.data.rows : []
  // Jobs outside the four roles get a line only when there were any.
  const kinds: Kind[] = rows.some(row => row.role === 'other') ? [...ROLES, 'other'] : [...ROLES]
  const byKind = kinds.map(kind => ({ kind, usage: total(rows.filter(row => row.role === kind)) }))
  const all = total(rows)
  const shown = filter === 'all' ? rows : rows.filter(row => row.role === filter)
  const byDay = lastDays(days, now()).map(date => ({ date, usage: total(shown.filter(row => row.date === date)) }))
  const busiest = Math.max(1, ...byDay.map(day => day.usage.calls))
  // Oldest on the left, as time reads.
  const byDayAll = [...lastDays(days, now())].reverse().map(date => ({ date, usage: total(rows.filter(row => row.date === date)) }))
  const unpriced = rows.reduce((sum, row) => sum + row.unknown_cost_calls, 0)

  return <div className="st-page st-page-wide">
    <PageHeader icon={<UsageIcon />} tone="agents" title="Usage"
      actions={<Segmented label="Period" value={days} onChange={setDays} options={[{ value: 7, label: '7 days' }, { value: 14, label: '14 days' }, { value: 30, label: '30 days' }]} />}>
      Calls, failures, limit refusals and metered cost for each role. Limit refusals were not sent to a provider. To limit spending, set a limit on the key at your provider.
    </PageHeader>
    {state.status === 'loading' && <Loading>Loading usage…</Loading>}
    {state.status === 'error' && <LoadError error={state.error} onRetry={reload} busy={busy} />}
    {state.status === 'ready' && (all.calls === 0 && all.failures === 0 && !all.limit_refusals
      ? <Card><EmptyState icon={<UsageIcon size={20} />} title="No model calls in this period"
          action={<a className="st-btn" href={pageHref('models')}>Open Models</a>}>
          Usage shows up here after memory's first model call. Models shows whether each role has a model.
        </EmptyState></Card>
      : <>
        <div className="ui-grid ui-cols-4 st-usage-tiles">
          <StatTile label="Calls" value={count(all.calls)} trend={byDayAll.map(day => day.usage.calls)} />
          <StatTile label="Failures" value={count(all.failures)} color={all.failures ? 'var(--danger)' : undefined} />
          <StatTile label="Limit refusals" value={count(all.limit_refusals ?? 0)} color={all.limit_refusals ? 'var(--warn)' : undefined} />
          <StatTile label="Metered cost" value={money(all.cost_usd)} />
        </div>
        <Card testId="usage-chart" title="Calls per day" lead="Stacked by role. Hover a day for its numbers.">
          <StackedBars title={`Calls per day, last ${days} days`} labels={byDayAll.map(day => dayLabel(day.date, now()))}
            series={kinds.map((kind, index) => ({ name: kindName(kind), color: `var(--series-${CHART_SERIES[index] ?? 6})`,
              values: byDayAll.map(day => rows.filter(row => row.role === kind && row.date === day.date).reduce((sum, row) => sum + row.calls, 0)) }))} />
        </Card>
        <Card flush testId="usage-by-role" title="By role" lead={`The last ${days} days, counted in UTC. Subscription calls are included in the subscription and show no cost.`}>
          <div className="st-table-wrap"><table className="st-table">
            <thead><tr><th scope="col">Role</th><th scope="col">Calls</th><th scope="col">Failures</th><th scope="col">Limit refusals</th><th scope="col">Metered cost</th></tr></thead>
            <tbody>
              {byKind.map(entry => <tr key={entry.kind}><th scope="row">{kindName(entry.kind)}</th><Cells usage={entry.usage} /></tr>)}
              <tr><th scope="row">All roles</th><Cells usage={all} /></tr>
            </tbody>
          </table></div>
        </Card>
        {unpriced > 0 && <Notice tone="info" role="status">
          The provider reported no cost for {count(unpriced)} {unpriced === 1 ? 'call' : 'calls'}, so the real total can be higher. Your provider's own page has the exact amount.
        </Notice>}
        <Card flush testId="usage-by-day" title="By day"
          actions={<Segmented small label="Role" value={filter} onChange={setFilter}
            options={[{ value: 'all', label: 'All' }, ...ROLES.map(role => ({ value: role, label: roleName(role) }))]} />}>
          <div className="st-table-wrap"><table className="st-table">
            <thead><tr><th scope="col">Day</th><th scope="col" className="bar"><span className="sr-only">Share of the busiest day</span></th><th scope="col">Calls</th><th scope="col">Failures</th><th scope="col">Limit refusals</th><th scope="col">Metered cost</th></tr></thead>
            <tbody>
              {byDay.map(day => <tr key={day.date}>
                <th scope="row">{dayLabel(day.date, now())}</th>
                <td className="bar"><Bar value={day.usage.calls} max={busiest} label={`${count(day.usage.calls)} calls`} /></td>
                <Cells usage={day.usage} />
              </tr>)}
            </tbody>
          </table></div>
        </Card>
      </>)}
  </div>
}
