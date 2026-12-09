import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { ApiError, type SettingsApi } from './api/client'
import type { InstallCheck, Session } from './api/types'
import { AppProvider, useApp, type AppServices } from './app-context'
import { embedLocation, isEmbedPath, isFramed, useEmbed, type Embed } from './embed'
import {
  AccountsIcon, AgentsIcon, BrandMark, DataIcon, GraphIcon, HealthIcon, HistoryIcon, HomeIcon, LibraryIcon, ModelsIcon, SearchIcon,
  PrivacyIcon, QualityIcon, RecallIcon, ReviewIcon, SignOutIcon, SparkIcon, StorageIcon, UsageIcon, CheckIcon,
} from './icons'
import { LoadError, Loading, Notice, Segmented } from './kit'
import { onSignedOut } from './memory/client'
import { MemoryBoundary, MemoryEntryProvider, type Indicator } from './memory/entry'
import { MemoryPages } from './memory/MemoryPages'
import { destinations, memoryHash, memoryLocation, type Screen } from './memory/navigation'
import { AccountsPage } from './pages/Accounts'
import { SetupPage, SignInPage } from './pages/Gate'
import { HistoryPage } from './pages/History'
import { ModelsPage } from './pages/Models'
import { UsagePage } from './pages/Usage'
import { Guide, NotReadyPage, guideOpen } from './setup/Guide'
import { pageHref, useHash, useRoute, type PageId } from './router'
import { useThemeMode, type ThemeMode } from './theme'
import { useBadges } from './ui/badges'
import { CommandBox, type Command } from './ui/command'
import { ToastHost } from './ui/parts'
import { errorWords } from './words'

type SettingsPage = Exclude<PageId, 'memory'>
type Entry = { label: string; icon: ReactNode; badge?: 'review' | 'health' } & ({ page: SettingsPage } | { screen: Screen; record?: string; also?: Screen[] })

/**
 * The menu's groups, in order (plan: docs/plans/memory-ui-redesign.md, "What
 * moved where"). A settings page is one more entry here and in `router.ts`; a
 * memory screen is one here and in `memory/navigation.ts`. Screens that moved
 * into another page (`also`) keep their own addresses and light up their new
 * home: Pointers and Procedures are Library tabs, Context is Ask memory's
 * Session start. Quality is the Health screen's quality view.
 */
const NAV: { label?: string; models?: boolean; entries: Entry[] }[] = [
  { entries: [{ screen: 'overview', label: 'Home', icon: <HomeIcon /> }] },
  {
    label: 'Memory', entries: [
      { screen: 'library', label: 'Library', icon: <LibraryIcon />, also: ['pointers', 'procedures'] },
      { screen: 'review', label: 'Review', icon: <ReviewIcon />, badge: 'review' },
      { screen: 'standing', label: 'Standing instructions', icon: <SparkIcon /> },
      { screen: 'graph', label: 'Graph', icon: <GraphIcon /> },
      { screen: 'recall', label: 'Ask memory', icon: <RecallIcon />, also: ['context'] },
    ],
  },
  {
    label: 'Health', entries: [
      { screen: 'health', label: 'Health', icon: <HealthIcon />, badge: 'health' },
      { screen: 'health', record: 'quality', label: 'Quality', icon: <QualityIcon /> },
    ],
  },
  {
    label: 'Models', models: true, entries: [
      { page: 'models', label: 'Models', icon: <ModelsIcon /> },
      { page: 'accounts', label: 'Accounts', icon: <AccountsIcon /> },
      { page: 'usage', label: 'Usage', icon: <UsageIcon /> },
      { page: 'history', label: 'History', icon: <HistoryIcon /> },
    ],
  },
  {
    label: 'Settings', entries: [
      { screen: 'clients', label: 'Connected agents', icon: <AgentsIcon /> },
      { screen: 'privacy', label: 'Capture & privacy', icon: <PrivacyIcon /> },
      { screen: 'backups', label: 'Storage & recovery', icon: <StorageIcon /> },
      { screen: 'data', label: 'Your data', icon: <DataIcon /> },
    ],
  },
]
/** Every page the ADE may ask for, as the embed contract names them. */
const EMBED_PAGES = [...destinations.map(([id]) => `memory/${id}`), 'overview', 'accounts', 'models', 'usage', 'history']

