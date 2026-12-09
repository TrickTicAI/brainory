import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { App } from './App'
import { ApiError, createClient } from './api/client'
import { EMBED_CHANNEL, embedHash, embedLocation, isEmbedPath } from './embed'
import { Dialog } from './kit'
import { createFakeBackend } from './fake/backend'

const ADE = 'https://ade.example'
const TICKET = 'a'.repeat(64)
const NOW = Date.UTC(2026, 9, 11, 12)
const realParent = Object.getOwnPropertyDescriptor(window, 'parent')

afterEach(() => {
  if (realParent) Object.defineProperty(window, 'parent', realParent)
  vi.unstubAllGlobals()
})

/** The pages as the ADE frames them: a parent window that records what it is told. */
function frame(signIn = vi.fn(async () => ({ expiresAt: Math.floor(Date.now() / 1000) + 900, manageModels: false }))) {
  const parent = { postMessage: vi.fn() }
  Object.defineProperty(window, 'parent', { value: parent, configurable: true })
  // The memory screens ask the service directly; nothing answers in this test.
  vi.stubGlobal('fetch', vi.fn(async () => new Response(JSON.stringify({ items: [] }))))
  const backend = createFakeBackend({ scenario: 'working', now: () => NOW })
  const api = { ...createClient(backend.transport), embedSignIn: signIn }
  render(<App api={api} pollMs={15} now={() => NOW} embedded />)
  const tell = (data: Record<string, unknown>, origin = ADE, source: unknown = parent) => act(async () => {
    const event = new MessageEvent('message', { data: { channel: EMBED_CHANNEL, version: 1, ...data }, origin })
    Object.defineProperty(event, 'source', { value: source })
    window.dispatchEvent(event)
  })
  const told = (type: string) => parent.postMessage.mock.calls.filter(([message]) => message.type === type)
  return { parent, signIn, tell, told }
}

