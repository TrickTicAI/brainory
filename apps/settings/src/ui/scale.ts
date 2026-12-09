/**
 * Small, pure helpers behind the charts: scales, nice ticks and paths. Kept
 * separate from the components so they are tested without a browser.
 */

/** A linear map from a domain to a range; a flat domain maps to the middle. */
export function linear(domain: [number, number], range: [number, number]) {
  const [d0, d1] = domain
  const [r0, r1] = range
  const span = d1 - d0
  return (value: number) => (span === 0 ? (r0 + r1) / 2 : r0 + ((value - d0) / span) * (r1 - r0))
}

/** The extent of finite values, or undefined when there are none. */
export function extent(values: readonly (number | null | undefined)[]): [number, number] | undefined {
  let lo = Infinity
  let hi = -Infinity
  for (const v of values) {
    if (typeof v !== 'number' || !Number.isFinite(v)) continue
    if (v < lo) lo = v
    if (v > hi) hi = v
  }
  return lo === Infinity ? undefined : [lo, hi]
}

/** Round a step to 1, 2 or 5 times a power of ten. */
function niceStep(raw: number) {
  const power = 10 ** Math.floor(Math.log10(raw))
  const unit = raw / power
  return (unit <= 1 ? 1 : unit <= 2 ? 2 : unit <= 5 ? 5 : 10) * power
}

/**
 * Ticks that cover [lo, hi] with about `count` round steps. The returned
 * domain is widened to the outer ticks so gridlines meet the plot's edges.
 */
export function niceTicks(lo: number, hi: number, count = 4): { ticks: number[]; domain: [number, number] } {
  if (!Number.isFinite(lo) || !Number.isFinite(hi)) return { ticks: [0], domain: [0, 1] }
  if (lo === hi) {
    const pad = lo === 0 ? 1 : Math.abs(lo) * 0.1
    lo -= pad
    hi += pad
  }
  const step = niceStep((hi - lo) / Math.max(1, count))
  const start = Math.floor(lo / step) * step
  const end = Math.ceil(hi / step) * step
  const ticks: number[] = []
  for (let t = start; t <= end + step / 2; t += step) ticks.push(Number(t.toFixed(10)))
  return { ticks, domain: [start, end] }
}

/** An SVG path through points; gaps (null) start a new segment. */
export function linePath(points: readonly ([number, number] | null)[]): string {
  let d = ''
  let open = false
  for (const p of points) {
    if (!p) {
      open = false
      continue
    }
    d += `${open ? 'L' : 'M'}${p[0].toFixed(1)},${p[1].toFixed(1)}`
    open = true
  }
  return d
}

/** Compact numbers for axes and tiles: 1,284 → "1.3k" past ten thousand. */
export function compact(value: number): string {
  const abs = Math.abs(value)
  if (abs >= 1_000_000) return `${(value / 1_000_000).toFixed(abs >= 10_000_000 ? 0 : 1)}M`
  if (abs >= 10_000) return `${(value / 1000).toFixed(abs >= 100_000 ? 0 : 1)}k`
  return Math.round(value).toLocaleString('en-US')
}

/** The index nearest to an x position among `n` evenly spaced points. */
export function nearestIndex(x: number, left: number, right: number, n: number) {
  if (n <= 1) return 0
  const t = (x - left) / (right - left)
  return Math.max(0, Math.min(n - 1, Math.round(t * (n - 1))))
}
