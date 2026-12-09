/** Numbers, money and times as the pages print them. */

const MINUTE = 60_000
const HOUR = 60 * MINUTE
const DAY = 24 * HOUR

export const count = (value: number) => value.toLocaleString('en-US')

/** Metered cost; null means every call was flat-rate (a subscription). */
export function money(value: number | null): string {
  if (value === null) return 'Included'
  if (value > 0 && value < 0.01) return 'under $0.01'
  return `$${value.toFixed(2)}`
}

export function shortDate(iso: string): string {
  return new Date(iso).toLocaleDateString('en-GB', { day: 'numeric', month: 'short', year: 'numeric', timeZone: 'UTC' })
}

/** A time of day on the viewer's own clock, for something that ends soon. */
export function clockTime(iso: string): string {
  return new Date(iso).toLocaleTimeString('en-GB', { hour: '2-digit', minute: '2-digit' })
}

export function dayLabel(date: string, now: number): string {
  const today = new Date(now).toISOString().slice(0, 10)
  if (date === today) return 'Today'
  if (date === new Date(now - DAY).toISOString().slice(0, 10)) return 'Yesterday'
  return new Date(`${date}T00:00:00Z`).toLocaleDateString('en-GB', { weekday: 'short', day: 'numeric', month: 'short', timeZone: 'UTC' })
}

/** The last `days` UTC days, today first. */
export function lastDays(days: number, now: number): string[] {
  return Array.from({ length: days }, (_, index) => new Date(now - index * DAY).toISOString().slice(0, 10))
}

export function relativeTime(iso: string, now: number): string {
  const age = now - new Date(iso).getTime()
  if (age < MINUTE) return 'just now'
  if (age < HOUR) return `${Math.floor(age / MINUTE)} min ago`
  if (age < DAY) return `${Math.floor(age / HOUR)} h ago`
  if (age < 2 * DAY) return 'yesterday'
  if (age < 30 * DAY) return `${Math.floor(age / DAY)} days ago`
  return shortDate(iso)
}

const rate = (usd: number) => usd === 0 ? '$0' : usd < 0.01 ? `$${usd.toFixed(4)}` : `$${usd.toFixed(2)}`

/** A model's list price per million tokens, as the provider reports it. */
export function price(listed: { input_usd: number; output_usd: number } | undefined, flatRate: boolean): string {
  if (flatRate) return 'included in the subscription'
  if (!listed) return 'at a price the provider does not list'
  if (listed.output_usd === 0) return `${rate(listed.input_usd)} per million tokens`
  return `${rate(listed.input_usd)} per million tokens in, ${rate(listed.output_usd)} out`
}

/** Two letters for an account's badge: OpenRouter is OR, Gemini GE, Claude subscription CS. */
export function accountInitials(name: string): string {
  const fixed: Record<string, string> = { 'Claude subscription': 'CS', 'Codex subscription': 'CX' }
  if (fixed[name]) return fixed[name]
  const words = name.replace(/ subscription$/i, '').split(/\s+/)
  if (words.length > 1) return words.map(word => word[0]).join('').slice(0, 2).toUpperCase()
  const capitals = words[0].replace(/[^A-Z]/g, '')
  return capitals.length >= 2 ? capitals.slice(0, 2) : words[0].slice(0, 2).toUpperCase()
}