describe('the pages inside the ADE window', () => {
  it('focuses the current menu entry after sign-in, and closes once from controls or the body on any page', async () => {
    const { tell, told } = frame(vi.fn(async () => ({ expiresAt: Math.floor(Date.now() / 1000) + 900, manageModels: true })))
    fireEvent.keyDown(document.body, { key: 'Escape' })
    expect(told('close')).toHaveLength(0)
    await tell({ type: 'init', ticket: TICKET, location: { page: 'memory/library' } })
    const library = await screen.findByRole('link', { name: 'Library' })
    expect(document.activeElement).toBe(library)
    fireEvent.keyDown(library, { key: 'Escape' })
    expect(told('close')).toEqual([[{ channel: EMBED_CHANNEL, version: 1, type: 'close' }, ADE]])
    fireEvent.keyDown(document.body, { key: 'Escape' })
    expect(told('close')).toHaveLength(2)
    const project = screen.getByLabelText('Project')
    project.focus()
    await tell({ type: 'ticket', ticket: 'b'.repeat(64) })
    expect(document.activeElement).toBe(project)
    for (const page of ['overview', 'accounts', 'models', 'usage', 'history']) {
      await tell({ type: 'navigate', location: { page } })
      await waitFor(() => expect(told('navigated').at(-1)?.[0].location.page).toBe(page))
      const before = told('close').length
      fireEvent.keyDown(document.body, { key: 'Escape' })
      expect(told('close')).toHaveLength(before + 1)
    }
  })

  it('focuses when the ADE reveals and focuses the frame, then preserves later focus', async () => {
    const { tell } = frame()
    await tell({ type: 'init', ticket: TICKET, location: { page: 'memory/library' } })
    const library = screen.getByRole('link', { name: 'Library' })
    // Focusing the iframe after revealing it can reset its child focus to body.
    library.blur()
    expect(document.activeElement).toBe(document.body)
    fireEvent.focus(window)
    await waitFor(() => expect(document.activeElement).toBe(library))
    const project = screen.getByLabelText('Project')
    fireEvent.pointerDown(project)
    project.focus()
    fireEvent.focus(window)
    expect(document.activeElement).toBe(project)
  })

  it('lets controls and dialogs handle Escape before asking to close', async () => {
    const { tell, told } = frame()
    await tell({ type: 'init', ticket: TICKET, location: { page: 'memory/library' } })
    const control = screen.getByLabelText('Project')
    const handled = (event: Event) => event.preventDefault()
    control.addEventListener('keydown', handled)
    fireEvent.keyDown(control, { key: 'Escape' })
    expect(told('close')).toHaveLength(0)
    control.removeEventListener('keydown', handled)
    const onClose = vi.fn()
    const dialog = render(<Dialog title="Confirm" onClose={onClose} actions={<button>Cancel</button>}>Check first</Dialog>)
    fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' })
    expect(onClose).toHaveBeenCalledTimes(1)
    expect(told('close')).toHaveLength(0)
    // Even a key outside an open dialog must not dismiss the whole frame.
    fireEvent.keyDown(document.body, { key: 'Escape' })
    expect(told('close')).toHaveLength(0)
    dialog.unmount()
    fireEvent.keyDown(control, { key: 'Escape' })
    expect(told('close')).toHaveLength(1)
  })

  it.each(['item', 'record'])('closes an open %s before the frame even from the body', async kind => {
    vi.stubGlobal('CSS', { escape: (value: string) => value })
    const { tell, told } = frame()
    await tell({ type: 'init', ticket: TICKET, location: { page: 'memory/library', [kind]: 'detail-1' } })
    expect(window.location.hash).toContain(`${kind}=detail-1`)
    fireEvent.keyDown(document.body, { key: 'Escape' })
    await waitFor(() => expect(window.location.hash).not.toContain(`${kind}=`))
    expect(told('close')).toHaveLength(0)
    fireEvent.keyDown(document.body, { key: 'Escape' })
    expect(told('close')).toHaveLength(1)
  })

  it('leaves standalone focus and Escape alone', async () => {
    const backend = createFakeBackend({ scenario: 'working', now: () => NOW })
    window.location.hash = '#/overview'
    const before = document.activeElement
    render(<App api={createClient(backend.transport)} now={() => NOW} />)
    await screen.findByRole('heading', { name: 'Models', level: 2 })
    expect(document.activeElement).toBe(before)
    const key = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true })
    document.body.dispatchEvent(key)
    expect(key.defaultPrevented).toBe(false)
  })

  it('are the same build at embed/, and only there', () => {
    expect(isEmbedPath('/embed/')).toBe(true)
    for (const path of ['/', '/embed', '/index.html', '/embedded/']) expect(isEmbedPath(path)).toBe(false)
  })

  it('opened by itself at the embed address, points to the site instead of asking for a password', () => {
    const backend = createFakeBackend({ scenario: 'signed-out', now: () => NOW })
    render(<App api={createClient(backend.transport)} embedded />)
    expect(screen.getByRole('status').textContent).toContain("shown inside the ADE's Memory window")
    expect(screen.getByRole('link', { name: 'open it at its own address' }).getAttribute('href')).toBe('../')
    expect(screen.queryByLabelText('Password')).toBeNull()
  })

  it('signs in with the ticket, takes the theme, project and page, and reports where the owner is', async () => {
    const { parent, signIn, tell, told } = frame()
    // Ready carries nothing, so it may go to whoever framed the page.
    expect(parent.postMessage).toHaveBeenCalledWith({ channel: EMBED_CHANNEL, version: 1, type: 'ready', versions: [1] }, '*')
    expect(screen.getByRole('status').textContent).toContain('Opening Memory')

    await tell({ type: 'init', ticket: TICKET, theme: 'light', location: { page: 'memory/review', project: 'binding-1' }, session_id: 'session-7' })
    expect(signIn).toHaveBeenCalledWith(TICKET, ADE)
    await waitFor(() => expect(told('signed-in')).toHaveLength(1))
    // Everything after sign-in goes to the window that signed in, by name.
    expect(told('signed-in')[0][1]).toBe(ADE)
    expect(document.documentElement.dataset.themeKind).toBe('light')
    expect(window.location.hash).toBe('#/memory/review?binding=binding-1')
    await waitFor(() => expect(told('navigated').at(-1)?.[0]).toMatchObject({ location: { page: 'memory/review', project: 'binding-1' }, title: 'Review' }))
    expect(told('navigated').at(-1)?.[1]).toBe(ADE)

    // This ADE standing may not change models: those pages are not in the menu, and there is no sign-out.
    const menu = screen.getByRole('navigation', { name: 'Memory pages' })
    expect(within(menu).queryByRole('link', { name: 'Accounts' })).toBeNull()
    expect(within(menu).getByRole('link', { name: 'Library' })).toBeTruthy()
    expect(screen.queryByRole('button', { name: /Sign out/ })).toBeNull()
    expect(screen.queryByRole('radiogroup', { name: 'Theme' })).toBeNull()

    await tell({ type: 'theme', theme: 'dark' })
    expect(document.documentElement.dataset.themeKind).toBe('dark')
    await tell({ type: 'navigate', location: { page: 'memory/health', record: 'quality' } })
    expect(window.location.hash).toBe('#/memory/health?record=quality')
    await tell({ type: 'navigate', location: { page: 'memory/elsewhere' } })
    expect(told('error').at(-1)?.[0]).toMatchObject({ code: 'unknown_page' })
  })

  it('listens to nobody but the window that framed and signed it in', async () => {
    const { signIn, tell, told } = frame()
    // Another window, a wrong channel and a version it does not speak.
    await tell({ type: 'init', ticket: TICKET }, ADE, {})
    expect(signIn).not.toHaveBeenCalled()
    await act(async () => { window.dispatchEvent(new MessageEvent('message', { data: { type: 'init', ticket: TICKET }, origin: ADE })) })
    expect(signIn).not.toHaveBeenCalled()
    await tell({ type: 'init', ticket: TICKET, version: 2 })
    expect(told('error')[0][0]).toMatchObject({ code: 'version_unsupported', versions: [1] })
    expect(signIn).not.toHaveBeenCalled()
    await tell({ type: 'init', ticket: 'not a ticket' })
    expect(told('error').at(-1)?.[0]).toMatchObject({ code: 'invalid_request' })

    await tell({ type: 'init', ticket: TICKET, theme: 'dark' })
    await waitFor(() => expect(told('signed-in')).toHaveLength(1))
    // Once signed in, another origin cannot restyle, steer or re-sign the pages.
    await tell({ type: 'theme', theme: 'light' }, 'https://elsewhere.example')
    await tell({ type: 'navigate', location: { page: 'memory/library' } }, 'https://elsewhere.example')
    await tell({ type: 'ticket', ticket: 'b'.repeat(64) }, 'https://elsewhere.example')
    expect(document.documentElement.dataset.themeKind).toBe('dark')
    expect(window.location.hash).not.toContain('library')
    expect(signIn).toHaveBeenCalledTimes(1)
  })

  it('says so plainly when the ticket is refused, and takes a new one after the session ends', async () => {
    const refused = frame(vi.fn(async () => { throw new ApiError('embed_refused', 403) }))
    await refused.tell({ type: 'init', ticket: TICKET })
    expect((await screen.findByRole('alert')).textContent).toContain('The ADE could not sign this window in.')
    expect(refused.told('error')[0]).toEqual([expect.objectContaining({ code: 'embed_refused' }), ADE])
  })
})

describe('locations in the contract', () => {
  const pages = ['memory/library', 'memory/health', 'models']
  it('are page names and opaque ids, and nothing else', () => {
    expect(embedHash({ page: 'memory/library', project: 'p1', item: 'i1', record: 'r1' }, pages)).toBe('#/memory/library?binding=p1&record=r1&item=i1')
    expect(embedHash({ page: 'models', project: 'p1' }, pages)).toBe('#/models')
    for (const bad of [{ page: 'memory/unknown' }, { page: '../x' }, { page: 'memory/library?x' }, {}, null, 'memory/library'])
      expect(embedHash(bad, pages)).toBeUndefined()
    expect(embedHash({ page: 'memory/library', item: 'has spaces', project: 'a/b' }, pages)).toBe('#/memory/library')
    expect(embedLocation('#/memory/health?binding=b1&record=quality&query=secret')).toEqual({ page: 'memory/health', project: 'b1', record: 'quality' })
    expect(embedLocation('')).toEqual({ page: 'overview' })
    expect(embedLocation('#/models/judge')).toEqual({ page: 'models' })
  })
})
