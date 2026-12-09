/**
 * The graph drawn on a canvas. d3-force (layout.ts) moves the entities; this
 * draws them, handles the pointer and keys, and animates only while something
 * moves: the layout settling, the camera, a focus change, or the dots that
 * travel along a focused entity's links. It stops when idle and while the tab
 * is hidden, and shows no motion with reduced motion.
 */
import { forwardRef, useEffect, useImperativeHandle, useMemo, useRef, useState } from 'react'
import type { Simulation } from 'd3-force'
import type { GraphData } from './types'
import { buildNodes, focusRing, kindCenters, kindSeries, neighbourhoods, placeLabels, simulation, timelineTargets, type Link, type Node } from './layout'

export interface Camera {
  x: number
  y: number
  zoom: number
}
export type GraphMode = 'map' | 'clusters' | 'timeline'
export interface CanvasHandle {
  zoom: (factor: number) => void
  fit: () => void
}
interface Props {
  data: GraphData
  kinds: readonly string[]
  hidden: ReadonlySet<string>
  mode: GraphMode
  /** Links learned after this moment are not drawn. */
  asOf?: number
  selected?: string
  select: (id: string | undefined) => void
  inspect: (id: string) => void
  initialCamera?: Camera
  cameraChanged?: (value: Camera) => void
  /** Space kept free on the right for the inspector, in screen pixels. */
  inset?: number
}

const reduced = () => typeof window.matchMedia === 'function' && window.matchMedia('(prefers-reduced-motion: reduce)').matches
/** A token colour (#rgb, #rrggbb, #rrggbbaa or rgb()) at an opacity, for canvas, which cannot mix colours. */
export function withAlpha(color: string, alpha: number): string {
  const c = color.trim()
  const hex = c.match(/^#([0-9a-f]{3,8})$/i)?.[1]
  if (hex) {
    const full = hex.length <= 4 ? [...hex].map((ch) => ch + ch).join('') : hex
    const [r, g, b] = [0, 2, 4].map((i) => parseInt(full.slice(i, i + 2), 16))
    return `rgba(${r}, ${g}, ${b}, ${alpha})`
  }
  const rgb = c.match(/^rgba?\(([^)]+)\)$/i)?.[1]?.split(/[ ,/]+/).filter(Boolean)
  return rgb ? `rgba(${rgb[0]}, ${rgb[1]}, ${rgb[2]}, ${alpha})` : c
}
const ease = (t: number) => 1 - Math.pow(1 - Math.min(1, Math.max(0, t)), 3)

function tokens() {
  const css = getComputedStyle(document.documentElement)
  const v = (name: string) => css.getPropertyValue(name).trim()
  return {
    bg: v('--bg'), text: v('--text'), muted: v('--text-muted'), faint: v('--text-faint'), accent: v('--accent'), border: v('--border-strong'),
    series: [1, 2, 3, 4, 5, 6, 7].map((i) => v(`--series-${i}`)),
    font: v('--font-ui') || 'system-ui, sans-serif',
  }
}

