import { useEffect, useMemo, useRef, useState, useSyncExternalStore, type ReactNode } from 'react'
import { createPortal } from 'react-dom'
import { MemoryClient, MemoryError, extension, supports } from './client'
import {
  destinations,
  memoryHash,
  memoryLocation,
  siteHref,
  type Destination,
  type Location,
  type ReturnState,
} from './navigation'
import { Failure, useResource } from './resource'
import { Library } from './library/Library'
import { ItemDetail } from './library/ItemDetail'
import { Overview } from './overview/Overview'
import { Privacy } from './privacy/Privacy'
import { initialFilters, type Binding, type Capabilities } from './types'
import { panels } from './registry'
import { useMemoryIndicators } from './entry'
import { Tabs } from '../ui/parts'
import { PageHeader } from '../kit'
import { LibraryIcon } from '../icons'
import './memory.css'
import './site.css'

const subscribe = (listener: () => void) => {
  window.addEventListener('hashchange', listener)
  return () => window.removeEventListener('hashchange', listener)
}
/** Go to a memory location. The address is the one source of truth, so Back and a pasted link both work. */
export function openLocation(next: Location, replace = false) {
  window.history[replace ? 'replaceState' : 'pushState'](null, '', memoryHash(next))
  window.dispatchEvent(new Event('hashchange'))
}
const scopeLabel = (binding: Binding) =>
  binding.scope.scope_type === 'project' ? binding.scope.upstream_project_id : 'Your own memory (every project)'

/**
 * The memory screens as pages of this site (moved from the ADE's Memory
 * window, example-project apps/web/src/memory/MemoryWindow.tsx at 5725c08e1).
 * The window frame, its Close button and its row of page buttons are gone:
 * the site's menu picks the page. Requests run for the signed-in owner, so
 * there is no token here and no account to choose.
 */
export function MemoryPages({
  sessionId,
  project,
  embedded = false,
  models = true,
}: {
  /** The agent session the ADE opened Memory from, when embedded. */
  sessionId?: string
  /** The project the embedding window asks for; the owner can still pick another. */
  project?: string
  /** Embedded detail dismissal also listens on the document, wherever focus is. */
  embedded?: boolean
  /** Whether this sign-in may see the account's models (Home shows their state). */
  models?: boolean
}) {
  const indicators = useMemoryIndicators()
  const client = useMemo(() => new MemoryClient(), [])
  const bindings = useResource('bindings', (signal) => client.bindings(signal))
  const hash = useSyncExternalStore(subscribe, () => window.location.hash, () => '')
  const location = useMemo<Location>(() => memoryLocation(hash) ?? { page: 'overview' }, [hash])
  const navigate = (next: Location, replace = false) => {
    if (next.binding !== location.binding) indicators?.clear()
    openLocation(next, replace)
  }
  const binding = bindings.data?.find((b) => b.scope.binding_id === location.binding)
  // Without a choice in the address: the embedding window's project, else the owner's own memory.
  const fallback =
    bindings.data?.find((b) => b.scope.binding_id === project) ??
    bindings.data?.find((b) => b.scope.scope_type === 'global_user') ??
    bindings.data?.[0]
  // Only while the address is a memory screen: on the way to a settings page
  // these pages are about to go, and must not pull the address back.
  const here = hash.startsWith('#/memory')
  const chosen = here && !location.binding && fallback ? fallback.scope.binding_id : undefined
  useEffect(() => {
    // The browser may navigate after render, before this passive effect runs.
    // Only enrich the address we rendered; never undo a newer owner choice.
    if (chosen && window.location.hash === hash) openLocation({ ...location, binding: chosen }, true)
  }, [chosen, location, hash])
  const asked = useRef(project)
  useEffect(() => {
    // The embedding window changed its project while the pages were open.
    if (here && window.location.hash === hash && project && project !== asked.current && bindings.data?.some((b) => b.scope.binding_id === project))
      openLocation({ page: location.page, binding: project })
    asked.current = project
  }, [here, hash, project, bindings.data, location.page])
  const escape = (event: { key: string; defaultPrevented: boolean; preventDefault: () => void }) => {
    if (event.key !== 'Escape' || event.defaultPrevented) return
    if (embedded && document.querySelector('[role="dialog"], [role="menu"], dialog[open]')) return
    if (location.item) {
      const id = location.item
      event.preventDefault()
      navigate({ ...location, item: undefined })
      requestAnimationFrame(() =>
        [...document.querySelectorAll<HTMLElement>(`[data-memory-id="${CSS.escape(id)}"]`)]
          .find((el) => el.getClientRects().length)
          ?.focus(),
      )
    } else if (location.record) {
      const id = location.record
      event.preventDefault()
      navigate({ ...location, record: undefined })
      requestAnimationFrame(() =>
        document.querySelector<HTMLElement>(`[data-operational-id="${CSS.escape(id)}"]`)?.focus(),
      )
    }
  }
  const escapeHandler = useRef(escape)
  escapeHandler.current = escape
  useEffect(() => {
    if (!embedded) return
    const handle = (event: KeyboardEvent) => escapeHandler.current(event)
    document.addEventListener('keydown', handle)
    return () => document.removeEventListener('keydown', handle)
  }, [embedded])
  return (
    <div className="memory-window memory-page memory-base" onKeyDown={embedded ? undefined : escape}>
      <ProjectSwitcher>
        <label className="ui-project">
          <span className="ui-project-dot" aria-hidden="true">{initials(binding)}</span>
          <span className="ui-project-words">
            <span className="ui-project-label">Project</span>
            <select
              aria-label="Project"
              value={binding?.scope.binding_id ?? ''}
              onChange={(e) => navigate({ page: location.page, binding: e.target.value || undefined })}
            >
              <option value="" disabled>
                Choose whose memory to show
              </option>
              {bindings.data?.map((b) => (
                <option key={b.scope.binding_id} value={b.scope.binding_id}>
                  {scopeLabel(b)}
                </option>
              ))}
            </select>
          </span>
        </label>
      </ProjectSwitcher>
      {bindings.loading && <p role="status">Loading your memory…</p>}
      {bindings.error !== undefined && <Failure error={bindings.error} retry={bindings.refresh} />}
      {bindings.data?.length === 0 && (
        <p>
          This account has no memory yet. It appears here after an agent connected to this service saves or
          recalls something.
        </p>
      )}
      {location.binding && !binding && bindings.data && bindings.data.length > 0 && (
        <p>The linked project is not available to this account. Choose one above.</p>
      )}
      {binding && (
        <ScopedMemory
          key={`${binding.scope.binding_id}:${binding.scope.binding_revision}:${binding.scope.grant_revision}`}
          binding={binding}
          location={location}
          sessionId={sessionId}
          navigate={navigate}
          models={models}
        />
      )}
    </div>
  )
}

