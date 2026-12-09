/**
 * Charts drawn as plain SVG. Every colour is a theme token (`--series-n`,
 * `--accent`, …), lines and bars draw in once, and every chart with a plot
 * has a hover layer and a table view, so identity never rests on colour.
 */
import { useEffect, useId, useMemo, useRef, useState, type ReactNode } from 'react'
import { compact, extent, linePath, linear, nearestIndex, niceTicks } from './scale'

export interface Series {
  name: string
  /** A CSS colour, normally `var(--series-n)`. */
  color: string
  values: readonly (number | null)[]
  area?: boolean
}

/** A small trend line with a soft fill; no axes. */
export function Sparkline({ values, color = 'var(--accent)', height = 36, label }: {
  values: readonly (number | null)[]
  color?: string
  height?: number
  label?: string
}) {
  const id = useId().replace(/:/g, '')
  const width = 220
  const range = extent(values)
  if (!range || values.length < 2) return <svg className="ui-spark" viewBox={`0 0 ${width} ${height}`} aria-hidden="true" />
  const x = linear([0, values.length - 1], [2, width - 4])
  const y = linear(range, [height - 4, 6])
  const points = values.map((v, i) => (v == null ? null : ([x(i), y(v)] as [number, number])))
  const d = linePath(points)
  const last = [...points].reverse().find(Boolean)
  return (
    <svg className="ui-spark" viewBox={`0 0 ${width} ${height}`} preserveAspectRatio="none" role={label ? 'img' : undefined} aria-label={label} aria-hidden={label ? undefined : true}>
      <defs>
        <linearGradient id={`s${id}`} x1="0" y1="0" x2="0" y2="1">
          <stop offset="0" stopColor={color} stopOpacity=".28" />
          <stop offset="1" stopColor={color} stopOpacity="0" />
        </linearGradient>
      </defs>
      <path className="ui-fade" d={`${d}L${(width - 4).toFixed(1)},${height}L2,${height}Z`} fill={`url(#s${id})`} />
      <path className="ui-draw" d={d} pathLength={1} fill="none" stroke={color} strokeWidth="2" vectorEffect="non-scaling-stroke" strokeLinejoin="round" />
      {last && <circle cx={last[0]} cy={last[1]} r="3" fill={color} className="ui-fade" />}
    </svg>
  )
}

/**
 * The plot's drawn width, so axis text stays its real size at any width
 * (a fixed viewBox would scale the text with the chart).
 */
function usePlotWidth(fallback = 640) {
  const box = useRef<HTMLDivElement>(null)
  const [width, setWidth] = useState(fallback)
  useEffect(() => {
    const element = box.current
    if (!element || typeof ResizeObserver === 'undefined') return
    const observer = new ResizeObserver(([entry]) => {
      const next = Math.round(entry.contentRect.width)
      if (next > 0) setWidth(next)
    })
    observer.observe(element)
    return () => observer.disconnect()
  }, [])
  return [box, width] as const
}
/** Which axis labels to draw: the newest always, then evenly spaced back, about one per 90px. */
const labelled = (i: number, n: number, width: number) => (n - 1 - i) % Math.max(1, Math.ceil(n / Math.max(2, Math.floor(width / 90)))) === 0

/** A frame that offers the same numbers as a table. */
function ChartFrame({ title, legend, table, children }: { title: string; legend?: ReactNode; table: ReactNode; children: ReactNode }) {
  const [asTable, setAsTable] = useState(false)
  return (
    <figure className="ui-chart" aria-label={title}>
      <div className="ui-chart-head">
        {legend ?? <span />}
        <button type="button" className="ui-chart-toggle" aria-pressed={asTable} onClick={() => setAsTable((v) => !v)}>
          {asTable ? 'Chart' : 'Table'}
        </button>
      </div>
      {asTable ? <div className="ui-chart-table">{table}</div> : children}
    </figure>
  )
}

export function Legend({ series }: { series: readonly { name: string; color: string }[] }) {
  if (series.length < 2) return <span />
  return (
    <ul className="ui-legend">
      {series.map((s) => (
        <li key={s.name}><i style={{ background: s.color }} />{s.name}</li>
      ))}
    </ul>
  )
}

