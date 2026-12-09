/**
 * Ctrl K: one box for pages, actions, memories and graph entities. Pages and
 * actions are ranked here; memories and entities come from the service for
 * the project on screen, and only when the service answers.
 */
import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { MemoryClient } from '../memory/client'
import { graphPage } from '../memory/graph/client'
import { memoryHash, memoryLocation } from '../memory/navigation'
import { initialFilters } from '../memory/types'
import { KindTile } from './parts'
import { setIntent } from './intent'

export interface Command {
  id: string
  group: 'Pages' | 'Do' | 'Memories' | 'In the graph'
  title: string
  hint?: string
  keywords?: string
  /** Found by the service (by meaning), so it stays even when the words differ. */
  found?: boolean
  icon?: ReactNode
  run: () => void
}

/**
 * Score a command for a query: every word must appear; a title that starts
 * with the query wins, then a word start, then anywhere, then keywords only.
 * Returns -1 when it does not match.
 */
export function score(command: Pick<Command, 'title' | 'keywords'>, query: string): number {
  const q = query.trim().toLowerCase()
  if (!q) return 1
  const title = command.title.toLowerCase()
  const words = q.split(/\s+/)
  const hay = `${title} ${(command.keywords ?? '').toLowerCase()}`
  if (!words.every((w) => hay.includes(w))) return -1
  if (title.startsWith(q)) return 100 - title.length / 100
  if (title.split(/[^a-z0-9]+/).some((w) => w.startsWith(words[0]))) return 60 - title.length / 100
  if (title.includes(q)) return 40
  return 10
}

export function rank(commands: readonly Command[], query: string, limit = 7): Command[] {
  const groups = new Map<string, { c: Command; s: number }[]>()
  for (const c of commands) {
    const s = c.found ? Math.max(score(c, query), 5) : score(c, query)
    if (s < 0) continue
    groups.set(c.group, [...(groups.get(c.group) ?? []), { c, s }])
  }
  // The group holding the closest match comes first, so a page's own name and Enter opens that page;
  // otherwise memories, then the graph, pages and actions.
  const order: Command['group'][] = ['Memories', 'In the graph', 'Pages', 'Do']
  const best = (g: Command['group']) => Math.max(...(groups.get(g) ?? []).map((x) => x.s), -1)
  const ranked = [...order].sort((a, b) => best(b) - best(a) || order.indexOf(a) - order.indexOf(b))
  return ranked.flatMap((g) => (groups.get(g) ?? []).sort((a, b) => b.s - a.s).slice(0, limit).map((x) => x.c))
}

