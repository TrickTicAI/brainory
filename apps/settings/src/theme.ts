import { useEffect, useState, useSyncExternalStore } from 'react'

/** Light, dark, or whatever the device is set to. Kept in this browser only. */
export type ThemeMode = 'system' | 'light' | 'dark'
const KEY = 'memory-settings-theme'
const QUERY = '(prefers-color-scheme: dark)'

const media = () => (typeof window.matchMedia === 'function' ? window.matchMedia(QUERY) : undefined)

export function storedThemeMode(): ThemeMode {
  try {
    const value = window.localStorage.getItem(KEY)
    return value === 'light' || value === 'dark' ? value : 'system'
  } catch { return 'system' }
}

export function themeKind(mode: ThemeMode, systemDark: boolean): 'light' | 'dark' {
  return mode === 'system' ? (systemDark ? 'dark' : 'light') : mode
}

/** `forced` is the look of the window these pages are embedded in; it wins and is not stored. */
export function useThemeMode(forced?: 'light' | 'dark') {
  const [mode, setMode] = useState<ThemeMode>(storedThemeMode)
  const systemDark = useSyncExternalStore(
    listener => { const query = media(); query?.addEventListener('change', listener); return () => query?.removeEventListener('change', listener) },
    () => media()?.matches ?? true,
    () => true,
  )
  const kind = forced ?? themeKind(mode, systemDark)
  useEffect(() => { document.documentElement.dataset.themeKind = kind }, [kind])
  const choose = (next: ThemeMode) => {
    setMode(next)
    try {
      if (next === 'system') window.localStorage.removeItem(KEY)
      else window.localStorage.setItem(KEY, next)
    } catch { /* Private windows may refuse storage; the choice then lasts for this visit. */ }
  }
  return { mode, kind, choose }
}