/**
 * Lines over shared x labels. One y axis only; a target draws as a dashed
 * line. Hovering shows a crosshair with every series' value at that point.
 */
export function LineChart({ title, labels, series, height = 220, min, max, target, format = compact }: {
  title: string
  labels: readonly string[]
  series: readonly Series[]
  height?: number
  min?: number
  max?: number
  target?: { value: number; label: string }
  format?: (value: number) => string
}) {
  const [box, width] = usePlotWidth()
  const pad = { l: 40, r: 14, t: 12, b: 24 }
  const ref = useRef<SVGSVGElement>(null)
  const [hover, setHover] = useState<number>()
  const all = series.flatMap((s) => s.values)
  const range = extent([...all, ...(target ? [target.value] : [])]) ?? [0, 1]
  const { ticks, domain } = niceTicks(min ?? range[0], max ?? range[1], 4)
  const lo = min ?? domain[0], hi = max ?? domain[1]
  const n = labels.length
  const x = linear([0, Math.max(1, n - 1)], [pad.l, width - pad.r])
  const y = linear([lo, hi], [height - pad.b, pad.t])
  const move = (event: React.PointerEvent) => {
    const box = ref.current?.getBoundingClientRect()
    if (!box) return
    const px = ((event.clientX - box.left) / box.width) * width
    setHover(nearestIndex(px, pad.l, width - pad.r, n))
  }
  const table = (
    <table className="st-table">
      <thead><tr><th scope="col">Point</th>{series.map((s) => <th key={s.name} scope="col">{s.name}</th>)}</tr></thead>
      <tbody>{labels.map((l, i) => <tr key={i}><th scope="row">{l}</th>{series.map((s) => <td key={s.name}>{s.values[i] == null ? '—' : format(s.values[i]!)}</td>)}</tr>)}</tbody>
    </table>
  )
  return (
    <ChartFrame title={title} legend={<Legend series={series} />} table={table}>
      <div className="ui-plot" ref={box}>
        <svg ref={ref} viewBox={`0 0 ${width} ${height}`} width="100%" role="img" aria-label={title} onPointerMove={move} onPointerLeave={() => setHover(undefined)}>
          {ticks.filter((t) => t >= lo && t <= hi).map((t) => (
            <g key={t}>
              <line className="ui-gridline" x1={pad.l} x2={width - pad.r} y1={y(t)} y2={y(t)} />
              <text className="ui-axis" x={pad.l - 8} y={y(t) + 4} textAnchor="end">{format(t)}</text>
            </g>
          ))}
          {labels.map((l, i) => labelled(i, n, width) && (
            <text key={i} className="ui-axis" x={x(i)} y={height - 6} textAnchor="middle">{l}</text>
          ))}
          {target && (
            <g>
              <line x1={pad.l} x2={width - pad.r} y1={y(target.value)} y2={y(target.value)} stroke="var(--success)" strokeWidth="1.5" strokeDasharray="5 5" />
              <text x={width - pad.r} y={y(target.value) - 6} textAnchor="end" className="ui-axis" style={{ fill: 'var(--success)' }}>{target.label}</text>
            </g>
          )}
          {series.map((s) => {
            const pts = s.values.map((v, i) => (v == null ? null : ([x(i), y(v)] as [number, number])))
            const d = linePath(pts)
            const lastIndex = s.values.length - 1 - [...s.values].reverse().findIndex((v) => v != null)
            return (
              <g key={s.name}>
                {s.area && <path className="ui-fade" d={`${d}L${x(lastIndex)},${height - pad.b}L${pad.l},${height - pad.b}Z`} fill={s.color} fillOpacity=".12" />}
                <path className="ui-draw" d={d} pathLength={1} fill="none" stroke={s.color} strokeWidth="2" strokeLinejoin="round" />
                {s.values[lastIndex] != null && <circle cx={x(lastIndex)} cy={y(s.values[lastIndex]!)} r="4" fill={s.color} stroke="var(--bg-elevated)" strokeWidth="2" />}
              </g>
            )
          })}
          {hover !== undefined && (
            <g pointerEvents="none">
              <line x1={x(hover)} x2={x(hover)} y1={pad.t} y2={height - pad.b} stroke="var(--border-strong)" />
              {series.map((s) => s.values[hover] != null && <circle key={s.name} cx={x(hover)} cy={y(s.values[hover]!)} r="4.5" fill={s.color} stroke="var(--bg-elevated)" strokeWidth="2" />)}
            </g>
          )}
        </svg>
        {hover !== undefined && (
          <div className="ui-tip" style={{ left: `${(x(hover) / width) * 100}%` }} role="status">
            <b>{labels[hover]}</b>
            {series.map((s) => <span key={s.name}><i style={{ background: s.color }} />{s.name} {s.values[hover] == null ? '—' : format(s.values[hover]!)}</span>)}
          </div>
        )}
      </div>
    </ChartFrame>
  )
}

