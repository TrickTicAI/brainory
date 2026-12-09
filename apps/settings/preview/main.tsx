import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { App } from '../src/App'
import { createClient } from '../src/api/client'
import { createFakeBackend } from '../src/fake/backend'
import { SCENARIOS, type ScenarioName } from '../src/fake/scenarios'
import { createMemoryBackend, type Offer } from './memory-backend'
import '../src/styles/fonts.css'
import '../src/styles/base.css'
import '../src/styles/settings.css'
import '../src/styles/ui.css'

/**
 * The whole site over synthetic data: the settings pages on the test backend
 * (`src/fake`) and the memory screens on `memory-backend.ts`. Nothing here
 * reaches a service. `?scenario=<name>` picks a settings state and
 * `?offer=all` turns on the routes today's service withdrew.
 */
const params = new URLSearchParams(window.location.search)
const scenario = (params.get('scenario') ?? 'working') as ScenarioName
const offer: Offer = params.get('offer') === 'all' ? 'all' : 'live'
const settings = createFakeBackend({ scenario: scenario in SCENARIOS ? scenario : 'working' })
const memory = createMemoryBackend(offer)
const real = window.fetch.bind(window)
window.fetch = (input: RequestInfo | URL, init?: RequestInit) => {
  const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url
  if (url.includes('api/memory/v1')) return memory.fetch(url, init)
  if (url.includes('api/settings/v1')) return settings.transport(url.slice(url.indexOf('api/settings/v1')), init)
  return real(input, init)
}

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App api={createClient((input, init) => window.fetch(input, init))} />
  </StrictMode>,
)