const initials = (binding?: Binding) => {
  if (!binding) return '·'
  if (binding.scope.scope_type !== 'project') return 'ME'
  const words = binding.scope.upstream_project_id.split(/[^A-Za-z0-9]+/).filter(Boolean)
  return (words.length > 1 ? words[0][0] + words[1][0] : words[0]?.slice(0, 2) ?? '?').toUpperCase()
}

/** The project picker lives at the top of the menu when the site's frame has a place for it. */
function ProjectSwitcher({ children }: { children: ReactNode }) {
  const [slot, setSlot] = useState<HTMLElement | null>(null)
  useEffect(() => setSlot(document.getElementById('memory-project-slot')), [])
  return slot ? createPortal(children, slot) : <div className="memory-context">{children}</div>
}

/** Library, Pointers and How-tos are one page with three tabs; each keeps its own address. */
export function LibraryTabs({ page, go }: { page: 'library' | 'pointers' | 'procedures'; go: (page: Destination) => void }) {
  return (
    <Tabs label="Library" value={page} onChange={go}
      tabs={[{ id: 'library', label: 'Memories' }, { id: 'pointers', label: 'Pointers' }, { id: 'procedures', label: 'How-tos' }]} />
  )
}

const standing = (caps: Capabilities) =>
  JSON.stringify([
    caps.scope.binding_id,
    caps.scope.tenant_id,
    caps.scope.binding_revision,
    caps.scope.grant_revision,
    caps.scope.read_only,
    caps.fence,
    [...caps.operations].sort(),
  ])
/** How long before a capability answer lapses the page asks for the next one. */
const RENEW_LEAD_MS = 10_000