/** Bars stacked by series per label, with a 2px surface gap between segments. */
export function StackedBars({ title, labels, series, height = 220, format = compact }: {
  title: string
  labels: readonly string[]
  series: readonly Series[]
  height?: number
  format?: (value: number) => string
}) {
  const [box, width] = usePlotWidth()
  const pad = { l: 40, r: 8, t: 10, b: 24 }
  const [hover, setHover] = useState<number>()
  const totals = labels.map((_, i) => series.reduce((sum, s) => sum + (s.values[i] ?? 0), 0))
  const { ticks, domain } = niceTicks(0, Math.max(1, ...totals), 4)
  const y = linear([0, domain[1]], [height - pad.b, pad.t])
  const slot = (width - pad.l - pad.r) / Math.max(1, labels.length)
  const barW = Math.max(4, Math.min(34, slot - 8))
  const table = (
    <table className="st-table">
      <thead><tr><th scope="col">Day</th>{series.map((s) => <th key={s.name} scope="col">{s.name}</th>)}<th scope="col">Total</th></tr></thead>
      <tbody>{labels.map((l, i) => <tr key={i}><th scope="row">{l}</th>{series.map((s) => <td key={s.name}>{format(s.values[i] ?? 0)}</td>)}<td>{format(totals[i])}</td></tr>)}</tbody>
    </table>
  )
  return (
    <ChartFrame title={title} legend={<Legend series={series} />} table={table}>
      <div className="ui-plot" ref={box}>
        <svg viewBox={`0 0 ${width} ${height}`} width="100%" role="img" aria-label={title} onPointerLeave={() => setHover(undefined)}>
          {ticks.map((t) => (
            <g key={t}>
              <line className="ui-gridline" x1={pad.l} x2={width - pad.r} y1={y(t)} y2={y(t)} />
              <text className="ui-axis" x={pad.l - 8} y={y(t) + 4} textAnchor="end">{format(t)}</text>
            </g>
          ))}
          {labels.map((label, i) => {
            const cx = pad.l + slot * i + slot / 2
            let acc = 0
            return (
              <g key={i} onPointerEnter={() => setHover(i)} opacity={hover === undefined || hover === i ? 1 : 0.55}>
                <rect x={cx - slot / 2} y={pad.t} width={slot} height={height - pad.t - pad.b} fill="transparent" />
                {series.map((s, k) => {
                  const v = s.values[i] ?? 0
                  const y0 = y(acc), y1 = y(acc + v)
                  acc += v
                  const top = k === series.length - 1 || series.slice(k + 1).every((r) => !(r.values[i] ?? 0))
                  const h = Math.max(0, y0 - y1 - (k ? 2 : 0))
                  return h > 0 && <rect key={s.name} className="ui-rise" style={{ animationDelay: `${i * 18}ms` }} x={cx - barW / 2} y={y1} width={barW} height={h} rx={top ? 4 : 1} fill={s.color} />
                })}
                {labelled(i, labels.length, width) && <text className="ui-axis" x={cx} y={height - 6} textAnchor="middle">{label}</text>}
              </g>
            )
          })}
        </svg>
        {hover !== undefined && (
          <div className="ui-tip" style={{ left: `${((pad.l + slot * hover + slot / 2) / width) * 100}%` }} role="status">
            <b>{labels[hover]} · {format(totals[hover])}</b>
            {series.map((s) => <span key={s.name}><i style={{ background: s.color }} />{s.name} {format(s.values[hover] ?? 0)}</span>)}
          </div>
        )}
      </div>
    </ChartFrame>
  )
}

