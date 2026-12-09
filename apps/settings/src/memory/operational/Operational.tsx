import { useState } from 'react'
import { PointerIcon, ProcedureIcon, RefreshIcon } from '../../icons'
import { Pill } from '../../kit'
import { Chip, When } from '../../ui/parts'
import { MemoryError, supports } from '../client'
import type { PanelProps } from '../registry'
import { Failure, useResource } from '../resource'
import { list } from './client'
import { OperationalDetail } from './Detail'
import { title, type Family } from './types'
import './operational.css'
import { SearchField } from '../kit/SearchField'
export const Pointers = (props: PanelProps) => <Operational {...props} family="pointers" />
export const Procedures = (props: PanelProps) => <Operational {...props} family="procedures" />
function Operational(props: PanelProps & { family: Family }) {
  const { client, caps, family } = props
  const [filter, setFilter] = useState(''),
    [status, setStatus] = useState(''),
    [order, setOrder] = useState('newest')
  const [page, setPage] = useState(0),
    [cursors, setCursors] = useState<(string | undefined)[]>([undefined])
  const selected = props.record
  const select = (id?: string) => props.selectRecord?.(id)
  const [visited, visit] = useState<string[]>([])
  const cursor = cursors.at(-1)
  const listing = useResource(`${family}:${cursor ?? ''}`, (signal) =>
    supports(caps, 'GET', `/${family}`)
      ? list(client, family, signal, cursor)
      : Promise.reject(new MemoryError('coverage_incomplete')),
  )
  const rows = (listing.data?.items ?? [])
    .filter(
      (v) =>
        (!status || v.status === status) &&
        `${title(v)} ${v.id} ${v.scope.id}`.toLowerCase().includes(filter.toLowerCase()),
    )
    .sort((a, b) =>
      order === 'title' ? title(a).localeCompare(title(b)) : b.updated_at.localeCompare(a.updated_at),
    )
  const back = () => {
    select(undefined)
    requestAnimationFrame(() =>
      document.querySelector<HTMLElement>(`[data-operational-id="${CSS.escape(selected ?? '')}"]`)?.focus(),
    )
  }
  const counts = new Map<string, number>()
  for (const v of listing.data?.items ?? []) counts.set(v.status, (counts.get(v.status) ?? 0) + 1)
  const pointers = family === 'pointers'
  const sub = (item: (typeof rows)[number]) =>
    'paths' in item ? (item.paths[0] ?? item.object_refs[0]?.id ?? item.resolver_target_id) : 'steps' in item ? `${item.steps.length} steps · ${item.steps[0] ?? ''}` : ''
  const open = selected ? listing.data?.items.find((v) => v.id === selected) : undefined
  return (
    <section className="memory-operational ui-page" aria-label={pointers ? 'Pointers' : 'Procedures'}>
      <h2 className="sr-only">{pointers ? 'Pointers' : 'Procedures'}</h2>
      <div className="ui-search">
        <SearchField
          maxLength={200}
          value={filter}
          aria-label="Find in loaded records"
          placeholder={pointers ? 'Find a pointer by name, path or project' : 'Find a how-to by name or project'}
          className="ui-search-field"
          onValue={(value) => {
            setFilter(value)
            setPage(0)
          }}
        />
        {listing.data && <span className="ui-search-meta">{rows.length} of {listing.data.items.length}</span>}
      </div>
      <div className="ui-chips" role="group" aria-label="Operational status">
        <Chip on={!status} onClick={() => { setStatus(''); setPage(0) }} count={listing.data?.items.length}>All</Chip>
        {['active', 'pending', 'stale', 'broken', 'archived', 'expired'].filter((s) => counts.has(s) || status === s).map((s) => (
          <Chip key={s} on={status === s} color={STATUS_COLOR[s]} count={counts.get(s) ?? 0} onClick={() => { setStatus(status === s ? '' : s); setPage(0) }}>
            {s.charAt(0).toUpperCase() + s.slice(1)}
          </Chip>
        ))}
        <span className="ui-divider" aria-hidden="true" />
        <label className="ui-filter">
          <span>Sort records</span>
          <select
            value={order}
            onChange={(e) => {
              setOrder(e.target.value)
              setPage(0)
            }}
          >
            <option value="newest">Recently updated</option>
            <option value="title">Title</option>
          </select>
        </label>
        {(filter || status) && (
          <button type="button" className="st-btn ghost sm" onClick={() => { setFilter(''); setStatus(''); setPage(0) }}>
            Clear operational filters
          </button>
        )}
        <button
          type="button"
          className="st-btn ghost sm ui-push"
          onClick={() => {
            select(undefined)
            visit([])
            setPage(0)
            listing.refresh()
          }}
        >
          <RefreshIcon size={13} />Refresh list
        </button>
      </div>
      {listing.loading && !listing.data && <p role="status" className="ui-muted">Loading operational evidence…</p>}
      {listing.error !== undefined && <Failure error={listing.error} retry={listing.refresh} />}
      {listing.data && (
        <div className={selected ? 'ui-grid ui-split' : undefined}>
          <section className="st-card ui-list" aria-busy={listing.loading}>
            {!rows.length && (
              <div className="st-empty">
                <strong>{filter || status ? 'Nothing matches' : pointers ? 'No pointers yet' : 'No how-tos yet'}</strong>
                <span>
                  {filter || status
                    ? 'No loaded records match. Clear filters or continue to the next source page.'
                    : 'No operational records reported. Connect a source in Setup or inspect pending candidates in Review.'}
                </span>
              </div>
            )}
            <ul className="ui-rows">
              {rows.slice(page * 50, (page + 1) * 50).map((item) => (
                <li key={item.id}>
                  <button
                    type="button"
                    className={`ui-item${item.id === selected ? ' on' : ''}`}
                    data-operational-id={item.id}
                    aria-current={item.id === selected ? 'true' : undefined}
                    onClick={() => {
                      select(item.id)
                      visit((ids) => (ids.includes(item.id) ? ids : [...ids, item.id]))
                    }}
                  >
                    <span className={`ui-op-tile ${item.status}`} aria-hidden="true">{pointers ? <PointerIcon size={16} /> : <ProcedureIcon size={16} />}</span>
                    <span className="ui-item-main">
                      <span className="ui-item-title">{title(item)}</span>
                      <span className={`ui-item-sub${pointers ? ' ui-mono' : ''}`}>{sub(item)}</span>
                    </span>
                    <span className="ui-item-side">
                      <Pill tone={STATUS_TONE[item.status] ?? 'off'}>{item.status}</Pill>
                      <span><When at={item.updated_at} /></span>
                    </span>
                  </button>
                </li>
              ))}
            </ul>
            <div className="ui-pager">
              <span className="ui-faint">
                {listing.data.items.length} records loaded ·{' '}
                {listing.data.snapshot_revision
                  ? `snapshot ${listing.data.snapshot_revision}`
                  : 'Legacy bounded listing; completeness and snapshot unverified'}{' '}
                · checked {new Date(listing.checked!).toLocaleTimeString()}
              </span>
              {rows.length > 50 && (
                <>
                  <button type="button" className="st-btn sm" disabled={page === 0} onClick={() => setPage((n) => n - 1)}>
                    Previous records
                  </button>
                  <button type="button" className="st-btn sm" disabled={(page + 1) * 50 >= rows.length} onClick={() => setPage((n) => n + 1)}>
                    Next records
                  </button>
                </>
              )}
              {(cursors.length > 1 || listing.data.next_cursor) && (
                <>
                  <button
                    type="button"
                    className="st-btn sm"
                    disabled={cursors.length < 2}
                    onClick={() => {
                      setCursors((s) => s.slice(0, -1))
                      setPage(0)
                      visit([])
                    }}
                  >
                    Previous source page
                  </button>
                  <button
                    type="button"
                    className="st-btn sm"
                    disabled={!listing.data.next_cursor || cursors.includes(listing.data.next_cursor)}
                    onClick={() => {
                      setCursors((s) => [...s, listing.data!.next_cursor!])
                      setPage(0)
                      visit([])
                    }}
                  >
                    Next source page
                  </button>
                </>
              )}
            </div>
          </section>
          {selected && (
            <div className="st-card ui-pad ui-sticky ui-op-detail">
              {!open && (
                <>
                  <button type="button" className="st-btn sm ghost" onClick={back}>Back to list</button>
                  {listing.loading ? (
                    <p role="status">Loading operational detail…</p>
                  ) : listing.error !== undefined ? (
                    <Failure error={listing.error} retry={listing.refresh} />
                  ) : (
                    <p>Record unavailable in this authorized page. Return to the list to browse current evidence.</p>
                  )}
                </>
              )}
              {[...new Set([...visited, selected])].map((id) => {
                const item = listing.data!.items.find((v) => v.id === id)
                return (
                  item && (
                    <div key={id} hidden={selected !== id}>
                      <OperationalDetail {...props} initial={item} cursor={cursor} back={back} />
                    </div>
                  )
                )
              })}
            </div>
          )}
        </div>
      )}
    </section>
  )
}
const STATUS_TONE: Record<string, 'ok' | 'warn' | 'bad' | 'off'> = { active: 'ok', pending: 'warn', stale: 'warn', broken: 'bad' }
const STATUS_COLOR: Record<string, string> = { active: 'var(--success)', pending: 'var(--warn)', stale: 'var(--warn)', broken: 'var(--danger)' }
