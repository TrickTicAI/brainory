import { Backups } from './backups/Backups'
import { Clients } from './clients/Clients'
import { DataControls } from './data-controls/DataControls'
import { Health } from './health/Health'
import { Pointers, Procedures } from './operational/Operational'
import { Context } from './context/Context'
import { GraphScreen } from './graph/GraphScreen'
import { Recall } from './recall/Recall'
import { Review } from './review/Review'
import { Standing } from './standing/Standing'
import type { ComponentType } from 'react'
import type { MemoryClient } from './client'
import type { Destination, ReturnState, Screen } from './navigation'
import type { Capabilities } from './types'
/** Later slices register leaf panels here; shared detail and return state remain shell-owned. */
export interface PanelProps {
  record?: string
  selectRecord?: (id?: string) => void
  returnState?: ReturnState
  client: MemoryClient
  caps: Capabilities
  openItem: (id: string, returnState?: ReturnState) => void
  navigate: (page: Destination) => void
}
export const panels: Partial<Record<Screen, ComponentType<PanelProps>>> = {
  clients: Clients,
  backups: Backups,
  data: DataControls,
  health: Health,
  pointers: Pointers,
  procedures: Procedures,
  context: Context,
  review: Review,
  standing: Standing,
  graph: GraphScreen,
  recall: Recall,
}
