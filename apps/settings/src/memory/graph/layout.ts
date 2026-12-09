/**
 * The graph's layout, kept apart from drawing so it is tested without a
 * browser: a force layout (d3-force) that gathers each kind in its own area,
 * non-overlapping labels, the focus ring, neighbourhoods (Louvain) and the
 * timeline placement. Positions are in layout units; the canvas maps them.
 */
import { forceCollide, forceLink, forceManyBody, forceSimulation, forceX, forceY, type Simulation, type SimulationLinkDatum, type SimulationNodeDatum } from 'd3-force'
import Graph from 'graphology'
import louvain from 'graphology-communities-louvain'
import type { Edge, Entity } from './types'

export interface Node extends SimulationNodeDatum {
  id: string
  entity: Entity
  r: number
  x: number
  y: number
}
export interface Link extends SimulationLinkDatum<Node> {
  id: string
  edge: Edge
  source: Node | string
  target: Node | string
}

/** Kinds in a stable order, so a kind keeps its colour and its place between visits. */
export function kindOrder(entities: readonly Entity[]): string[] {
  const counts = new Map<string, number>()
  for (const e of entities) counts.set(e.kind, (counts.get(e.kind) ?? 0) + 1)
  return [...counts.keys()].sort((a, b) => (counts.get(b)! - counts.get(a)!) || a.localeCompare(b))
}
/**
 * A kind's colour: a fixed table over the service's sixteen kinds
 * (crates/tricktic-memory/src/memory/graph/mod.rs, KINDS), so a kind keeps its
 * colour whatever else is loaded. Related kinds share one of the seven chart
 * colours; the legend and labels name the kind, so colour is never alone.
 */
const KIND_SERIES: Record<string, number> = {
  project: 1, repository: 1, feature: 1,
  service: 2, host: 2, resource: 2, client: 2,
  file: 3, workflow: 3, task: 3,
  skill: 4, prompt: 4,
  person: 5, profile: 5,
  other: 6,
  concept: 7,
}
export function kindSeries(kind: string, _kinds?: readonly string[]): number {
  if (KIND_SERIES[kind]) return KIND_SERIES[kind]
  let hash = 0
  for (const ch of kind) hash = (hash * 31 + ch.charCodeAt(0)) >>> 0
  return (hash % 7) + 1
}

export const radius = (entity: Entity) => 4 + Math.sqrt(Math.max(1, entity.item_count)) * 2.2

/** Each kind's area: points on an ellipse around the middle, biggest kind first. */
export function kindCenters(kinds: readonly string[], width: number, height: number): Map<string, [number, number]> {
  const centers = new Map<string, [number, number]>()
  if (kinds.length === 1) return centers.set(kinds[0], [0, 0])
  kinds.forEach((kind, i) => {
    const a = (i / kinds.length) * Math.PI * 2 - Math.PI / 2
    centers.set(kind, [Math.cos(a) * width * 0.36, Math.sin(a) * height * 0.36])
  })
  return centers
}

/** Build nodes, keeping earlier positions so a page loading in grows the map instead of re-laying it out. */
export function buildNodes(entities: readonly Entity[], previous: Map<string, Node>, centers: Map<string, [number, number]>, seed = 1): Node[] {
  let s = seed
  const random = () => ((s = (s * 16807) % 2147483647) - 1) / 2147483646
  return entities.map((entity) => {
    const old = previous.get(entity.id)
    if (old) return Object.assign(old, { entity, r: radius(entity) })
    const [cx, cy] = centers.get(entity.kind) ?? [0, 0]
    return { id: entity.id, entity, r: radius(entity), x: cx + (random() - 0.5) * 80, y: cy + (random() - 0.5) * 80 }
  })
}

