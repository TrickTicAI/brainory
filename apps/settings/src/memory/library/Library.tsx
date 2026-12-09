import { useState, type ReactNode } from 'react'
import { LibraryIcon, PlusIcon, RefreshIcon } from '../../icons'
import { PageHeader, Pill } from '../../kit'
import { Chip, KINDS, KindTile, When, kindOf } from '../../ui/parts'
import { setIntent } from '../../ui/intent'
import { MemoryError, supports, type MemoryClient } from '../client'
import { Failure, useResource } from '../resource'
import { memoryHash } from '../navigation'
import { confidences, initialFilters, kinds, sensitivities, type Capabilities, type Filters, type Item } from '../types'
import { SearchField } from '../kit/SearchField'
import type { Stats } from '../overview/Overview'

/** Where a memory applies, in the service's own words for each kind. */
const APPLIES: Record<string, string> = {
  owner_preference: 'Applies to all your work',
  project: 'Applies to this project',
  quarantine: 'Older scope, kept as found',
  business_context: 'Applies to this business context',
}
export function ApplicabilityLabel({ item }: { item: Item }) {
  const a = item.applicability
  if (a && a.provenance === undefined) {
    const o = a.observation
    return (
      <span>
        {a.kind === 'workspace' && o
          ? `Applies to one workspace${o.branch_ref ? ` · ${o.branch_ref}` : ''}${o.dirty ? ' · dirty tree' : ''}${o.commit_oid ? ` · ${o.commit_oid.slice(0, 12)}` : ' · commit unknown'}`
          : (APPLIES[a.kind] ?? a.kind)}
      </span>
    )
  }
  return (
    <span>
      {a
        ? `${a.kind}${a.workspace_id ? ` · ${a.workspace_id}` : ''} · ${a.provenance}${a.stale ? ' · historical/stale' : ''}${a.dirty ? ' · dirty tree' : ''}${a.commit ? ` · ${a.commit.slice(0, 12)}` : ' · commit unknown'}`
        : `${item.scope.type === 'global_user' ? 'Every project' : 'This project'} · no workspace recorded`}
    </span>
  )
}

export const confidenceTone = (c: string) => (c === 'confirmed' ? 'ok' : c === 'likely' ? 'info' : c === 'outdated' ? 'bad' : 'warn')
export const confidenceWord = (c: string) => c.charAt(0).toUpperCase() + c.slice(1)