export const Canvas = forwardRef<CanvasHandle, Props>(function Canvas(
  { data, kinds, hidden, mode, asOf, selected, select, inspect, initialCamera, cameraChanged, inset = 0 },
  ref,
) {
  const wrap = useRef<HTMLDivElement>(null)
  const canvas = useRef<HTMLCanvasElement>(null)
  const [size, setSize] = useState({ w: 800, h: 600 })
  const [hover, setHover] = useState<string>()
  const [tip, setTip] = useState<{ x: number; y: number; text: string }>()
  const nodesById = useRef(new Map<string, Node>())
  const sim = useRef<Simulation<Node, Link> | undefined>(undefined)
  const camera = useRef<Camera>(initialCamera ?? { x: 0, y: 0, zoom: 1 })
  const cameraTarget = useRef<Camera | undefined>(undefined)
  const frame = useRef<number | undefined>(undefined)
  const focusStart = useRef(0)
  const colors = useRef(tokens())
  const widths = useRef(new Map<string, number>())
  /** Until the owner pans or zooms, the view keeps fitting the map as pages load in. */
  const moved = useRef(Boolean(initialCamera && (initialCamera.x || initialCamera.y || initialCamera.zoom !== 1)))
  const fittedOnce = useRef(false)
  const settleFrames = useRef(0)
  /** Layout steps still owed before the map is shown settled, run a few milliseconds per frame so the page never stalls. */
  const warm = useRef(0)
  const state = useRef({ hover, selected, mode, hidden, asOf, inset })
  state.current = { hover, selected, mode, hidden, asOf, inset }
  const sizeRef = useRef(size)
  sizeRef.current = size
  /** Links with their two ends resolved to the placed entities, rebuilt with the layout. */
  const drawn = useRef<Link[]>([])

  // Theme changes repaint with the new tokens.
  useEffect(() => {
    const observer = new MutationObserver(() => { colors.current = tokens(); widths.current.clear(); kick() })
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme-kind', 'data-theme'] })
    return () => observer.disconnect()
  }, [])

  useEffect(() => {
    const el = wrap.current
    if (!el || typeof ResizeObserver === 'undefined') return
    const observer = new ResizeObserver(([entry]) => setSize({ w: Math.max(200, entry.contentRect.width), h: Math.max(200, entry.contentRect.height) }))
    observer.observe(el)
    return () => observer.disconnect()
  }, [])

  const centers = useMemo(() => kindCenters(kinds, 900, 700), [kinds])
  const hoods = useMemo(() => (mode === 'clusters' ? neighbourhoods(data.entities, data.edges) : undefined), [mode, data])
  // The animation loop outlives renders: it reads what changes through this, never through its closure.
  const latest = useRef({ hoods, kinds })
  latest.current = { hoods, kinds }
  const links = useMemo<Link[]>(() => data.edges.map((edge) => ({ id: edge.id, edge, source: edge.source_entity_id, target: edge.target_entity_id })), [data.edges])

  // (Re)build the layout when the data or the layout mode changes; old positions are kept.
  useEffect(() => {
    const nodes = buildNodes(data.entities, nodesById.current, centers)
    nodesById.current = new Map(nodes.map((n) => [n.id, n]))
    drawn.current = links.flatMap((l) => {
      const source = nodesById.current.get(l.edge.source_entity_id), target = nodesById.current.get(l.edge.target_entity_id)
      return source && target ? [{ ...l, source, target }] : []
    })
    sim.current?.stop()
    if (mode === 'clusters' && hoods) {
      const count = hoods.names.length
      const byNode = new Map(data.entities.map((e) => {
        const index = hoods.of.get(e.id) ?? 0
        const a = (index / Math.max(1, count)) * Math.PI * 2 - Math.PI / 2
        const ring = count <= 1 ? 0 : 280
        return [e.id, [Math.cos(a) * ring * 1.2, Math.sin(a) * ring] as [number, number]]
      }))
      const s = simulation(nodes, links.map((l) => ({ ...l })), centers)
      s.force('x', null).force('y', null)
      s.force('cx', ((alpha: number) => {
        for (const n of nodes) { const t = byNode.get(n.id)!; n.vx = (n.vx ?? 0) + (t[0] - n.x) * 0.08 * alpha; n.vy = (n.vy ?? 0) + (t[1] - n.y) * 0.08 * alpha }
      }) as never)
      sim.current = s
    } else if (mode === 'timeline') {
      const targets = timelineTargets(data.entities, kinds, 1200, 520)
      const s = simulation(nodes, [], centers)
      s.force('link', null).force('charge', null).force('x', null).force('y', null)
      s.force('tx', ((alpha: number) => {
        for (const n of nodes) { const t = targets.get(n.id)!; n.vx = (n.vx ?? 0) + (t[0] - n.x) * 0.2 * alpha; n.vy = (n.vy ?? 0) + (t[1] - n.y) * 0.2 * alpha }
      }) as never)
      sim.current = s
    } else {
      sim.current = simulation(nodes, links.map((l) => ({ ...l })), centers)
    }
    // Most of the settling happens before the first frame; the rest is the visible "breathing in".
    const fresh = nodes.some((n) => n.vx === undefined)
    sim.current.alpha(fresh ? 1 : 0.5)
    // With reduced motion the map appears settled at once; otherwise it settles over the next frames.
    if (reduced()) for (let i = 0; i < 300; i++) sim.current.tick()
    else warm.current = fresh ? 160 : 0
    if (!moved.current && nodes.length) { fit(!fittedOnce.current); fittedOnce.current = true }
    kick()
    return () => { sim.current?.stop() }
  }, [data, mode, centers, hoods, links, kinds]) // eslint-disable-line react-hooks/exhaustive-deps

  // Focus glides into the middle of the free space; leaving focus fits the map again unless the owner moved it.
  useEffect(() => {
    focusStart.current = performance.now()
    const n = selected ? nodesById.current.get(selected) : undefined
    if (n) {
      const zoom = Math.max(camera.current.zoom, 0.9)
      const target = { zoom, x: (sizeRef.current.w - inset) / 2 - n.x * zoom, y: sizeRef.current.h / 2 - n.y * zoom }
      if (reduced()) camera.current = target
      else cameraTarget.current = target
    } else if (!moved.current && fittedOnce.current) fit()
    kick()
  }, [selected]) // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(() => {
    if (!moved.current && !state.current.selected && nodesById.current.size) fit(!fittedOnce.current)
    kick()
  }, [size.w, size.h]) // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(() => { kick() }, [hover, hidden, asOf, inset])

  const visible = (n: Node) => !state.current.hidden.has(n.entity.kind)
  const linkVisible = (l: Link) => {
    const s = l.source as Node, t = l.target as Node
    if (!s?.id || !t?.id || !visible(s) || !visible(t)) return false
    const at = Date.parse(l.edge.valid_from)
    return state.current.asOf === undefined || !Number.isFinite(at) || at <= state.current.asOf
  }

  function bounds(nodes: Node[]) {
    let x0 = Infinity, y0 = Infinity, x1 = -Infinity, y1 = -Infinity
    for (const n of nodes) { x0 = Math.min(x0, n.x - n.r); y0 = Math.min(y0, n.y - n.r); x1 = Math.max(x1, n.x + n.r); y1 = Math.max(y1, n.y + n.r + 18) }
    return x0 === Infinity ? { x0: -100, y0: -100, x1: 100, y1: 100 } : { x0, y0, x1, y1 }
  }
  function fit(now = false) {
    const nodes = [...nodesById.current.values()].filter(visible)
    const b = bounds(nodes)
    // The floating panels cover the left edge on wide screens; the map fits beside them.
    const left = sizeRef.current.w > 900 ? 300 : 0
    const top = 70
    const w = Math.max(1, sizeRef.current.w - state.current.inset - left), h = Math.max(1, sizeRef.current.h - top)
    const zoom = Math.max(0.2, Math.min(1.6, Math.min((w - 80) / (b.x1 - b.x0 || 1), (h - 70) / (b.y1 - b.y0 + 30 || 1))))
    const target = { zoom, x: left + w / 2 - ((b.x0 + b.x1) / 2) * zoom, y: top + h / 2 - ((b.y0 + b.y1) / 2) * zoom + 10 }
    if (now || reduced()) camera.current = target
    else cameraTarget.current = target
    kick()
  }
  function zoomBy(factor: number, cx = (sizeRef.current.w - state.current.inset) / 2, cy = sizeRef.current.h / 2) {
    const c = cameraTarget.current ?? camera.current
    const zoom = Math.max(0.2, Math.min(4, c.zoom * factor))
    const target = { zoom, x: cx - ((cx - c.x) / c.zoom) * zoom, y: cy - ((cy - c.y) / c.zoom) * zoom }
    if (reduced()) camera.current = target
    else cameraTarget.current = target
    kick()
  }
  useImperativeHandle(ref, () => ({ zoom: (f) => zoomBy(f), fit: () => fit() }))

  /** Where each node is drawn this frame: its layout position, or its place on the focus ring. */
  function positions(now: number) {
    const focus = state.current.selected && nodesById.current.has(state.current.selected) ? state.current.selected : undefined
    const out = new Map<string, [number, number]>()
    let ring: ReturnType<typeof focusRing> | undefined
    if (focus) {
      const f = nodesById.current.get(focus)!
      ring = focusRing(focus, drawn.current.filter(linkVisible), nodesById.current, [f.x, f.y], 210)
    }
    const k = focus ? ease((now - focusStart.current) / 800) : 1
    for (const n of nodesById.current.values()) {
      const t = ring?.targets.get(n.id)
      out.set(n.id, t ? [n.x + (t[0] - n.x) * (reduced() ? 1 : k), n.y + (t[1] - n.y) * (reduced() ? 1 : k)] : [n.x, n.y])
    }
    return { at: out, ring, focus, settling: Boolean(focus) && k < 1 }
  }

  function draw(now: number) {
    const el = canvas.current
    if (!el) return false
    const dpr = window.devicePixelRatio || 1
    if (el.width !== Math.round(sizeRef.current.w * dpr) || el.height !== Math.round(sizeRef.current.h * dpr)) {
      el.width = Math.round(sizeRef.current.w * dpr)
      el.height = Math.round(sizeRef.current.h * dpr)
    }
    const ctx = el.getContext('2d')
    if (!ctx) return false
    const c = colors.current
    const cam = camera.current
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0)
    ctx.clearRect(0, 0, sizeRef.current.w, sizeRef.current.h)
    ctx.save()
    ctx.translate(cam.x, cam.y)
    ctx.scale(cam.zoom, cam.zoom)
    const { at, ring, focus, settling } = positions(now)
    const nodes = [...nodesById.current.values()].filter(visible)
    const { hoods, kinds } = latest.current
    const colorOf = (n: Node) => (state.current.mode === 'clusters' && hoods ? c.series[(hoods.of.get(n.id) ?? 0) % 7] : c.series[kindSeries(n.entity.kind, kinds) - 1])
    const hoverId = state.current.hover

    // Soft areas: one halo per kind (or neighbourhood) at its members' middle.
    const areaLabels: { text: string; x: number; y: number }[] = []
    if (state.current.mode !== 'timeline') {
      const groups = new Map<string, { x: number; y: number; n: number; color: string; label: string }>()
      for (const n of nodes) {
        const key = state.current.mode === 'clusters' && hoods ? `h${hoods.of.get(n.id)}` : n.entity.kind
        const label = state.current.mode === 'clusters' && hoods ? hoods.names[hoods.of.get(n.id) ?? 0] : n.entity.kind
        const g = groups.get(key) ?? { x: 0, y: 0, n: 0, color: colorOf(n), label }
        const [x, y] = at.get(n.id)!
        g.x += x; g.y += y; g.n++
        groups.set(key, g)
      }
      for (const g of groups.values()) {
        if (g.n < 3) continue
        const x = g.x / g.n, y = g.y / g.n, r = 70 + Math.sqrt(g.n) * 22
        const grad = ctx.createRadialGradient(x, y, 0, x, y, r)
        grad.addColorStop(0, withAlpha(g.color, focus ? 0.06 : 0.16))
        grad.addColorStop(1, withAlpha(g.color, 0))
        ctx.fillStyle = grad
        ctx.beginPath(); ctx.arc(x, y, r, 0, Math.PI * 2); ctx.fill()
        if (!focus && cam.zoom > 0.3) areaLabels.push({ text: g.label.toUpperCase(), x, y: y - r * 0.9 })
      }
    }

    // Links: faint curves; lit when they touch the hovered or focused entity.
    for (const l of drawn.current) {
      if (!linkVisible(l)) continue
      const s = l.source as Node, t = l.target as Node
      const [ax, ay] = at.get(s.id)!, [bx, by] = at.get(t.id)!
      const lit = focus ? s.id === focus || t.id === focus : hoverId ? s.id === hoverId || t.id === hoverId : false
      if (focus && !lit) { ctx.globalAlpha = 0.05 } else ctx.globalAlpha = lit ? 0.85 : 0.16
      ctx.strokeStyle = lit ? c.accent : c.faint
      ctx.lineWidth = (lit ? 1.6 : 1) / Math.max(0.6, cam.zoom)
      const bend = focus && lit ? 0 : 0.1
      const mx = (ax + bx) / 2 + (ay - by) * bend, my = (ay + by) / 2 + (bx - ax) * bend
      ctx.beginPath(); ctx.moveTo(ax, ay); ctx.quadraticCurveTo(mx, my, bx, by); ctx.stroke()
      if (focus && lit && !reduced()) {
        const out = s.id === focus
        const phase = (now / 1600 + (s.id.length + t.id.length) * 0.137) % 1
        ctx.fillStyle = c.accent
        ctx.globalAlpha = 0.9
        for (const p of [phase, (phase + 0.5) % 1]) {
          const k = out ? p : 1 - p
          ctx.beginPath(); ctx.arc(ax + (bx - ax) * k, ay + (by - ay) * k, 2.2 / Math.max(0.7, cam.zoom), 0, Math.PI * 2); ctx.fill()
        }
      }
    }
    ctx.globalAlpha = 1

    // Entities: busiest drawn last; the focus and its ring on top.
    const order = nodes.slice().sort((a, b) => Number(ring?.targets.has(a.id)) - Number(ring?.targets.has(b.id)) || a.entity.item_count - b.entity.item_count)
    const glowFrom = order.length > 12 ? order[order.length - 8].entity.item_count : Infinity
    for (const n of order) {
      const [x, y] = at.get(n.id)!
      const inRing = Boolean(ring?.targets.has(n.id))
      const dim = focus ? !inRing : false
      const r = (n.id === focus ? n.r * 1.4 : inRing ? Math.max(n.r, 7) : n.r) * (n.id === hoverId ? 1.2 : 1)
      const color = colorOf(n)
      ctx.globalAlpha = dim ? 0.12 : 1
      if (!dim && !focus && n.entity.item_count >= glowFrom && !settling) { ctx.shadowColor = color; ctx.shadowBlur = 16 }
      ctx.fillStyle = color
      ctx.beginPath(); ctx.arc(x, y, r, 0, Math.PI * 2); ctx.fill()
      ctx.shadowBlur = 0
      ctx.lineWidth = 2 / Math.max(0.6, cam.zoom)
      ctx.strokeStyle = c.bg
      ctx.stroke()
      if (n.id === focus || n.id === state.current.selected) {
        ctx.strokeStyle = c.text; ctx.lineWidth = 2.5 / Math.max(0.6, cam.zoom)
        ctx.beginPath(); ctx.arc(x, y, r + 5, 0, Math.PI * 2); ctx.stroke()
      }
    }
    ctx.globalAlpha = 1

    // Labels that fit without overlapping; the focus ring always labelled, with its link kind.
    const fontSize = 11.5 / Math.max(0.75, cam.zoom)
    ctx.font = `500 ${fontSize}px ${c.font}`
    // Each name is measured once at 100px and scaled: the font size follows the zoom, so a
    // size-keyed cache would measure every label again on every frame of a zoom.
    const measure = (text: string) => {
      let w = widths.current.get(text)
      if (w === undefined) {
        ctx.font = `500 100px ${c.font}`
        w = ctx.measureText(text).width / 100
        ctx.font = `500 ${fontSize}px ${c.font}`
        widths.current.set(text, w)
      }
      return w * fontSize
    }
    const candidates = order
      .filter((n) => (focus ? ring?.targets.has(n.id) : true))
      .map((n) => { const [x, y] = at.get(n.id)!; return { id: n.id, x, y, r: n.r, weight: n.entity.item_count, width: measure(n.entity.canonical_name) } })
    const areaSize = 11 / Math.max(0.6, cam.zoom)
    ctx.font = `650 ${areaSize}px ${c.font}`
    const blocked = areaLabels.map((a) => { const w = ctx.measureText(a.text).width; return { x: a.x - w / 2 - 4, y: a.y - areaSize, w: w + 8, h: areaSize + 4 } })
    ctx.font = `500 ${fontSize}px ${c.font}`
    const labels = placeLabels(candidates, { height: fontSize + 3, limit: focus ? Infinity : Math.round(28 * Math.max(1, cam.zoom)), always: [focus, hoverId].filter(Boolean) as string[], blocked })
    ctx.textAlign = 'center'
    ctx.lineJoin = 'round'
    for (const [id, box] of labels) {
      const n = nodesById.current.get(id)!
      const tx = box.x + box.w / 2, ty = box.y + fontSize
      ctx.lineWidth = 4 / Math.max(0.6, cam.zoom)
      ctx.strokeStyle = c.bg
      ctx.font = `${id === focus || n.entity.item_count >= glowFrom ? 650 : 500} ${fontSize}px ${c.font}`
      ctx.strokeText(n.entity.canonical_name, tx, ty)
      ctx.fillStyle = c.text
      ctx.fillText(n.entity.canonical_name, tx, ty)
      const rel = ring?.relation.get(id)
      if (rel) {
        ctx.font = `500 ${fontSize * 0.9}px ${c.font}`
        ctx.fillStyle = c.accent
        ctx.strokeText(rel.replaceAll('_', ' '), tx, ty + fontSize + 1)
        ctx.fillText(rel.replaceAll('_', ' '), tx, ty + fontSize + 1)
      }
    }
    // Area names last, over everything, so dots never hide them.
    ctx.font = `650 ${11 / Math.max(0.6, cam.zoom)}px ${c.font}`
    ctx.textAlign = 'center'
    for (const a of areaLabels) {
      ctx.globalAlpha = 0.85
      ctx.lineWidth = 4 / Math.max(0.6, cam.zoom)
      ctx.strokeStyle = c.bg
      ctx.strokeText(a.text, a.x, a.y)
      ctx.fillStyle = c.muted
      ctx.fillText(a.text, a.x, a.y)
    }
    ctx.globalAlpha = 1
    ctx.restore()
    return settling || Boolean(focus && !reduced())
  }

  function loop(now: number) {
    frame.current = undefined
    let busy = false
    const s = sim.current
    if (s && s.alpha() > s.alphaMin()) {
      // One step a frame, plus owed steps while the frame has time left: they stop about
      // 6 ms after the frame began, which leaves room to draw within 16 ms.
      s.tick()
      while (warm.current > 0 && s.alpha() > s.alphaMin() && performance.now() - now < 6) { s.tick(); warm.current-- }
      busy = true
      // While the map grows the view follows it, and fits the finished map, unless the owner has taken the view.
      settleFrames.current++
      if (!moved.current && !state.current.selected && (settleFrames.current % 12 === 0 || s.alpha() <= s.alphaMin())) fit()
    }
    const target = cameraTarget.current
    if (target) {
      const cam = camera.current
      const k = 0.18
      camera.current = { x: cam.x + (target.x - cam.x) * k, y: cam.y + (target.y - cam.y) * k, zoom: cam.zoom + (target.zoom - cam.zoom) * k }
      if (Math.abs(target.zoom - camera.current.zoom) < 0.002 && Math.abs(target.x - camera.current.x) < 0.5 && Math.abs(target.y - camera.current.y) < 0.5) {
        camera.current = target
        cameraTarget.current = undefined
        cameraChanged?.(target)
      } else busy = true
    }
    if (draw(now)) busy = true
    wrap.current?.setAttribute('data-camera', JSON.stringify({ x: Math.round(camera.current.x), y: Math.round(camera.current.y), zoom: Number(camera.current.zoom.toFixed(3)) }))
    // Something during this frame may have asked for the next one already; one loop runs at a time.
    if (busy && !document.hidden && frame.current === undefined) frame.current = requestAnimationFrame(loop)
  }
  function kick() {
    if (frame.current === undefined && typeof requestAnimationFrame === 'function') frame.current = requestAnimationFrame(loop)
  }
  useEffect(() => {
    const wake = () => { if (!document.hidden) kick() }
    document.addEventListener('visibilitychange', wake)
    return () => {
      document.removeEventListener('visibilitychange', wake)
      if (frame.current !== undefined) cancelAnimationFrame(frame.current)
      frame.current = undefined
    }
  }, []) // eslint-disable-line react-hooks/exhaustive-deps

  /* ---------------------------------------------------------------- pointer */
  const world = (event: { clientX: number; clientY: number }) => {
    const box = canvas.current!.getBoundingClientRect()
    const cam = camera.current
    return { sx: event.clientX - box.left, sy: event.clientY - box.top, x: (event.clientX - box.left - cam.x) / cam.zoom, y: (event.clientY - box.top - cam.y) / cam.zoom }
  }
  const hit = (x: number, y: number) => {
    const { at } = positions(performance.now())
    let best: Node | undefined, bestD = Infinity
    for (const n of nodesById.current.values()) {
      if (!visible(n)) continue
      const [nx, ny] = at.get(n.id)!
      const d = Math.hypot(nx - x, ny - y)
      if (d < Math.max(n.r + 4, 9 / camera.current.zoom) && d < bestD) { best = n; bestD = d }
    }
    return best
  }
  const hitEdge = (x: number, y: number) => {
    const { at } = positions(performance.now())
    const tolerance = 5 / camera.current.zoom
    for (const l of drawn.current) {
      if (!linkVisible(l)) continue
      const [ax, ay] = at.get((l.source as Node).id)!, [bx, by] = at.get((l.target as Node).id)!
      const dx = bx - ax, dy = by - ay, len = dx * dx + dy * dy || 1
      const t = Math.max(0, Math.min(1, ((x - ax) * dx + (y - ay) * dy) / len))
      if (Math.hypot(ax + t * dx - x, ay + t * dy - y) < tolerance) return l
    }
    return undefined
  }
  const drag = useRef<{ x: number; y: number; cam: Camera; moved: boolean } | undefined>(undefined)
  return (
    <div ref={wrap} className="ui-graph-canvas">
      <canvas
        ref={canvas}
        style={{ width: size.w, height: size.h }}
        tabIndex={0}
        role="application"
        aria-roledescription="graph"
        aria-label={`Memory graph: ${data.entities.length} things and ${data.edges.length} links. Arrow keys move between linked things, Enter focuses, Escape steps back, plus and minus zoom, 0 fits. The List view shows the same as a table.`}
        onPointerDown={(e) => {
          drag.current = { x: e.clientX, y: e.clientY, cam: { ...camera.current }, moved: false }
          canvas.current?.setPointerCapture?.(e.pointerId)
        }}
        onPointerMove={(e) => {
          const d = drag.current
          if (d) {
            const dx = e.clientX - d.x, dy = e.clientY - d.y
            if (Math.abs(dx) + Math.abs(dy) > 3) d.moved = true
            if (d.moved) {
              cameraTarget.current = undefined
              camera.current = { ...d.cam, x: d.cam.x + dx, y: d.cam.y + dy }
              kick()
              return
            }
          }
          const p = world(e)
          const n = hit(p.x, p.y)
          setHover(n?.id)
          setTip(n ? { x: p.sx, y: p.sy, text: `${n.entity.canonical_name} · ${n.entity.kind} · ${n.entity.item_count} memories` } : undefined)
        }}
        onPointerUp={(e) => {
          const d = drag.current
          drag.current = undefined
          if (d?.moved) { moved.current = true; cameraChanged?.(camera.current); return }
          const p = world(e)
          const n = hit(p.x, p.y)
          if (n) select(n.id === selected ? undefined : n.id)
          else {
            const l = hitEdge(p.x, p.y)
            if (l) inspect(l.id)
            else if (selected) select(undefined)
          }
        }}
        onPointerLeave={() => { setHover(undefined); setTip(undefined) }}
        onWheel={(e) => {
          e.preventDefault()
          moved.current = true
          const p = world(e)
          zoomBy(e.deltaY < 0 ? 1.12 : 1 / 1.12, p.sx, p.sy)
        }}
        onKeyDown={(e) => {
          if (e.key === '+' || e.key === '=') { e.preventDefault(); zoomBy(1.2) }
          else if (e.key === '-') { e.preventDefault(); zoomBy(1 / 1.2) }
          else if (e.key === '0') { e.preventDefault(); fit() }
          else if (e.key.startsWith('Arrow')) {
            e.preventDefault()
            const nodes = [...nodesById.current.values()].filter(visible)
            if (!selected) { const top = nodes.sort((a, b) => b.entity.item_count - a.entity.item_count)[0]; if (top) select(top.id); return }
            const { at, ring } = positions(performance.now())
            const here = at.get(selected)!
            const pool = ring ? [...ring.targets.keys()].filter((id) => id !== selected) : nodes.map((n) => n.id).filter((id) => id !== selected)
            const dir = { ArrowRight: [1, 0], ArrowLeft: [-1, 0], ArrowUp: [0, -1], ArrowDown: [0, 1] }[e.key] as [number, number] | undefined
            if (!dir) return
            let best: string | undefined, bestScore = Infinity
            for (const id of pool) {
              const [x, y] = at.get(id)!
              const dx = x - here[0], dy = y - here[1]
              const along = dx * dir[0] + dy * dir[1]
              if (along <= 0) continue
              const score = Math.hypot(dx, dy) + Math.abs(dx * dir[1] - dy * dir[0]) * 2
              if (score < bestScore) { bestScore = score; best = id }
            }
            if (best) select(best)
          }
        }}
      />
      {tip && <div className="ui-graph-tip" style={{ left: tip.x + 14, top: tip.y + 14 }} role="status">{tip.text}</div>}
    </div>
  )
})
