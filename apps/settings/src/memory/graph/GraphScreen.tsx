import { lazy, Suspense } from 'react'
import type { PanelProps } from '../registry'

/** The graph and its layout libraries load only when the Graph screen opens. */
const Graph = lazy(() => import('./Graph').then((module) => ({ default: module.Graph })))

export function GraphScreen(props: PanelProps) {
  return (
    <Suspense fallback={<p role="status" className="ui-muted">Loading the graph…</p>}>
      <Graph {...props} />
    </Suspense>
  )
}