export function Library({
  client,
  caps,
  filters,
  setFilters,
  open,
  revision,
  tabs,
  selected,
}: {
  client: MemoryClient
  caps: Capabilities
  filters: Filters
  setFilters: (f: Filters) => void
  open: (id: string) => void
  revision: number
  tabs?: ReactNode
  /** The memory open beside the list. */
  selected?: string
}) {
  const [pages, setPages] = useState<{ filterKey: string; stack: { cursor?: string; offset: number }[] }>({
    filterKey: '',
    stack: [{ offset: 0 }],
  })
  const filterKey = JSON.stringify(filters)
  const stack = pages.filterKey === filterKey ? pages.stack : [{ offset: 0 }]
  const position = stack.at(-1)!
  const listing = useResource(
    `${revision}:${filterKey}:${JSON.stringify(position)}`,
    (signal) =>
      supports(caps, 'GET', '/items')
        ? client.list(filters, position.cursor, position.offset, signal)
        : Promise.reject(new MemoryError('coverage_incomplete')),
    250,
  )
  const stats = useResource(`library-stats:${revision}`, async (signal) =>
    supports(caps, 'GET', '/stats') ? (await client.request<Stats>('/stats', signal)).data : undefined,
  )
  const change = (field: keyof Filters, value: string | boolean) => setFilters({ ...filters, [field]: value })
  const select = (label: string, field: keyof Filters, values: string[], all = 'All') => (
    <label className="ui-filter">
      <span>{label}</span>
      <select value={String(filters[field])} onChange={(e) => change(field, e.target.value)}>
        <option value="">{all}</option>
        {values.map((v) => (
          <option key={v} value={v}>{v.charAt(0).toUpperCase() + v.slice(1)}</option>
        ))}
      </select>
    </label>
  )
  const data = listing.data
  const byKind = stats.data?.active_by_kind ?? {}
  const total = stats.data?.active_items
  const more = Boolean(filters.as_of || filters.tag || filters.source || filters.workspace_id || filters.include_historical)
  const filtered = Object.entries(filters).some(([k, v]) => v !== initialFilters[k as keyof Filters])
  return (
    <section aria-label="Memory library" className="ui-page">
      <PageHeader icon={<LibraryIcon />} tone="work" title="Library"
        actions={<>
          <button type="button" className="st-btn" onClick={listing.refresh} aria-label="Refresh library"><RefreshIcon size={14} />Refresh</button>
          <a className="st-btn primary" href={memoryHash({ page: 'overview', binding: client.binding })} onClick={() => setIntent({ remember: '' })}>
            <PlusIcon size={14} />Remember a fact
          </a>
        </>}>
        {total != null ? `${total.toLocaleString('en-US')} memories kept` : 'Kept memories, their sources and history.'}
        {stats.data?.pending_candidates ? ` · ${stats.data.pending_candidates} waiting for review` : ''}
      </PageHeader>
      {tabs}
      <div className="ui-search">
        <SearchField value={filters.query} onValue={(value) => change('query', value)} aria-label="Search" placeholder="Search memories by words or meaning" className="ui-search-field" />
        {data && <span className="ui-search-meta">{data.total ?? data.items.length} {filters.query ? 'matches' : 'shown'}</span>}
      </div>
      <div className="ui-chips" role="group" aria-label="Kind">
        <Chip on={!filters.kind} onClick={() => change('kind', '')} count={total}>All</Chip>
        {kinds.map((k) => (
          <Chip key={k} on={filters.kind === k} onClick={() => change('kind', filters.kind === k ? '' : k)} color={`var(--series-${KINDS[k]?.series ?? 6})`} count={byKind[k]}>
            {kindOf(k).plural}
          </Chip>
        ))}
        <span className="ui-divider" aria-hidden="true" />
        {select('Status', 'status', ['active', 'archived', 'deleted', 'superseded', 'expired'], 'Any status')}
        {select('Confidence', 'confidence', confidences, 'Any confidence')}
        {select('Sensitivity', 'sensitivity', sensitivities, 'Any sensitivity')}
        <label className="ui-filter">
          <span>Order</span>
          <select value={filters.order} onChange={(e) => change('order', e.target.value)}>
            <option value="created_desc">Newest first</option>
            <option value="created_asc">Oldest first</option>
          </select>
        </label>
        {filtered && <button type="button" className="st-btn ghost sm" onClick={() => setFilters(initialFilters)}>Clear filters</button>}
      </div>
      <details className="ui-more" open={more || undefined}>
        <summary>More filters{more ? ' (active)' : ''}</summary>
        <div className="ui-chips">
          <label className="ui-filter"><span>Tag</span><input value={filters.tag} onChange={(e) => change('tag', e.target.value)} /></label>
          <label className="ui-filter"><span>Source</span><input value={filters.source} onChange={(e) => change('source', e.target.value)} /></label>
          <label className="ui-filter">
            <span>As of (UTC)</span>
            <input type="datetime-local" value={filters.as_of.replace(/Z$/, '')} onChange={(e) => change('as_of', e.target.value ? `${e.target.value}Z` : '')} />
          </label>
          <label className="ui-filter"><span>Workspace ID</span>
            <input value={filters.workspace_id} onChange={(e) => change('workspace_id', e.target.value)} placeholder="Current workspace" /></label>
          <label className="ui-check">
            <input type="checkbox" checked={filters.include_historical} onChange={(e) => change('include_historical', e.target.checked)} />
            Include older workspace evidence
          </label>
        </div>
      </details>
      {filters.as_of && (
        <div className="ui-strip" role="status">Showing memory as it was at {filters.as_of}. Today's privacy and access rules still apply.</div>
      )}
      {!supports(caps, 'GET', '/items') ? (
        <p className="ui-muted">This memory service does not let this sign-in browse memories.</p>
      ) : (
        <>
          {listing.loading && !data && <p role="status" className="ui-muted">Loading memories…</p>}
          {listing.error !== undefined && (
            <Failure
              key={String(listing.checked)}
              error={listing.error}
              retry={() => {
                if (listing.error instanceof MemoryError && listing.error.code === 'cursor_expired')
                  setPages({ filterKey, stack: [{ offset: 0 }] })
                else listing.refresh()
              }}
            />
          )}
          {data && (
            <section className="st-card ui-list" aria-busy={listing.loading}>
              {data.items.length === 0 && (
                <div className="st-empty">
                  <strong>{filtered ? 'No memories match' : 'No memories yet'}</strong>
                  <span>{filtered ? 'Clear the filters to see everything.' : 'They appear here once agents save something and it is kept in Review.'}</span>
                </div>
              )}
              <ul className="ui-rows">
                {data.items.map((item) => (
                  <li key={item.id}>
                    <button type="button" className={`ui-item${item.id === selected ? ' on' : ''}`} data-memory-id={item.id} onClick={() => open(item.id)}
                      aria-current={item.id === selected ? 'true' : undefined}>
                      <KindTile kind={item.kind} />
                      <span className="ui-item-main">
                        <span className="ui-item-title">{item.title || 'Untitled memory'}</span>
                        <span className="ui-item-sub">{item.summary || item.content}</span>
                      </span>
                      <span className="ui-item-side">
                        <span className="ui-inline">
                          {item.pinned && <Pill tone="off">Pinned</Pill>}
                          {item.status !== 'active' && <Pill tone="off">{item.status}</Pill>}
                          <Pill tone={confidenceTone(item.confidence)}>{confidenceWord(item.confidence)}</Pill>
                        </span>
                        <span>{kindOf(item.kind).label} · <When at={item.updated_at} /></span>
                      </span>
                    </button>
                  </li>
                ))}
              </ul>
              {(stack.length > 1 || data.next_cursor || (data.total !== undefined && position.offset + data.items.length < data.total)) && (
                <div className="ui-pager">
                  <span className="ui-faint">
                    {position.offset + 1}–{position.offset + data.items.length}{data.total !== undefined ? ` of ${data.total.toLocaleString('en-US')}` : ''}
                  </span>
                  <button type="button" className="st-btn sm" disabled={stack.length === 1} onClick={() => setPages({ filterKey, stack: stack.slice(0, -1) })}>
                    Previous page
                  </button>
                  <button
                    type="button"
                    className="st-btn sm"
                    disabled={
                      data.next_cursor === null ||
                      (!data.next_cursor &&
                        (data.items.length < 50 || (data.total !== undefined && position.offset + data.items.length >= data.total)))
                    }
                    onClick={() =>
                      setPages({ filterKey, stack: [...stack, { cursor: data.next_cursor ?? undefined, offset: position.offset + data.items.length }] })
                    }
                  >
                    Next page
                  </button>
                </div>
              )}
            </section>
          )}
        </>
      )}
    </section>
  )
}
