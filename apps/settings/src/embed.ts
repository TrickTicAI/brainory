import { useEffect, useMemo, useRef, useState } from 'react'

/**
 * `tricktic.memory.embed.v1`: how the ADE's Memory window shows these pages in
 * a frame (docs/specs/memory-embed.md). The ADE passes a one-time sign-in
 * ticket, its theme and its project in; the pages pass where the owner went
 * and a request to close out. Nothing this code can read is a credential that
 * works twice: the ticket is spent on first use, and the session it buys lives
 * in a cookie scripts cannot read.
 */
export const EMBED_CHANNEL = 'tricktic.memory.embed'
export const EMBED_VERSION = 1
/** The pages are framed only from this path; the service refuses to be framed anywhere else. */
const EMBED_PATH = /\/embed\/$/

export type EmbedTheme = 'light' | 'dark'
/** A page and what is open on it, as in the address after `#/`. */
export interface EmbedLocation {
  /** `memory/library`, `memory/review`, …, or a settings page: `overview`, `accounts`, `models`, `usage`, `history`. */
  page: string
  project?: string
  item?: string
  record?: string
}
export type EmbedOut =
  | { type: 'ready'; versions: number[] }
  | { type: 'signed-in'; expires_at: number }
  | { type: 'navigated'; location: EmbedLocation; title: string }
  | { type: 'close' }
  | { type: 'ticket-needed'; reason: 'expiring' | 'expired' }
  | { type: 'error'; code: string; versions?: number[] }
  | { type: 'session-memory'; session_id: string; indicator: { mode: string; scope: string; application: string; paused: boolean; expires_at: number } | null }

export const isEmbedPath = (path = window.location.pathname) => EMBED_PATH.test(path)
/** Framed by another page. A page opened by itself at the embed address is not embedded. */
export const isFramed = () => { try { return window.parent !== window } catch { return true } }

const ID = /^[a-zA-Z0-9_-]{1,128}$/
const PAGE = /^(?:memory\/[a-z]{1,32}|[a-z]{1,32})$/
const text = (value: unknown, pattern: RegExp) => (typeof value === 'string' && pattern.test(value) ? value : undefined)
const theme = (value: unknown): EmbedTheme | undefined => (value === 'light' || value === 'dark' ? value : undefined)

/** The address for a location the ADE asked for, or nothing when it names no page of this site. */
export function embedHash(location: unknown, pages: readonly string[]): string | undefined {
  if (typeof location !== 'object' || location === null) return undefined
  const value = location as Record<string, unknown>
  const page = text(value.page, PAGE)
  if (!page || !pages.includes(page)) return undefined
  const params = new URLSearchParams()
  const project = text(value.project, ID), record = text(value.record, ID), item = text(value.item, ID)
  if (page.startsWith('memory/')) {
    if (project) params.set('binding', project)
    if (record) params.set('record', record)
    if (item) params.set('item', item)
  }
  const query = params.toString()
  return `#/${page}${query ? `?${query}` : ''}`
}

