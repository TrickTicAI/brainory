import type { Filters } from './types'
/**
 * The memory screens. `setup` and `settings` are not screens here: the site's
 * own Overview, Accounts and Models pages replaced the ADE's Setup and Models
 * screens, so links to them go there (`siteHref`).
 */
export const destinations = [
  ['overview', 'Summary'],
  ['library', 'Library'],
  ['pointers', 'Pointers'],
  ['procedures', 'Procedures'],
  ['context', 'Context & task-ready'],
  ['review', 'Review'],
  ['standing', 'Standing instructions'],
  ['graph', 'Graph'],
  ['recall', 'Recall lab'],
  ['health', 'Health'],
  ['privacy', 'Capture & privacy'],
  ['clients', 'Connected agents'],
  ['backups', 'Storage & recovery'],
  ['data', 'Your data'],
] as const
export type Screen = (typeof destinations)[number][0]
/** What a moved screen may ask to open: a memory screen, or one of the two the settings pages replaced. */
export type Destination = Screen | 'setup' | 'settings'
export interface Location {
  page: Screen
  binding?: string
  record?: string
  item?: string
}
export interface ReturnState {
  location: Location
  filters: Filters
  cursor?: string
  offset: number
  selection?: string
  graphCamera?: { x: number; y: number; zoom: number }
}
const PREFIX = '#/memory/'
const safe = (s: string | null) => (s && /^[a-zA-Z0-9_-]{1,128}$/.test(s) ? s : undefined)
/** `#/memory/library?binding=…&item=…`: opaque ids only, never a filter or any text. */
export function memoryLocation(hash: string): Location | undefined {
  if (!hash.startsWith(PREFIX)) return undefined
  const [page, query = ''] = hash.slice(PREFIX.length).split('?')
  if (!destinations.some(([id]) => id === page)) return undefined
  const params = new URLSearchParams(query)
  return {
    page: page as Screen,
    binding: safe(params.get('binding')),
    item: safe(params.get('item')),
    ...(safe(params.get('record')) ? { record: safe(params.get('record')) } : {}),
  }
}
export function memoryHash(location: Location): string {
  const params = new URLSearchParams()
  if (location.binding) params.set('binding', location.binding)
  if (location.record) params.set('record', location.record)
  if (location.item) params.set('item', location.item)
  const query = params.toString()
  return `${PREFIX}${location.page}${query ? `?${query}` : ''}`
}
/** Where the two replaced ADE screens went: connecting accounts and choosing models are settings pages. */
export function siteHref(page: 'setup' | 'settings', record?: string): string {
  return page === 'settings' && record !== 'models' ? memoryHash({ page: 'clients' }) : page === 'setup' ? '#/overview' : '#/models'
}