function ScopedMemory({
  binding,
  location,
  sessionId,
  navigate,
  models,
}: {
  binding: Binding
  location: Location
  sessionId?: string
  navigate: (l: Location, replace?: boolean) => void
  models: boolean
}) {
  const invalidated = useRef<() => void>(() => {})
  const client = useMemo(
    () => new MemoryClient(binding.scope.binding_id, () => invalidated.current()),
    [binding.scope.binding_id],
  )
  const check = async (signal: AbortSignal) => {
    const value = await client.capabilities(signal)
    if (
      value.scope.binding_id !== binding.scope.binding_id ||
      value.scope.tenant_id !== binding.scope.tenant_id
    )
      throw new MemoryError('scope_changed', 409)
    return value
  }
  const first = useResource('capabilities', check)
  // The service's answer is good for half a minute. In the ADE's window the
  // screen cleared itself when that ran out. A page of this site stays open
  // for long work, so it asks again shortly before; the screen keeps what it
  // shows only while the new answer grants exactly the same standing.
  const [renewed, setRenewed] = useState<{ from: Capabilities; value: Capabilities }>()
  const caps = first.data && renewed?.from === first.data ? renewed.value : first.data
  const [filters, setFilters] = useState(initialFilters)
  const [contentRevision, setContentRevision] = useState(0)
  const indicators = useMemoryIndicators()
  const monitor = indicators?.monitor
  useEffect(() => {
    if (caps) monitor?.({
      binding: binding.scope.binding_id,
      tenant: binding.scope.tenant_id,
      expires: binding.expires_at,
    })
  }, [monitor, binding, caps])
  const [extensionReturn, setExtensionReturn] = useState<ReturnState>()
  const [returnLocation, setReturnLocation] = useState<Location>()
  const [expired, setExpired] = useState(false)
  const checker = useRef(check)
  checker.current = check
  useEffect(() => {
    const origin = first.data
    if (!origin || !caps?.expires_at) return
    const controller = new AbortController()
    const lapse = Math.min(binding.expires_at, caps.expires_at) * 1000
    const renew = setTimeout(
      () =>
        void checker.current(controller.signal).then(
          (next) => {
            if (controller.signal.aborted) return
            if (standing(next) === standing(caps)) setRenewed({ from: origin, value: next })
            else setExpired(true)
          },
          () => {
            if (!controller.signal.aborted) setExpired(true)
          },
        ),
      Math.max(1000, lapse - Date.now() - RENEW_LEAD_MS),
    )
    const stop = setTimeout(() => setExpired(true), Math.max(0, lapse - Date.now()))
    return () => {
      clearTimeout(renew)
      clearTimeout(stop)
      controller.abort()
    }
  }, [binding.expires_at, caps, first.data])
  const refresh = () => {
    indicators?.clear()
    setExpired(false)
    setRenewed(undefined)
    first.refresh()
  }
  invalidated.current = () => {
    indicators?.clear()
    setExpired(true)
  }
  /** `setup` and `settings` were ADE screens; the site's own pages replaced them. */
  const go = (page: Destination) => {
    if (page === 'setup' || page === 'settings') window.location.hash = siteHref(page)
    else navigate({ page, binding: binding.scope.binding_id })
  }
  const openItem = (id: string, returnState?: ReturnState) => {
    if (returnState) setExtensionReturn(returnState)
    if (!location.item) setReturnLocation(returnState?.location ?? location)
    navigate({ ...location, item: id })
  }
  const Extension = panels[location.page]
  // The Library keeps its list beside an open memory; elsewhere the memory takes the page.
  const split = location.page === 'library' && Boolean(location.item)
  if (expired)
    return (
      <>
        <p>Your access to this memory changed or could not be confirmed. What was on screen was cleared.</p>
        <Failure error={new MemoryError('scope_changed', 403)} retry={refresh} />
      </>
    )
  return (
    <>
      {first.loading && <p role="status">Checking what this account may do…</p>}
      {first.error !== undefined && <Failure error={first.error} retry={refresh} />}
      {caps && (
        <>
          {sessionId && (
            <SessionInspector
              client={client}
              caps={caps}
              sessionId={sessionId}
              bindingExpires={binding.expires_at}
            />
          )}
          <div className={split ? 'ui-grid ui-split' : undefined}>
          <div hidden={Boolean(location.item) && !split}>
            {location.page === 'overview' && (
              <Overview client={client} caps={caps} navigate={go} invalidate={refresh} models={models} binding={binding} />
            )}
            {location.page === 'library' && (
              <>
                <Library
                  tabs={<LibraryTabs page="library" go={go} />}
                  selected={location.item}
                  revision={contentRevision}
                  client={client}
                  caps={caps}
                  filters={filters}
                  setFilters={setFilters}
                  open={openItem}
                />
              </>
            )}
            {location.page === 'privacy' && (
              <Privacy
                client={client}
                caps={caps}
                sessionId={sessionId}
                invalidate={refresh}
                settings={() => go('clients')}
              />
            )}
            {(location.page === 'pointers' || location.page === 'procedures') && (
              <div className="ui-page ui-page-head">
                <PageHeader icon={<LibraryIcon />} tone="work" title="Library">
                  {location.page === 'pointers' ? 'Pointers: where things live in the code.' : 'How-tos: steps agents follow, and how their runs went.'}
                </PageHeader>
                <LibraryTabs page={location.page} go={go} />
              </div>
            )}
            {Extension ? (
              <Extension
                record={location.record}
                selectRecord={(id) => navigate({ ...location, record: id, item: undefined })}
                returnState={extensionReturn?.location.page === location.page ? extensionReturn : undefined}
                client={client}
                caps={caps}
                openItem={openItem}
                navigate={go}
              />
            ) : (
              !['overview', 'library', 'privacy'].includes(location.page) && (
                <section>
                  <h2>{destinations.find(([id]) => id === location.page)?.[1]}</h2>
                  <p>This page is not available in this version. Your memory and settings are unchanged.</p>
                </section>
              )
            )}
          </div>
          {location.item && (
            <ItemDetail
              key={location.item}
              id={location.item}
              client={client}
              caps={caps}
              historical={location.page === 'library' && Boolean(filters.as_of)}
              open={openItem}
              back={() => {
                const id = location.item
                navigate(returnLocation ?? { ...location, item: undefined })
                requestAnimationFrame(() =>
                  [...document.querySelectorAll<HTMLElement>(`[data-memory-id="${CSS.escape(id ?? '')}"]`)]
                    .find((el) => el.getClientRects().length)
                    ?.focus(),
                )
              }}
              saved={() => setContentRevision((n) => n + 1)}
              yourData={() => go('data')}
              invalidate={refresh}
            />
          )}
          </div>
        </>
      )}
    </>
  )
}
function SessionInspector({
  client,
  caps,
  sessionId,
  bindingExpires,
}: {
  client: MemoryClient
  caps: Capabilities
  sessionId: string
  bindingExpires: number
}) {
  const report = useMemoryIndicators()?.report
  const session = useResource(sessionId, async (signal) => {
    const [policy, injections] = await Promise.all([
      extension(caps, 'GET', '/controls/policy') ? client.policy('session', sessionId, signal) : undefined,
      supports(caps, 'GET', '/injections')
        ? client.request<{ items?: { injected_at: string }[]; injections?: { injected_at: string }[] }>(
            `/injections?session_id=${encodeURIComponent(sessionId)}&limit=1`,
            signal,
          )
        : undefined,
    ])
    return {
      policy: policy?.session_id === sessionId && policy.level === 'session' ? policy : undefined,
      injections: injections?.data.items ?? injections?.data.injections,
    }
  })
  useEffect(() => {
    const policy = session.data?.policy
    report?.(
      sessionId,
      policy && caps.expires_at
        ? {
            mode: policy.effective.mode,
            scope: caps.scope.upstream_project_id,
            application: caps.coverage_complete ? policy.application : 'pending',
            paused: policy.effective.paused,
            expiresAt: Math.min(caps.expires_at, bindingExpires) * 1000,
          }
        : undefined,
    )
  }, [report, sessionId, session.data, caps, bindingExpires])
  return (
    <aside>
      <h2>Session memory inspector</h2>
      {session.loading && <p role="status">Checking session scope and mode…</p>}
      {session.data?.policy ? (
        <p>
          Verified session policy: {session.data.policy.effective.mode} · {session.data.policy.application}
          {session.data.policy.effective.paused ? ' · paused' : ''}. Project: {caps.scope.upstream_project_id}
        </p>
      ) : (
        <p>Session scope/mode unavailable. The selected project alone does not prove a session binding.</p>
      )}
      <p>Last injection: {session.data?.injections?.[0]?.injected_at ?? 'unavailable'}</p>
      {session.error !== undefined && <Failure error={session.error} retry={session.refresh} />}
    </aside>
  )
}