/** The location the address shows, in the contract's terms. */
export function embedLocation(hash: string): EmbedLocation {
  const [path, query = ''] = hash.replace(/^#\/?/, '').split('?')
  const params = new URLSearchParams(query)
  const [first, second] = path.split('/')
  return {
    page: first === 'memory' && second ? `memory/${second}` : first || 'overview',
    ...(text(params.get('binding'), ID) ? { project: params.get('binding')! } : {}),
    ...(text(params.get('item'), ID) ? { item: params.get('item')! } : {}),
    ...(text(params.get('record'), ID) ? { record: params.get('record')! } : {}),
  }
}

/** How long before the session ends the pages ask the ADE for the next ticket. */
const RENEW_LEAD_MS = 60_000

export type EmbedState =
  | { status: 'waiting' }
  | { status: 'signing-in' }
  | { status: 'ready' }
  | { status: 'failed'; code: string }

export interface Embed {
  state: EmbedState
  theme?: EmbedTheme
  project?: string
  sessionId?: string
  post: (message: EmbedOut) => void
  /** The service ended the session: ask the ADE for a new ticket and wait for it. */
  expired: () => void
}

/**
 * The page's side of the contract. `redeem` spends a ticket at the service
 * (`POST embed/session`); it resolves with the session's end, or rejects with
 * the service's refusal code.
 */
export function useEmbed(
  redeem: (ticket: string, parentOrigin: string) => Promise<number>,
  pages: readonly string[],
): Embed {
  const [state, setState] = useState<EmbedState>({ status: 'waiting' })
  const [look, setLook] = useState<EmbedTheme>()
  const [project, setProject] = useState<string>()
  const [sessionId, setSessionId] = useState<string>()
  // Only the window that signed these pages in is ever written to again.
  const parent = useRef<string | undefined>(undefined)
  const redeemer = useRef(redeem)
  redeemer.current = redeem
  const busy = useRef(false)
  const shown = useRef<EmbedState['status']>('waiting')
  const show = useMemo(() => (next: EmbedState) => { shown.current = next.status; setState(next) }, [])

  const post = useMemo(() => (message: EmbedOut, to?: string) => {
    const target = to ?? parent.current
    if (!target) return
    window.parent.postMessage({ channel: EMBED_CHANNEL, version: EMBED_VERSION, ...message }, target)
  }, [])

  useEffect(() => {
    let renewal: ReturnType<typeof setTimeout> | undefined
    const signIn = async (ticket: string, origin: string, first: boolean) => {
      if (busy.current) return
      busy.current = true
      // A renewal while the pages are in use changes nothing on screen.
      const quiet = !first && shown.current === 'ready'
      if (!quiet) show({ status: 'signing-in' })
      try {
        const expires = await redeemer.current(ticket, origin)
        parent.current = origin
        show({ status: 'ready' })
        post({ type: 'signed-in', expires_at: expires })
        // Ask for the next ticket a minute before this session ends.
        clearTimeout(renewal)
        renewal = setTimeout(() => post({ type: 'ticket-needed', reason: 'expiring' }), Math.max(5_000, expires * 1000 - Date.now() - RENEW_LEAD_MS))
      } catch (error) {
        const code = error instanceof Error && /^[a-z_]{1,64}$/.test(error.message) ? error.message : 'unavailable'
        if (first) parent.current = undefined
        // A failed renewal leaves the running session alone; it ends by itself.
        if (!quiet) show({ status: 'failed', code })
        post({ type: 'error', code }, origin)
      } finally { busy.current = false }
    }
    const receive = (event: MessageEvent) => {
      if (event.source !== window.parent || event.origin === 'null') return
      const data = event.data as Record<string, unknown> | null
      if (typeof data !== 'object' || data === null || data.channel !== EMBED_CHANNEL) return
      if (parent.current && event.origin !== parent.current) return
      if (data.version !== EMBED_VERSION) {
        post({ type: 'error', code: 'version_unsupported', versions: [EMBED_VERSION] }, event.origin)
        return
      }
      const ticket = text(data.ticket, /^[0-9a-f]{64}$/)
      if (data.type === 'init') {
        if (!ticket) { post({ type: 'error', code: 'invalid_request' }, event.origin); return }
        setLook(theme(data.theme))
        setProject(text(data.project, ID))
        setSessionId(text(data.session_id, ID))
        const hash = embedHash(data.location, pages)
        if (hash) window.history.replaceState(null, '', hash)
        void signIn(ticket, event.origin, !parent.current)
        return
      }
      // Everything after the first sign-in comes from the window that signed in.
      if (!parent.current) return
      if (data.type === 'ticket' && ticket) void signIn(ticket, event.origin, false)
      else if (data.type === 'theme' && theme(data.theme)) setLook(theme(data.theme))
      else if (data.type === 'project') setProject(text(data.project, ID))
      else if (data.type === 'navigate') {
        const hash = embedHash(data.location, pages)
        if (hash) window.location.hash = hash
        else post({ type: 'error', code: 'unknown_page' })
      }
    }
    window.addEventListener('message', receive)
    // Tells whoever framed the page that it can take a ticket. It carries nothing.
    window.parent.postMessage({ channel: EMBED_CHANNEL, version: EMBED_VERSION, type: 'ready', versions: [EMBED_VERSION] }, '*')
    return () => { window.removeEventListener('message', receive); clearTimeout(renewal) }
  }, [post, pages, show])

  const expired = useMemo(() => () => {
    // Several requests can learn at once that the session ended; ask once.
    if (!parent.current || busy.current || shown.current === 'signing-in') return
    show({ status: 'signing-in' })
    post({ type: 'ticket-needed', reason: 'expired' })
  }, [post, show])

  return { state, theme: look, project, sessionId, post, expired }
}
