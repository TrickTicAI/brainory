import { useEffect, useMemo, useRef, useState, type RefObject } from 'react'
import { FitIcon, GraphIcon, ListIcon, RefreshIcon, SearchIcon, ZoomInIcon, ZoomOutIcon } from '../../icons'
import { Segmented } from '../../kit'
import { setIntent, takeIntent } from '../../ui/intent'
import { clearsContent, MemoryError, supports } from '../client'
import type { PanelProps } from '../registry'
import { Failure, useResource } from '../resource'
import { Canvas, type Camera, type CanvasHandle, type GraphMode } from './Canvas'
import { graphPage, mergeGraph, NODE_LIMIT } from './client'
import { kindOrder, kindSeries, weeklyCounts } from './layout'
import { emptyGraph, type ClusterPage, type Entity, type GraphData, type GraphFilters } from './types'
import { Inspector } from './Inspector'
import './graph.css'

interface ViewState {
  selected?: string
  edge?: string
  list: boolean
  camera: Camera
  mode: GraphMode
}
/** Pages loaded by themselves when the graph opens, up to the display limit. */
const AUTO_PAGES = 3

export function Graph(props: PanelProps) {
  const view = useRef<ViewState>({ list: false, camera: { x: 0, y: 0, zoom: 1 }, mode: 'map' })
  const [filters, setFilters] = useState<GraphFilters>({ search: '', kind: '', workspace_id: '' })
  const [typed, setTyped] = useState('')
  useEffect(() => {
    const t = window.setTimeout(() => setFilters((f) => (f.search === typed ? f : { ...f, search: typed })), 300)
    return () => window.clearTimeout(t)
  }, [typed])
  if (!supports(props.caps, 'GET', '/graph/entities'))
    return <section aria-label="Memory graph" className="ui-page"><p className="ui-muted">This memory service does not offer the graph for this project.</p></section>
  return (
    <section aria-label="Memory graph" className="ui-graph-page">
      <Explorer key={JSON.stringify(filters)} {...props} filters={filters} view={view} typed={typed} setTyped={setTyped}
        clear={() => { setTyped(''); setFilters({ search: '', kind: '', workspace_id: '' }) }} setFilters={setFilters} />
    </section>
  )
}