/** A score ring: value out of `max`, with a marker at the target. */
export function Ring({ value, max, target, size = 168, stroke = 14, caption }: {
  value: number | null
  max: number
  target?: number
  size?: number
  stroke?: number
  caption?: string
}) {
  const id = useId().replace(/:/g, '')
  const r = (size - stroke) / 2
  const c = 2 * Math.PI * r
  const f = value == null ? 0 : Math.max(0, Math.min(1, value / max))
  const angle = target == null ? 0 : (target / max) * 2 * Math.PI - Math.PI / 2
  const label = value == null ? 'No score yet' : `${value.toFixed(1)} of ${max}${target != null ? `, target ${target}` : ''}`
  return (
    <svg className="ui-ring" width={size} height={size} viewBox={`0 0 ${size} ${size}`} role="img" aria-label={label}>
      <defs>
        <linearGradient id={`r${id}`} x1="0" y1="0" x2="1" y2="1">
          <stop offset="0" stopColor="var(--accent)" />
          <stop offset="1" stopColor="var(--series-7)" />
        </linearGradient>
      </defs>
      <circle cx={size / 2} cy={size / 2} r={r} fill="none" stroke="var(--bg-hover)" strokeWidth={stroke} />
      <circle className="ui-ring-fill" cx={size / 2} cy={size / 2} r={r} fill="none" stroke={`url(#r${id})`} strokeWidth={stroke} strokeLinecap="round"
        transform={`rotate(-90 ${size / 2} ${size / 2})`} strokeDasharray={c} strokeDashoffset={c * (1 - f)} style={{ ['--c' as string]: c }} />
      {target != null && <circle cx={size / 2 + Math.cos(angle) * r} cy={size / 2 + Math.sin(angle) * r} r={stroke / 2.6} fill="var(--bg-elevated)" stroke="var(--success)" strokeWidth="2.5" />}
      <text x="50%" y="48%" textAnchor="middle" className="ui-ring-value" style={{ fontSize: size * 0.24 }}>{value == null ? '—' : value.toFixed(1)}</text>
      <text x="50%" y="64%" textAnchor="middle" className="ui-ring-caption" style={{ fontSize: Math.max(9, size * 0.072) }}>{caption ?? (target != null ? `of ${max} · target ${target}` : `of ${max}`)}</text>
    </svg>
  )
}

/** Parts of a whole, with the headline in the middle. */
export function Donut({ parts, size = 150, stroke = 22, headline, caption }: {
  parts: readonly { name: string; value: number; color: string }[]
  size?: number
  stroke?: number
  headline: string
  caption: string
}) {
  const r = (size - stroke) / 2
  const c = 2 * Math.PI * r
  const total = parts.reduce((s, p) => s + p.value, 0) || 1
  let offset = 0
  return (
    <svg className="ui-fade" width={size} height={size} viewBox={`0 0 ${size} ${size}`} role="img" aria-label={`${headline} ${caption}: ${parts.map((p) => `${p.name} ${p.value}`).join(', ')}`}>
      <circle cx={size / 2} cy={size / 2} r={r} fill="none" stroke="var(--bg-hover)" strokeWidth={stroke} />
      {parts.map((p) => {
        const len = (p.value / total) * c
        const el = <circle key={p.name} cx={size / 2} cy={size / 2} r={r} fill="none" stroke={p.color} strokeWidth={stroke}
          strokeDasharray={`${Math.max(0, len - 2)} ${c}`} strokeDashoffset={-offset} transform={`rotate(-90 ${size / 2} ${size / 2})`} />
        offset += len
        return el
      })}
      <text x="50%" y="48%" textAnchor="middle" className="ui-ring-value" style={{ fontSize: size * 0.18 }}>{headline}</text>
      <text x="50%" y="62%" textAnchor="middle" className="ui-ring-caption" style={{ fontSize: 11 }}>{caption}</text>
    </svg>
  )
}