/** The force layout. It runs in short bursts and stops when it settles. */
export function simulation(nodes: Node[], links: Link[], centers: Map<string, [number, number]>): Simulation<Node, Link> {
  return forceSimulation(nodes)
    .force('charge', forceManyBody<Node>().strength((n) => -40 - n.r * 6).distanceMax(320))
    .force('link', forceLink<Node, Link>(links).id((n) => n.id).distance((l) => 34 + (l.source as Node).r + (l.target as Node).r)
      .strength((l) => ((l.source as Node).entity.kind === (l.target as Node).entity.kind ? 0.25 : 0.015)))
    .force('collide', forceCollide<Node>().radius((n) => n.r + 4).iterations(2))
    .force('x', forceX<Node>((n) => centers.get(n.entity.kind)?.[0] ?? 0).strength(0.11))
    .force('y', forceY<Node>((n) => centers.get(n.entity.kind)?.[1] ?? 0).strength(0.11))
    .alphaDecay(0.035)
    .stop()
}

export interface Box { x: number; y: number; w: number; h: number }
const overlaps = (a: Box, b: Box) => a.x < b.x + b.w && a.x + a.w > b.x && a.y < b.y + b.h && a.y + a.h > b.y

/**
 * Which labels to draw: biggest first, skipping any that would overlap one
 * already placed or a node other than its own. `always` are placed first and
 * never dropped (the focused entity, the hovered one). Runs every frame, so
 * boxes sit in a coarse grid and the search stops after a few times `limit`
 * tries: a tight bunch of nodes costs no more than a spread-out map.
 */
export function placeLabels(
  nodes: readonly { id: string; x: number; y: number; r: number; weight: number; width: number }[],
  { height = 14, gap = 4, limit = Infinity, always = [] as readonly string[], blocked = [] as readonly Box[] } = {},
): Map<string, Box> {
  const placed = new Map<string, Box>()
  const cell = 64
  const grid = new Map<string, { box: Box; owner?: string }[]>()
  const cells = (b: Box, visit: (key: string) => boolean | void) => {
    for (let gx = Math.floor(b.x / cell); gx <= Math.floor((b.x + b.w) / cell); gx++)
      for (let gy = Math.floor(b.y / cell); gy <= Math.floor((b.y + b.h) / cell); gy++) if (visit(`${gx}:${gy}`)) return true
    return false
  }
  const add = (box: Box, owner?: string) => cells(box, (key) => { const list = grid.get(key); if (list) list.push({ box, owner }); else grid.set(key, [{ box, owner }]) })
  const clashes = (box: Box, self: string) => cells(box, (key) => grid.get(key)?.some((o) => o.owner !== self && overlaps(o.box, box)))
  for (const b of blocked) add(b)
  for (const m of nodes) add({ x: m.x - m.r, y: m.y - m.r, w: m.r * 2, h: m.r * 2 }, m.id)
  const pinned = new Set(always)
  const order = [...nodes].sort((a, b) => Number(pinned.has(b.id)) - Number(pinned.has(a.id)) || b.weight - a.weight)
  let tries = 0
  for (const n of order) {
    const must = pinned.has(n.id)
    if (!must && (placed.size >= limit || tries >= limit * 4)) break
    tries++
    const box = { x: n.x - n.width / 2 - 3, y: n.y + n.r + gap, w: n.width + 6, h: height }
    // A label never clashes with its own node; it may with every other box.
    if (must || !clashes(box, n.id)) {
      placed.set(n.id, box)
      add(box, `label:${n.id}`)
    }
  }
  return placed
}

/**
 * Focus: the chosen entity in the middle and its strongest links on a ring
 * around it, grouped by kind of link. Returns target positions and each
 * neighbour's link label.
 */
