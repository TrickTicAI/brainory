import { useSyncExternalStore } from 'react'

/**
 * Pages live in the address after `#/`, so the site works from any address the
 * service gives it and needs no server rule per page. The list is the one place
 * a new page is added. `memory` is every memory screen: the screen's name
 * follows it (`#/memory/library`), and `src/memory/navigation.ts` reads what is
 * open on it from the part after `?`. `setup` is the first-run guide; the step
 * follows it (`#/setup/address`).
 */
export const PAGES = ['overview', 'accounts', 'models', 'usage', 'history', 'memory', 'setup'] as const
export type PageId = typeof PAGES[number]

export const pageHref = (page: PageId, anchor?: string) => `#/${page}${anchor ? `/${anchor}` : ''}`

export function parseHash(hash: string): { page: PageId; anchor?: string } {
  const [name, anchor] = hash.replace(/^#\/?/, '').split('?')[0].split('/')
  return { page: (PAGES as readonly string[]).includes(name) ? name as PageId : 'overview', anchor: anchor || undefined }
}

const subscribe = (listener: () => void) => {
  window.addEventListener('hashchange', listener)
  return () => window.removeEventListener('hashchange', listener)
}

export function useHash() {
  return useSyncExternalStore(subscribe, () => window.location.hash, () => '')
}

export function useRoute() {
  return parseHash(useHash())
}
