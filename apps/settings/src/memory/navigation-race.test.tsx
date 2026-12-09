import { useLayoutEffect } from 'react'
import { render } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { MemoryPages } from './MemoryPages'

vi.mock('./resource', () => ({
  Failure: () => null,
  useResource: () => ({ data: [{ scope: { binding_id: 'own', scope_type: 'global_user' } }], loading: false }),
}))
vi.mock('./overview/Overview', () => ({ Overview: () => null }))

// Native navigation can change the URL after render but before passive effects.
// Use the layout phase to reproduce that ordering without timers or host load.
function NavigateBeforeEffects({ destination, project }: { destination: string; project?: string }) {
  useLayoutEffect(() => { window.history.pushState(null, '', destination) }, [destination])
  return <MemoryPages project={project} />
}

describe('automatic memory project selection', () => {
  it.each(['#/models', '#/accounts', '#/memory/library?binding=chosen'])(
    'does not overwrite navigation to %s while the default binding arrives', destination => {
      window.history.replaceState(null, '', '#/memory/overview')
      render(<NavigateBeforeEffects destination={destination} />)
      expect(window.location.hash).toBe(destination)
    },
  )
})