const THEME_OPTIONS: { value: ThemeMode; label: string }[] = [
  { value: 'system', label: 'Auto' }, { value: 'light', label: 'Light' }, { value: 'dark', label: 'Dark' },
]

type Gate = { status: 'loading' } | { status: 'error'; error: unknown } | { status: 'ready'; session: Session; note?: string; guide?: boolean }
  /** A new install that cannot take its first password yet (EX-39). */
  | { status: 'not_ready'; check: InstallCheck }

export function App({ api, pollMs = 1500, now = Date.now, embedded = isEmbedPath() }: {
  api: SettingsApi; pollMs?: number; now?: () => number
  /** Served from the address the ADE frames (`embed/`): signed in by the ADE's ticket, never by a password. */
  embedded?: boolean
}) {
  return embedded ? <EmbeddedApp api={api} pollMs={pollMs} now={now} /> : <OwnerApp api={api} pollMs={pollMs} now={now} />
}

function OwnerApp({ api, pollMs, now }: { api: SettingsApi; pollMs: number; now: () => number }) {
  const [gate, setGate] = useState<Gate>({ status: 'loading' })
  const theme = useThemeMode()
  const themeSwitch = <Segmented small label="Theme" value={theme.mode} options={THEME_OPTIONS} onChange={theme.choose} />

  const [checking, setChecking] = useState(false)
  const check = useCallback(() => {
    setChecking(true)
    setGate(gate => gate.status === 'not_ready' ? gate : { status: 'loading' })
    const ask = async (): Promise<Gate> => {
      let session: Session | undefined
      let failure: unknown
      try { session = await api.session() } catch (error) { failure = error }
      if (!session || session.state === 'setup_required') {
        // A new install may not be ready for a password yet: say what is missing instead of only failing.
        const install = await api.installCheck().catch(() => undefined)
        if (install && (install.database !== 'ready' || !install.account)) return { status: 'not_ready', check: install }
        if (session) return { status: 'ready', session, guide: install?.guide ?? false }
      }
      return session ? { status: 'ready', session } : { status: 'error', error: failure }
    }
    ask().then(setGate).finally(() => setChecking(false))
  }, [api])
  useEffect(check, [check])

  // A request still in flight when the owner signs out answers 401 afterwards: keep the sign-in page and its note.
  const signedOut = useCallback(() => {
    setGate(gate => gate.status === 'ready' && gate.session.state === 'signed_out' ? gate
      : { status: 'ready', session: { state: 'signed_out' }, note: 'You were signed out. Sign in again to continue.' })
  }, [])
  const services = useMemo<AppServices>(() => ({ api, pollMs, now, signedOut }), [api, pollMs, now, signedOut])
  const enter = (session: Session) => setGate({ status: 'ready', session })
  const signOut = async () => {
    try { await api.signOut() } catch { /* The session is dropped here either way; the service's own expiry covers the rest. */ }
    setGate({ status: 'ready', session: { state: 'signed_out' }, note: 'You signed out.' })
  }

  const foot = themeSwitch
  if (gate.status === 'not_ready') return <NotReadyPage check={gate.check} onRetry={check} busy={checking} foot={foot} />
  if (gate.status !== 'ready') {
    return <main className="settings-page gate"><div className="st-gate"><div className="st-gate-card">
      {gate.status === 'loading' ? <Loading>Opening Memory…</Loading> : <LoadError error={gate.error} onRetry={check} />}
    </div></div></main>
  }
  if (gate.session.state === 'setup_required') return <SetupPage api={api} onSession={enter} foot={foot} guide={gate.guide} />
  if (gate.session.state === 'signed_out') return <SignInPage api={api} onSession={enter} note={gate.note} foot={foot} />
  return <AppProvider value={services}>
    <SignedIn foot={<>{foot}<button type="button" className="st-btn ghost" onClick={signOut}><SignOutIcon size={15} />Sign out</button></>} />
  </AppProvider>
}

