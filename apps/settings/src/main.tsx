import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { App } from './App'
import { createClient } from './api/client'
import './styles/fonts.css'
import './styles/base.css'
import './styles/settings.css'
import './styles/ui.css'

// The site talks only to the memory service that served it, with the owner's
// session cookie. The in-memory backend in `src/fake` is for tests.
createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App api={createClient(window.fetch.bind(window))} />
  </StrictMode>,
)