function Explorer({ client, caps, openItem, navigate, filters, view, typed, setTyped, clear, setFilters }: PanelProps & {
  filters: GraphFilters
  view: RefObject<ViewState>
  typed: string
  setTyped: (v: string) => void
  clear: () => void
  setFilters: (f: GraphFilters) => void
}) {
  const initial = useResource(JSON.stringify(filters), (signal) => graphPage(client, filters, signal), 250)
  const [additional, setAdditional] = useState<GraphData>()
  const [selected, select] = useState<string | undefined>(view.current.selected),
    [edge, inspect] = useState<string | undefined>(view.current.edge)
  const [list, setList] = useState(view.current.list)
  const [mode, setMode] = useState<GraphMode>(view.current.mode)
  const [hidden, setHidden] = useState<Set<string>>(new Set())
  const [asOf, setAsOf] = useState<number>()
  const [pending, setPending] = useState(false),
    [error, setError] = useState<unknown>()
  const [denied, setDenied] = useState(false)
  const [continuation, setContinuation] = useState<{ root?: string; cursor?: string; more: boolean }>()
  const [autoLoaded, setAutoLoaded] = useState(0)
  const active = useRef<AbortController | undefined>(undefined)
  const canvas = useRef<CanvasHandle>(null)
  const search = useRef<HTMLInputElement>(null)
  useEffect(() => () => active.current?.abort(), [])
  const load = async (root?: string, cursor?: string, replace = false) => {
    if (pending && !replace) return
    if (replace) active.current?.abort()
    const controller = new AbortController()
    active.current = controller
    setPending(true)
    setError(undefined)
    try {
      const page = await graphPage(client, filters, controller.signal, cursor, root)
      if (controller.signal.aborted) return
      setAdditional((old) =>
        mergeGraph(
          replace ? emptyGraph : (old ?? (initial.data ? mergeGraph(emptyGraph, initial.data) : emptyGraph)),
          page,
        ),
      )
      setContinuation({ root, cursor: page.page.next_cursor ?? undefined, more: page.page.has_more })
    } catch (e) {
      if (!controller.signal.aborted) {
        setError(e)
        if (clearsContent(e)) {
          setDenied(true)
          setAdditional(undefined)
        }
      }
    } finally {
      if (!controller.signal.aborted) setPending(false)
    }
  }
  const graph = additional ?? (initial.data ? mergeGraph(emptyGraph, initial.data) : emptyGraph)
  const page = continuation ?? { cursor: initial.data?.page.next_cursor ?? undefined, more: initial.data?.page.has_more ?? false }
  // The map fills itself: a few more pages load in after the first, so the picture grows on screen.
  useEffect(() => {
    if (!initial.data || pending || denied || error !== undefined || page.root) return
    if (autoLoaded >= AUTO_PAGES - 1 || !page.more || !page.cursor || graph.capped || graph.entities.length >= NODE_LIMIT) return
    setAutoLoaded((n) => n + 1)
    void load(undefined, page.cursor)
  }, [initial.data, pending, page.more, page.cursor, graph.entities.length]) // eslint-disable-line react-hooks/exhaustive-deps
  // An entity handed over from Ctrl K: focus it, or start its neighbourhood when it is not loaded.
  const wanted = useRef(takeIntent('focusEntity'))
  useEffect(() => {
    const id = wanted.current
    if (!id || !initial.data) return
    wanted.current = undefined
    if (graph.entities.some((e) => e.id === id)) choose(id)
    else if (supports(caps, 'GET', '/graph/neighborhood')) { choose(id); void load(id, undefined, true) }
  }, [initial.data]) // eslint-disable-line react-hooks/exhaustive-deps

  const kinds = useMemo(() => kindOrder(graph.entities), [graph.entities])
  const counts = useMemo(() => {
    const m = new Map<string, number>()
    for (const e of graph.entities) m.set(e.kind, (m.get(e.kind) ?? 0) + 1)
    return m
  }, [graph.entities])
  const weeks = useMemo(() => weeklyCounts(graph.edges), [graph.edges])
  const byId = useMemo(() => new Map(graph.entities.map((e) => [e.id, e])), [graph.entities])
  const choose = (id: string | undefined) => {
    view.current.selected = id
    view.current.edge = undefined
    select(id)
    inspect(undefined)
  }
  const closeInspector = () => {
    const id = edge ?? selected
    const selector = edge ? 'data-edge-id' : 'data-entity-id'
    if (edge) {
      view.current.edge = undefined
      inspect(undefined)
    } else {
      view.current.selected = undefined
      select(undefined)
    }
    requestAnimationFrame(() => {
      const origin = document.querySelector<HTMLElement>(`[${selector}="${CSS.escape(id ?? '')}"]`)
      if (origin?.getClientRects().length) origin.focus()
      else document.querySelector<HTMLElement>('.ui-graph-canvas canvas')?.focus()
    })
  }
  const openEdge = (id: string) => {
    view.current.edge = id
    inspect(id)
    requestAnimationFrame(() => document.getElementById('memory-edge-inspector')?.focus())
  }
  const refreshed = () => {
    setAdditional(undefined)
    setContinuation(undefined)
    setDenied(false)
    setError(undefined)
    setAutoLoaded(0)
    initial.refresh()
  }
  const entity = selected ? byId.get(selected) : undefined
  const entityLinks = useMemo(() => {
    if (!selected) return []
    return graph.edges.flatMap((e) => {
      const other = e.source_entity_id === selected ? byId.get(e.target_entity_id) : e.target_entity_id === selected ? byId.get(e.source_entity_id) : undefined
      return other ? [{ relation: e.relation_kind, other, series: kindSeries(other.kind, kinds) }] : []
    })
  }, [selected, graph.edges, byId, kinds])
  const edgeRow = edge ? graph.edges.find((row) => row.id === edge) : undefined
  const panel = Boolean((entity || edgeRow) && !list)
  const asOfLabel = asOf === undefined ? 'Today' : new Date(asOf).toLocaleDateString('en-GB', { day: 'numeric', month: 'short', year: 'numeric' })
  return (
    <div
      className={`ui-graph${panel ? ' with-panel' : ''}`}
      onKeyDown={(e) => {
        if (e.key === 'Escape' && (edge || selected)) {
          e.preventDefault()
          e.stopPropagation()
          closeInspector()
        } else if (e.key === '/' && document.activeElement?.tagName !== 'INPUT') {
          e.preventDefault()
          search.current?.focus()
        }
      }}
    >
      {!list && !denied && (
        <Canvas ref={canvas} data={graph} kinds={kinds} hidden={hidden} mode={mode} asOf={asOf} selected={selected} select={choose} inspect={openEdge}
          initialCamera={view.current.camera} cameraChanged={(camera) => { view.current.camera = camera }} inset={panel ? 390 : 0} />
      )}
      <div className="ui-graph-panel ui-graph-top-left ui-fade">
        <div className="ui-inline ui-graph-title">
          <span className="ui-kind ui-tile" style={{ width: 32, height: 32, color: 'var(--accent)' }} aria-hidden="true"><GraphIcon size={16} /></span>
          <span className="ui-item-main"><h2>Graph</h2><span className="ui-muted ui-small" role="status">
            {initial.data ? `${graph.entities.length} things · ${graph.edges.length} links${page.more || graph.capped ? ' · more available' : ''}` : 'Loading…'}
          </span></span>
        </div>
        <label className="ui-graph-search">
          <SearchIcon size={14} />
          <input ref={search} maxLength={200} value={typed} onChange={(e) => setTyped(e.target.value)} placeholder="Find anything…" aria-label="Search entities" />
          <kbd className="ui-kbd">/</kbd>
        </label>
        <div className="ui-legend-list" role="group" aria-label="Show kinds">
          {kinds.map((kind) => {
            const on = !hidden.has(kind)
            return (
              <button type="button" key={kind} className={`ui-legend-row${on ? '' : ' off'}`} aria-pressed={on}
                onClick={() => setHidden((h) => { const n = new Set(h); if (n.has(kind)) n.delete(kind); else n.add(kind); return n })}>
                <i style={{ background: `var(--series-${kindSeries(kind, kinds)})` }} />
                <span>{kind}</span><span className="ui-faint">{counts.get(kind)}</span>
                <span className={`ui-mini-switch${on ? ' on' : ''}`} aria-hidden="true" />
              </button>
            )
          })}
        </div>
        {mode === 'clusters' && supports(caps, 'GET', '/graph/clusters') && (
          <Clusters filters={filters} client={client} caps={caps} select={(id) => { choose(id); void load(id, undefined, true) }} />
        )}
        {(filters.kind || filters.workspace_id || filters.observation_id) && (
          <button type="button" className="st-btn sm ghost" onClick={clear}>Clear graph filters</button>
        )}
        <details className="ui-more">
          <summary>Filters</summary>
          <label className="ui-filter"><span>Entity kind</span><input maxLength={80} value={filters.kind} onChange={(e) => setFilters({ ...filters, kind: e.target.value })} /></label>
          <label className="ui-filter"><span>Workspace filter</span><input maxLength={128} value={filters.workspace_id} onChange={(e) => setFilters({ ...filters, workspace_id: e.target.value })} /></label>
          <label className="ui-filter"><span>Workspace observation</span><input maxLength={128} value={filters.observation_id ?? ''} onChange={(e) => setFilters({ ...filters, observation_id: e.target.value })} /></label>
        </details>
      </div>
      <div className={`ui-graph-toolbar ui-fade${panel ? ' shifted' : ''}`}>
        <Segmented label="Layout" small value={mode} onChange={(m) => { view.current.mode = m; setMode(m) }}
          options={[{ value: 'map', label: 'Map' }, { value: 'clusters', label: 'Clusters' }, { value: 'timeline', label: 'Timeline' }]} />
        <span className="st-seg sm" role="group" aria-label="Zoom">
          <button type="button" onClick={() => canvas.current?.zoom(1.25)} aria-label="Zoom in" disabled={list}><ZoomInIcon size={14} /></button>
          <button type="button" onClick={() => canvas.current?.zoom(0.8)} aria-label="Zoom out" disabled={list}><ZoomOutIcon size={14} /></button>
          <button type="button" onClick={() => canvas.current?.fit()} aria-label="Fit to screen" disabled={list}><FitIcon size={14} /></button>
        </span>
        <button type="button" className="st-btn sm" id="memory-graph-mode" aria-pressed={list} onClick={() => { view.current.list = !list; setList(!list) }}>
          <ListIcon size={14} />{list ? 'Show graph' : 'List only'}
        </button>
        <button type="button" className="st-btn sm" onClick={refreshed} disabled={pending} aria-label="Refresh graph"><RefreshIcon size={14} /></button>
      </div>
      {!list && graph.edges.length > 0 && (
        <div className="ui-graph-panel ui-graph-bottom-left ui-fade">
          <div className="ui-row-head"><span className="ui-muted ui-small">Shown as of</span><b className="ui-small">{asOfLabel}</b></div>
          <div className="ui-histogram" aria-hidden="true">
            {weeks.map((w, i) => {
              const peak = Math.max(1, ...weeks.map((x) => x.count))
              return <i key={i} style={{ height: `${8 + (w.count / peak) * 26}px`, background: asOf === undefined || w.start <= asOf ? 'var(--accent)' : 'var(--border-strong)' }} />
            })}
          </div>
          <input type="range" min={0} max={weeks.length} value={asOf === undefined ? weeks.length : Math.max(0, weeks.findIndex((w) => w.start > asOf))}
            aria-label="Show links learned up to" aria-valuetext={asOfLabel}
            onChange={(e) => { const i = Number(e.target.value); setAsOf(i >= weeks.length ? undefined : weeks[i].start) }} />
        </div>
      )}
      <div className="ui-graph-status">
        {initial.loading && <p role="status">Loading bounded graph…</p>}
        {initial.error !== undefined && <Failure error={initial.error} retry={refreshed} />}
        {error !== undefined && <Failure error={error} retry={refreshed} />}
        {initial.data?.stale && <p className="ui-strip warn">This graph may be out of date. Refresh before relying on its links.</p>}
        {initial.data && !graph.entities.length && (
          <div className="st-empty"><strong>{Object.values(filters).some(Boolean) ? 'Nothing matches' : 'No graph yet'}</strong>
            <span>{Object.values(filters).some(Boolean) ? 'Clear the search to explore again.' : 'Things and links appear here as memories mention them.'}</span></div>
        )}
        {pending && <p role="status" className="ui-muted ui-small">Loading one graph page…</p>}
        {page.more && !pending && (
          <button type="button" className="st-btn sm" disabled={graph.capped || graph.entities.length >= NODE_LIMIT || graph.edges.length >= 600}
            onClick={() => void load(page.root, page.cursor)}>Continue graph page</button>
        )}
        {(graph.capped || graph.entities.length >= NODE_LIMIT) && (
          <p className="ui-faint ui-small">Showing the first {NODE_LIMIT}. Start from a thing to explore its neighbourhood.</p>
        )}
      </div>
      {list && !denied && (
        <div className="ui-graph-list ui-page" aria-label="Accessible graph list">
          <section className="st-card">
            <table className="st-table">
              <caption className="sr-only">Entities</caption>
              <thead><tr><th scope="col">Entity</th><th scope="col">Kind</th><th scope="col">Memories</th><th scope="col">Links</th></tr></thead>
              <tbody>
                {graph.entities.map((e) => (
                  <tr key={e.id}>
                    <th scope="row"><button type="button" className="st-link" data-entity-id={e.id} aria-pressed={selected === e.id} onClick={() => { choose(e.id); setList(false); view.current.list = false }}>{e.canonical_name}</button></th>
                    <td>{e.kind}</td><td>{e.item_count}</td><td>{graph.edges.filter((x) => x.source_entity_id === e.id || x.target_entity_id === e.id).length}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </section>
          <section className="st-card">
            <table className="st-table">
              <caption className="sr-only">Stored relationships</caption>
              <thead><tr><th scope="col">From</th><th scope="col">Link</th><th scope="col">To</th><th scope="col">Confidence</th></tr></thead>
              <tbody>
                {graph.edges.map((e) => (
                  <tr key={e.id}>
                    <th scope="row">{byId.get(e.source_entity_id)?.canonical_name}</th>
                    <td><button type="button" className="st-link" data-edge-id={e.id} onClick={() => openEdge(e.id)}>{e.relation_kind.replaceAll('_', ' ')}</button></td>
                    <td>{byId.get(e.target_entity_id)?.canonical_name}</td><td>{e.confidence}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </section>
        </div>
      )}
      {(entity || edgeRow) && (
        <div className={`ui-graph-panel ui-graph-inspector ui-fade${list ? ' in-list' : ''}`}>
          {entity && !edgeRow && (
            <div id="memory-entity-actions" tabIndex={-1}>
              <Inspector
                key={selected}
                entity={entity}
                client={client}
                caps={caps}
                openItem={openItem}
                refresh={refreshed}
                links={entityLinks}
                series={kindSeries(entity.kind, kinds)}
                pick={choose}
                close={closeInspector}
                ask={supports(caps, 'POST', '/recall-preview') ? () => { setIntent({ ask: entity.canonical_name }); navigate('recall') } : undefined}
                merged={(id) => {
                  choose(id)
                  void load(id, undefined, true)
                }}
              />
              <div className="ui-inline ui-inspector-actions">
                <button type="button" className="st-btn sm" disabled={pending || graph.entities.length >= NODE_LIMIT || !supports(caps, 'GET', '/graph/neighborhood')} onClick={() => void load(selected)}>
                  Expand neighbors
                </button>
                <button type="button" className="st-btn sm" disabled={pending || !supports(caps, 'GET', '/graph/neighborhood')} onClick={() => void load(selected, undefined, true)}>
                  Start neighborhood here
                </button>
              </div>
            </div>
          )}
          {edgeRow && (
            <aside id="memory-edge-inspector" tabIndex={-1} aria-label="Relationship inspector" className="ui-inspector">
              <div className="ui-inspector-head">
                <div className="ui-item-main">
                  <span className="ui-kicker">Link</span>
                  <h3>{byId.get(edgeRow.source_entity_id)?.canonical_name} <span className="ui-accent">{edgeRow.relation_kind.replaceAll('_', ' ')}</span> {byId.get(edgeRow.target_entity_id)?.canonical_name}</h3>
                  <span className="ui-muted ui-small">{edgeRow.confidence} · from {edgeRow.valid_from}{edgeRow.valid_until ? ` to ${edgeRow.valid_until}` : ''}</span>
                </div>
              </div>
              {edgeRow.provenance?.quote && <blockquote className="ui-well">{edgeRow.provenance.quote}</blockquote>}
              {edgeRow.provenance?.association === 'co_mentioned' && (
                <p className="ui-muted ui-small">These two appear in the same source. That does not mean one causes the other.</p>
              )}
              <div className="ui-inline">
                {edgeRow.evidence_memory_item_id ? (
                  <button type="button" className="st-btn sm primary" data-memory-id={edgeRow.evidence_memory_item_id} onClick={() => openItem(edgeRow.evidence_memory_item_id!)}>
                    Open relationship evidence and source
                  </button>
                ) : <p className="ui-muted ui-small">No memory is recorded as evidence.</p>}
                <button type="button" className="st-btn sm ghost" onClick={closeInspector}>Close relationship inspector</button>
              </div>
              {edgeRow.evidence_memory_candidate_id && <p className="ui-faint ui-small">From candidate {edgeRow.evidence_memory_candidate_id}, which is reviewed separately.</p>}
            </aside>
          )}
        </div>
      )}
    </div>
  )
}

export type { Entity }
function Clusters({
  client,
  caps,
  select,
  filters,
}: Pick<PanelProps, 'client' | 'caps'> & { select: (id: string) => void; filters: GraphFilters }) {
  const [cursor, setCursor] = useState('')
  const result = useResource(cursor, async (signal) => {
    if (!supports(caps, 'GET', '/graph/clusters')) throw new MemoryError('coverage_incomplete')
    const query = new URLSearchParams({ limit: '24', top_member_limit: '6' })
    for (const [key, value] of Object.entries(filters)) if (value) query.set(key, value)
    if (cursor) query.set('cursor', cursor)
    const data = (await client.request<ClusterPage>(`/graph/clusters?${query}`, signal)).data
    if (
      !Array.isArray(data?.clusters) ||
      data.clusters.length > 24 ||
      !data.page ||
      data.clusters.some((c) => !Array.isArray(c.top_members) || c.top_members.length > 6)
    )
      throw new MemoryError('upstream_invalid_response')
    return data
  })
  return (
    <aside className="ui-clusters" aria-label="Clusters across the project">
      <h3 className="ui-kicker">Across the whole project</h3>
      {result.loading && <p className="ui-muted ui-small">Loading clusters…</p>}
      {result.error !== undefined && <Failure error={result.error} retry={result.refresh} />}
      {result.data?.clusters.map((c) => (
        <div key={`${c.scope_type}:${c.scope_id}:${c.kind}`} className="ui-cluster">
          <p className="ui-small"><b>{c.kind}</b> · {c.entity_count}{c.count_scope === 'loaded_page' ? ' on this page' : ''}</p>
          {c.top_members.map((e) => (
            <button type="button" className="ui-chip" key={e.id} onClick={() => select(e.id)}>
              {e.canonical_name}
            </button>
          ))}
        </div>
      ))}
      {result.data?.page.has_more && (
        <button type="button" className="st-btn sm" onClick={() => setCursor(result.data!.page.next_cursor!)}>Next clusters</button>
      )}
    </aside>
  )
}