export function CommandBox({ open, onClose, pages }: { open: boolean; onClose: () => void; pages: Command[] }) {
  const [query, setQuery] = useState('')
  const [active, setActive] = useState(0)
  const [found, setFound] = useState<Command[]>([])
  const input = useRef<HTMLInputElement>(null)
  const returnFocus = useRef<HTMLElement | null>(null)
  const binding = memoryLocation(window.location.hash)?.binding

  useEffect(() => {
    if (!open) return
    returnFocus.current = document.activeElement as HTMLElement | null
    setQuery('')
    setActive(0)
    // Escape closes the box even before its field has focus (a quick Ctrl K, Escape).
    const escape = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.defaultPrevented) return
      event.preventDefault()
      onClose()
    }
    window.addEventListener('keydown', escape)
    return () => {
      window.removeEventListener('keydown', escape)
      returnFocus.current?.focus?.()
    }
  }, [open]) // eslint-disable-line react-hooks/exhaustive-deps

  // Memories and entities for the project on screen, after a short pause in typing.
  useEffect(() => {
    if (!open || !binding || query.trim().length < 2) {
      setFound([])
      return
    }
    const controller = new AbortController()
    const timer = window.setTimeout(async () => {
      const client = new MemoryClient(binding)
      const go = (hash: string) => () => { window.location.hash = hash }
      const [items, graph] = await Promise.allSettled([
        client.list({ ...initialFilters, query: query.trim() }, undefined, 0, controller.signal),
        graphPage(client, { search: query.trim(), kind: '', workspace_id: '' }, controller.signal),
      ])
      if (controller.signal.aborted) return
      const next: Command[] = []
      if (items.status === 'fulfilled')
        for (const item of items.value.items.slice(0, 5))
          next.push({ id: `m:${item.id}`, group: 'Memories', found: true, title: item.title, hint: item.summary, icon: <KindTile kind={item.kind} />,
            run: go(memoryHash({ page: 'library', binding, item: item.id })) })
      if (graph.status === 'fulfilled')
        for (const entity of graph.value.entities.slice(0, 4))
          next.push({ id: `e:${entity.id}`, group: 'In the graph', found: true, title: entity.canonical_name, hint: `${entity.kind} · ${entity.item_count} memories`,
            run: () => { setIntent({ focusEntity: entity.id }); window.location.hash = memoryHash({ page: 'graph', binding }) } })
      setFound(next)
    }, 180)
    return () => { window.clearTimeout(timer); controller.abort() }
  }, [open, binding, query])

  const actions = useMemo<Command[]>(() => {
    const q = query.trim()
    const list: Command[] = []
    if (binding && q) list.push({ id: 'ask', group: 'Do', title: `Ask memory: “${q}”`, hint: 'See what an agent would get back', keywords: q,
      run: () => { setIntent({ ask: q }); window.location.hash = memoryHash({ page: 'recall', binding }) } })
    if (binding) list.push({ id: 'remember', group: 'Do', title: q ? `Remember a fact: “${q}”` : 'Remember a fact…', keywords: `${q} remember save note fact`,
      run: () => { setIntent({ remember: q }); window.location.hash = memoryHash({ page: 'overview', binding }) } })
    return list
  }, [binding, query])

  const results = useMemo(() => rank([...found, ...pages, ...actions], query), [found, pages, actions, query])
  useEffect(() => setActive(0), [query])
  if (!open) return null
  const choose = (c?: Command) => {
    if (!c) return
    onClose()
    c.run()
  }
  const key = (e: React.KeyboardEvent) => {
    if (e.key === 'ArrowDown') { e.preventDefault(); setActive((a) => Math.min(results.length - 1, a + 1)) }
    else if (e.key === 'ArrowUp') { e.preventDefault(); setActive((a) => Math.max(0, a - 1)) }
    else if (e.key === 'Enter') { e.preventDefault(); choose(results[active]) }
    else if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); onClose() }
  }
  let group = ''
  return (
    <div className="ui-command-back" onMouseDown={(e) => { if (e.target === e.currentTarget) onClose() }}>
      <div className="ui-command" role="dialog" aria-modal="true" aria-label="Search and jump">
        <div className="ui-command-input">
          <svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" strokeWidth="1.9" aria-hidden="true"><circle cx="10.5" cy="10.5" r="6" /><path d="M15 15l5 5" /></svg>
          {/* Focused as it appears, so letters typed right after Ctrl K are not lost. */}
          <input ref={input} autoFocus value={query} onChange={(e) => setQuery(e.target.value)} onKeyDown={key} placeholder="Search memories, the graph, pages and actions"
            role="combobox" aria-expanded="true" aria-controls="ui-command-list" aria-activedescendant={results[active] ? `cmd-${results[active].id}` : undefined} aria-label="Search and jump" />
          <kbd className="ui-kbd">Esc</kbd>
        </div>
        <div id="ui-command-list" role="listbox" aria-label="Results" className="ui-command-list">
          {results.length === 0 && <p className="ui-command-empty">Nothing matches “{query}”.</p>}
          {results.map((c, i) => {
            const head = c.group !== group ? (group = c.group) : null
            return (
              <div key={c.id}>
                {head && <div className="ui-kicker ui-command-group">{head}</div>}
                <div id={`cmd-${c.id}`} role="option" aria-selected={i === active} className={`ui-command-item${i === active ? ' on' : ''}`}
                  onMouseMove={() => setActive(i)} onClick={() => choose(c)}>
                  {c.icon ?? <span className="ui-kind" style={{ width: 26, height: 26, color: 'var(--text-muted)' }} />}
                  <span className="ui-item-main"><span className="ui-item-title">{c.title}</span>{c.hint && <span className="ui-item-sub">{c.hint}</span>}</span>
                  {i === active && <kbd className="ui-kbd">Enter</kbd>}
                </div>
              </div>
            )
          })}
        </div>
        <div className="ui-command-foot"><span><kbd className="ui-kbd">↑↓</kbd> move</span><span><kbd className="ui-kbd">Enter</kbd> open</span><span><kbd className="ui-kbd">Esc</kbd> close</span></div>
      </div>
    </div>
  )
}