export function focusRing(
  focus: string,
  links: readonly Link[],
  nodes: ReadonlyMap<string, Node>,
  center: [number, number],
  ring: number,
  max = 14,
): { targets: Map<string, [number, number]>; relation: Map<string, string> } {
  const relation = new Map<string, string>()
  for (const l of links) {
    const s = typeof l.source === 'string' ? l.source : l.source.id
    const t = typeof l.target === 'string' ? l.target : l.target.id
    if (s === focus && !relation.has(t)) relation.set(t, l.edge.relation_kind)
    else if (t === focus && !relation.has(s)) relation.set(s, l.edge.relation_kind)
  }
  const strongest = [...relation.keys()]
    .filter((id) => nodes.has(id))
    .sort((a, b) => (nodes.get(b)!.entity.item_count - nodes.get(a)!.entity.item_count) || a.localeCompare(b))
    .slice(0, max)
    .sort((a, b) => relation.get(a)!.localeCompare(relation.get(b)!) || a.localeCompare(b))
  const targets = new Map<string, [number, number]>([[focus, center]])
  strongest.forEach((id, i) => {
    const a = (i / strongest.length) * Math.PI * 2 - Math.PI / 2
    targets.set(id, [center[0] + Math.cos(a) * ring * 1.2, center[1] + Math.sin(a) * ring])
  })
  for (const id of relation.keys()) if (!targets.has(id)) relation.delete(id)
  return { targets, relation }
}

/** Neighbourhoods found in the links (Louvain), each named after its busiest member. */
export function neighbourhoods(entities: readonly Entity[], edges: readonly Edge[]): { of: Map<string, number>; names: string[] } {
  const graph = new Graph({ type: 'undirected', multi: false, allowSelfLoops: false })
  for (const e of entities) graph.mergeNode(e.id)
  for (const e of edges)
    if (graph.hasNode(e.source_entity_id) && graph.hasNode(e.target_entity_id) && e.source_entity_id !== e.target_entity_id)
      graph.mergeEdge(e.source_entity_id, e.target_entity_id)
  const raw = graph.size ? louvain(graph, { rng: seeded(7) }) : Object.fromEntries(entities.map((e, i) => [e.id, i]))
  // Renumber biggest first, so colours and order are stable for the same data.
  const members = new Map<number, Entity[]>()
  for (const e of entities) members.set(raw[e.id], [...(members.get(raw[e.id]) ?? []), e])
  const order = [...members.entries()].sort((a, b) => b[1].length - a[1].length || a[0] - b[0])
  const of = new Map<string, number>()
  const names: string[] = []
  order.forEach(([, list], index) => {
    names.push([...list].sort((a, b) => b.item_count - a.item_count)[0].canonical_name)
    for (const e of list) of.set(e.id, index)
  })
  return { of, names }
}
function seeded(seed: number) {
  let s = seed
  return () => ((s = (s * 16807) % 2147483647) - 1) / 2147483646
}

/** Timeline: x by when the entity last changed, oldest left; y spread by kind. */
export function timelineTargets(entities: readonly Entity[], kinds: readonly string[], width: number, height: number): Map<string, [number, number]> {
  const times = entities.map((e) => Date.parse(e.updated_at ?? '')).filter(Number.isFinite)
  const lo = Math.min(...times), hi = Math.max(...times)
  const targets = new Map<string, [number, number]>()
  for (const e of entities) {
    const t = Date.parse(e.updated_at ?? '')
    const x = Number.isFinite(t) && hi > lo ? ((t - lo) / (hi - lo) - 0.5) * width : 0
    const lane = kinds.indexOf(e.kind)
    const y = kinds.length > 1 ? (lane / (kinds.length - 1) - 0.5) * height : 0
    targets.set(e.id, [x, y])
  }
  return targets
}

/** Links learned per week, for the "as of" slider's histogram. */
export function weeklyCounts(edges: readonly Edge[], weeks = 26, now = Date.now()): { start: number; count: number }[] {
  const week = 7 * 86400000
  const buckets = Array.from({ length: weeks }, (_, i) => ({ start: now - (weeks - i) * week, count: 0 }))
  for (const e of edges) {
    const t = Date.parse(e.valid_from)
    if (!Number.isFinite(t)) continue
    const index = Math.floor((t - (now - weeks * week)) / week)
    if (index >= 0 && index < weeks) buckets[index].count++
    else if (index < 0) buckets[0].count++
  }
  return buckets
}