/** A thin bar for a share of a whole. */
export function Meter({ value, color, label }: { value: number; color?: string; label: string }) {
  const pct = Math.max(0, Math.min(1, value)) * 100
  return (
    <span className="ui-meter" role="meter" aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(pct)} aria-label={label}>
      <i style={{ width: `${pct}%`, background: color }} />
    </span>
  )
}

/** A stat with its sparkline: label, big number, change. */
export function StatTile({ label, value, delta, tone, trend, color }: {
  label: string
  value: ReactNode
  delta?: ReactNode
  tone?: 'up' | 'down'
  trend?: readonly (number | null)[]
  color?: string
}) {
  return (
    <section className="st-card ui-stat">
      <div className="ui-stat-label">{label}</div>
      <div className="ui-stat-value">{value}</div>
      {delta && <div className={`ui-stat-delta ${tone ?? ''}`}>{delta}</div>}
      {trend && trend.length > 1 && <Sparkline values={trend} color={color} />}
    </section>
  )
}

/** Ranked horizontal bars against a cutoff line: above is kept, below is left out. */
export function CutoffBars({ items, cutoff, label }: { items: readonly { name: string; value: number }[]; cutoff: number; label: string }) {
  const width = 380
  const row = 22
  const top = Math.max(1, ...items.map((i) => i.value), cutoff)
  const x = linear([0, top], [24, width - 46])
  const h = items.length * row + 12
  return (
    <svg viewBox={`0 0 ${width} ${h}`} width="100%" role="img" aria-label={label}>
      {items.map((item, i) => {
        const kept = item.value >= cutoff
        return (
          <g key={i} className="ui-fade" style={{ animationDelay: `${i * 40}ms` }}>
            <title>{`${item.name}: ${item.value.toFixed(2)}${kept ? ' (sent)' : ' (left out)'}`}</title>
            <text className="ui-axis mono" x="0" y={i * row + 15}>{String(i + 1).padStart(2, ' ')}</text>
            <rect className="ui-grow" x={x(0)} y={i * row + 4} width={Math.max(2, x(item.value) - x(0))} height="14" rx="4" fill={kept ? 'var(--accent)' : 'var(--border-strong)'} />
            <text className="ui-axis" x={x(item.value) + 6} y={i * row + 15}>{item.value.toFixed(2)}</text>
          </g>
        )
      })}
      <line x1={x(cutoff)} x2={x(cutoff)} y1="0" y2={h - 6} stroke="var(--warn)" strokeWidth="1.5" strokeDasharray="4 3" />
      <text x={x(cutoff) + 4} y={h - 1} className="ui-axis" style={{ fill: 'var(--warn)' }}>cutoff {cutoff.toFixed(2)}</text>
    </svg>
  )
}

/** Small multiples of hours: rows of squares, darker when busier. */
export function HeatStrip({ rows, columns, label }: {
  rows: readonly { name: string; values: readonly number[]; alert?: readonly boolean[] }[]
  columns: readonly string[]
  label: string
}) {
  const peak = Math.max(1, ...rows.flatMap((r) => r.values))
  return (
    <div className="ui-heat" role="table" aria-label={label} style={{ gridTemplateColumns: `minmax(64px, auto) repeat(${columns.length}, minmax(6px, 1fr))` }}>
      {rows.map((r) => (
        <div key={r.name} role="row" className="ui-heat-row">
          <span role="rowheader">{r.name}</span>
          {r.values.map((v, i) => (
            <i key={i} role="cell" title={`${r.name} · ${columns[i]} · ${v}`} aria-label={`${columns[i]}: ${v}${r.alert?.[i] ? ', slow or failed' : ''}`}
              style={{ background: r.alert?.[i] ? 'var(--warn)' : `color-mix(in srgb, var(--accent) ${Math.round(8 + (v / peak) * 82)}%, var(--bg-hover))` }} />
          ))}
        </div>
      ))}
      <div className="ui-heat-row" aria-hidden="true">
        <span />
        {columns.map((c, i) => <b key={i}>{i % 6 === 0 ? c : ''}</b>)}
      </div>
    </div>
  )
}

/** Memoise a series so charts do not re-draw on unrelated renders. */
export const useSeries = (make: () => Series[], deps: unknown[]) => useMemo(make, deps) // eslint-disable-line react-hooks/exhaustive-deps