/**
 * The owner's pages, or the first-run guide while a new install has not
 * finished it (EX-39). The guide also opens from the menu at any time.
 */
function SignedIn({ foot }: { foot: ReactNode }) {
  const { api } = useApp()
  const route = useRoute()
  const [guide, setGuide] = useState<'checking' | 'open' | 'closed'>('checking')
  useEffect(() => {
    let live = true
    guideOpen(api).then(open => { if (live) setGuide(open ? 'open' : 'closed') })
    return () => { live = false }
  }, [api])
  if (guide === 'checking') return <main className="settings-page gate"><div className="st-gate"><div className="st-gate-card"><Loading>Opening Memory…</Loading></div></div></main>
  if (guide === 'open' || route.page === 'setup') return <Guide foot={foot} onFinished={() => setGuide('closed')} />
  return <Shell foot={foot} />
}

/**
 * The same pages inside the ADE's Memory window. There is no sign-in page and
 * no sign-out: the ADE hands over a one-time ticket, and when the session it
 * bought ends the pages ask the ADE for another.
 */
function EmbeddedApp({ api, pollMs, now }: { api: SettingsApi; pollMs: number; now: () => number }) {
  const [manageModels, setManageModels] = useState(false)
  const redeem = useCallback(async (ticket: string, origin: string) => {
    const session = await api.embedSignIn(ticket, origin)
    setManageModels(session.manageModels)
    return session.expiresAt
  }, [api])
  const embed = useEmbed(redeem, EMBED_PAGES)
  useThemeMode(embed.theme)
  const services = useMemo<AppServices>(() => ({ api, pollMs, now, signedOut: embed.expired }), [api, pollMs, now, embed.expired])
  const wait = (children: ReactNode) => <main className="settings-page gate"><div className="st-gate"><div className="st-gate-card">{children}</div></div></main>

  if (!isFramed()) return wait(<Notice tone="info" role="status">This address is shown inside the ADE's Memory window. To use Memory in this browser, <a href="../">open it at its own address</a>.</Notice>)
  if (embed.state.status === 'failed') return wait(<Notice tone="bad" role="alert">{errorWords(new ApiError(embed.state.code === 'unavailable' ? 'network' : embed.state.code, 0))}</Notice>)
  if (embed.state.status !== 'ready') return wait(<Loading>Opening Memory…</Loading>)
  return <AppProvider value={services}><Shell embed={embed} models={manageModels} /></AppProvider>
}

function Shell({ foot, embed, models = true }: {
  foot?: ReactNode
  /** Set when the pages are shown inside the ADE's Memory window. */
  embed?: Embed
  /** Whether this sign-in may open the account and model pages. */
  models?: boolean
}) {
  const route = useRoute()
  const hash = useHash()
  const location = route.page === 'memory' ? memoryLocation(hash) ?? { page: 'overview' as Screen } : undefined
  // The setup guide belongs to the owner's own sign-in, never to a framed page.
  const groups = NAV.filter(group => models || !group.models)
    .map(group => embed ? { ...group, entries: group.entries.filter(entry => !('page' in entry && entry.page === 'setup')) } : group)
  const current = groups.flatMap(group => group.entries).find(entry => 'page' in entry
    ? entry.page === route.page
    : (location?.page === entry.screen || (location && entry.also?.includes(location.page)))
      && (entry.record ? location?.record === entry.record : !(entry.screen === 'health' && location?.record === 'quality')))
  const title = current?.label ?? (location ? destinations.find(([id]) => id === location.page)?.[1] ?? 'Memory' : 'Models')
  // The site opens on Home. The ADE's frame always names its page, so this is the owner's own address only.
  useEffect(() => {
    if (!embed && (hash === '' || hash === '#' || hash === '#/')) window.history.replaceState(null, '', memoryHash({ page: 'overview' }))
    if (!embed && (hash === '' || hash === '#' || hash === '#/')) window.dispatchEvent(new Event('hashchange'))
    // The models overview became the Models page; old links and the ADE's page name still land there.
    if (/^#\/overview(\/|$)/.test(hash)) window.history.replaceState(null, '', pageHref('models', route.anchor))
  }, [embed, hash, route.page, route.anchor])
  const badges = useBadges()
  const [searching, setSearching] = useState(false)
  useEffect(() => {
    const open = (event: KeyboardEvent) => {
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'k') { event.preventDefault(); setSearching(true) }
    }
    window.addEventListener('keydown', open)
    return () => window.removeEventListener('keydown', open)
  }, [])
  useEffect(() => { document.title = `${title} · Memory` }, [title])
  const { signedOut } = useApp()
  useEffect(() => { onSignedOut(signedOut); return () => onSignedOut(undefined) }, [signedOut])

  const post = embed?.post
  useEffect(() => { post?.({ type: 'navigated', location: embedLocation(hash), title }) }, [post, hash, title])
  const onIndicator = useCallback((sessionId: string, value?: Indicator) => post?.({
    type: 'session-memory', session_id: sessionId,
    indicator: value ? { mode: value.mode, scope: value.scope, application: value.application, paused: value.paused, expires_at: Math.floor(value.expiresAt / 1000) } : null,
  }), [post])
  const shell = useRef<HTMLDivElement>(null)
  useEffect(() => {
    if (!post) return
    // The ADE hides the frame until signed-in, then iframe.focus() can reset
    // its focused control to the body. Settle that handoff until the first
    // user interaction; later clicks, Tab, navigation and renewal keep focus.
    let pending: number | undefined
    const focus = () => {
      if (document.activeElement !== document.body) return
      const menu = shell.current?.querySelector<HTMLElement>('nav a[aria-current="page"]')
        ?? shell.current?.querySelector<HTMLElement>('nav a')
      menu?.focus({ preventScroll: true })
    }
    const settle = () => {
      if (pending !== undefined) cancelAnimationFrame(pending)
      pending = requestAnimationFrame(focus)
    }
    const stop = () => {
      if (pending !== undefined) cancelAnimationFrame(pending)
      window.removeEventListener('focus', settle)
      document.removeEventListener('focusout', settle)
      document.removeEventListener('pointerdown', stop, true)
      document.removeEventListener('keydown', stop, true)
    }
    window.addEventListener('focus', settle)
    document.addEventListener('focusout', settle)
    document.addEventListener('pointerdown', stop, true)
    document.addEventListener('keydown', stop, true)
    focus()
    return stop
  }, [post])
  useEffect(() => {
    if (!post) return
    // Bubble after React's controls and the memory detail handler. Keys on the
    // document body and on settings pages must reach the same close fallback.
    const escape = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.defaultPrevented) return
      if (location?.item || location?.record) return
      if (document.querySelector('[role="dialog"], [role="menu"], dialog[open]')) return
      event.preventDefault()
      post({ type: 'close' })
    }
    window.addEventListener('keydown', escape)
    return () => window.removeEventListener('keydown', escape)
  }, [post, location?.item, location?.record])

  // A memory link keeps the project the owner is looking at.
  const href = (entry: Entry) => 'page' in entry ? pageHref(entry.page) : memoryHash({ page: entry.screen, binding: location?.binding, record: entry.record })
  const settingsPage = route.page !== 'memory' && !models
  const commands = useMemo<Command[]>(() => groups.flatMap(group => group.entries.map(entry => ({
    id: `p:${entry.label}`, group: 'Pages' as const, title: entry.label, hint: group.label, keywords: 'page open go',
    icon: <span className="ui-kind" style={{ width: 26, height: 26, color: 'var(--text-muted)' }}>{entry.icon}</span>,
    run: () => { window.location.hash = href(entry) },
  }))), [groups, location?.binding]) // eslint-disable-line react-hooks/exhaustive-deps
  /** A count beside a menu entry. The entry keeps its plain name; the count is read as its description. */
  const badge = (entry: Entry) => {
    const id = `nav-badge-${entry.badge}`
    if (entry.badge === 'review' && badges.review) return <span id={id} className="ui-nav-badge" aria-label={`${badges.review} waiting`}>{badges.review > 99 ? '99+' : badges.review}</span>
    if (entry.badge === 'health' && badges.health?.count) return <span id={id} className={`ui-nav-badge ${badges.health.tone}`} aria-label={`${badges.health.count} alarms`}>{badges.health.count}</span>
    return null
  }
  const described = (entry: Entry) => (entry.badge === 'review' && badges.review) || (entry.badge === 'health' && badges.health?.count) ? `nav-badge-${entry.badge}` : undefined
  return <MemoryEntryProvider sessionId={embed?.sessionId} onIndicator={onIndicator}>
    <ToastHost>
    <div ref={shell} className={`settings-page${embed ? ' embedded' : ''}`}>
      <header className="st-nav-head">
        <span className="st-brand st-brand-img" aria-hidden="true"><BrandMark size={26} /></span>
        <h1>Memory</h1>
        <span id="memory-global-pulse-slot" />
        <div className="ui-rail-tools">
          <div id="memory-project-slot" className="ui-project-slot" />
          <button type="button" className="ui-rail-search" onClick={() => setSearching(true)} aria-keyshortcuts="Control+K">
            <SearchIcon size={14} /><span>Search or jump…</span><kbd className="ui-kbd">Ctrl K</kbd>
          </button>
        </div>
      </header>
      <nav className="st-nav-scroll" aria-label="Memory pages">
        {groups.map((group, index) => <div key={group.label ?? index} className="st-nav-groupbox" role="group" aria-label={group.label ?? 'Home'}>
          {group.label && <div className="st-nav-group" aria-hidden="true">{group.label}</div>}
          {group.entries.map(entry => <a key={entry.label} href={href(entry)} className={`settings-nav-item ${entry === current ? 'active' : ''}`}
            aria-current={entry === current ? 'page' : undefined} aria-label={entry.label} aria-describedby={described(entry)}>
            {entry.icon}<span className="st-nav-label">{entry.label}</span>{badge(entry)}
          </a>)}
        </div>)}
      </nav>
      <main className="settings-content" key={route.page}>
        {route.page === 'memory' && <MemoryBoundary page={location?.page} onClose={() => { window.location.hash = memoryHash({ page: 'overview' }) }} closeLabel="Back to Home">
          <MemoryPages sessionId={embed?.sessionId} project={embed?.project} embedded={Boolean(embed)} models={models} />
        </MemoryBoundary>}
        {settingsPage && <div className="st-page"><Notice tone="info" role="status">Accounts and models are changed in Memory at its own address, signed in as the owner.</Notice></div>}
        {!settingsPage && route.page === 'accounts' && <AccountsPage anchor={route.anchor} />}
        {!settingsPage && (route.page === 'models' || route.page === 'overview') && <ModelsPage anchor={route.anchor} />}
        {!settingsPage && route.page === 'usage' && <UsagePage />}
        {!settingsPage && route.page === 'history' && <HistoryPage />}
      </main>
      {foot && <footer className="st-nav-foot ui-account">
        <div className="ui-account-who"><span className="ui-avatar" aria-hidden="true" /><span><b>Owner</b><small>Signed in</small></span>
          {!embed && <a className="st-btn ghost sm" href={pageHref('setup')} title="Setup guide" aria-label="Setup guide"><CheckIcon size={15} /></a>}</div>
        <div className="ui-account-actions">{foot}</div>
      </footer>}
    </div>
    <CommandBox open={searching} onClose={() => setSearching(false)} pages={commands} />
    </ToastHost>
  </MemoryEntryProvider>
}
