import { cleanup } from '@testing-library/react'
import { afterEach } from 'vitest'

afterEach(() => {
  cleanup()
  window.location.hash = ''
  window.localStorage.clear()
  delete document.documentElement.dataset.themeKind
})
