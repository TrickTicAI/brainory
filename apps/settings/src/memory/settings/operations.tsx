import { useState } from 'react'
import { MemoryClient, MemoryError } from '../client'
import { MutationStatus, useMutation } from '../mutation'
import type { Capabilities } from '../types'

export interface Versioned {
  revision?: string | number
  allowed_actions?: string[]
}
export function available(caps: Capabilities, method: string, path: string) {
  return Boolean(
    caps.expires_at && caps.expires_at * 1000 > Date.now() && caps.operations.includes(`${method} ${path}`),
  )
}
export function permitted(
  caps: Capabilities,
  value: Versioned,
  action: string,
  method: string,
  source: string,
  coverageRequired = true,
) {
  return Boolean(
    caps.fence &&
      (!coverageRequired || caps.coverage_complete) &&
      !caps.scope.read_only &&
      (typeof value.revision === 'number'
        ? Number.isSafeInteger(value.revision) && value.revision >= 0
        : typeof value.revision === 'string' && value.revision.length > 0 && value.revision.length <= 128) &&
      value.allowed_actions?.includes(action) &&
      available(caps, method, source),
  )
}
export function checked<T>(value: T, valid: boolean): T {
  if (!valid) throw new MemoryError('upstream_invalid_response')
  return value
}
export function fresh(time?: string | null) {
  const age = Date.now() - Date.parse(time ?? '')
  return Number.isFinite(age) && age >= -60000 && age < 300000
}
export function Unavailable({ children }: { children?: React.ReactNode }) {
  return (
    <p role="status">
      {children ??
        'This memory service does not offer this yet. Nothing was changed.'}
    </p>
  )
}
/** Each operation retains its own feedback and exact retry key. Never echo an opaque response body. */
export function Action({
  client,
  caps,
  value,
  action,
  path,
  source,
  label,
  body = {},
  method = 'POST',
  disabled = false,
  coverageRequired = true,
  confirm,
  onDone,
  refresh,
}: {
  client: MemoryClient
  caps: Capabilities
  value: Versioned
  action: string
  path: string
  source: string
  label: string
  body?: unknown
  method?: 'POST' | 'PUT'
  disabled?: boolean
  coverageRequired?: boolean
  confirm?: string
  onDone?: (data: unknown) => void
  refresh: () => void
}) {
  const [reviewed, setReviewed] = useState(false)
  const mutation = useMutation(client, refresh, () => onDone?.(undefined))
  const allowed = permitted(caps, value, action, method, source, coverageRequired) && !disabled
  const run = async () => {
    if (!allowed || !caps.fence) return
    const result = await mutation.run({
      method,
      path,
      body,
      revision: value.revision,
      fence: caps.fence,
      key: crypto.randomUUID(),
    })
    if (result) setReviewed(false)
  }
  const unknown = mutation.error instanceof MemoryError && mutation.error.code === 'outcome_unknown'
  const response = mutation.reply?.data as
    | { job_id?: unknown; status?: unknown; command?: { id?: unknown; status?: unknown } }
    | undefined
  const reference = response?.command?.id ?? response?.job_id ?? mutation.reply?.receipt
  const status = response?.command?.status ?? response?.status
  const safeReference =
    typeof reference === 'string' && /^[a-zA-Z0-9_-]{1,128}$/.test(reference) ? reference : undefined
  const safeStatus =
    typeof status === 'string' &&
    /^(queued|pending|started|running|failed|completed|cancelled|succeeded|revoked)$/.test(status)
      ? status
      : undefined
  return (
    <div className="memory-operation">
      {confirm && reviewed && <p>{confirm}</p>}
      <button
        disabled={!allowed || mutation.pending || Boolean(mutation.error) || Boolean(mutation.reply)}
        onClick={() => (confirm && !reviewed ? setReviewed(true) : void run())}
      >
        {confirm && reviewed ? `Confirm ${label.toLowerCase()}` : label}
      </button>
      {reviewed && <button onClick={() => setReviewed(false)}>Keep current state</button>}
      <MutationStatus mutation={mutation} client={client} />
      {mutation.reply && (
        <p role="status">
          Request acknowledged{safeStatus ? `: ${safeStatus}` : ''}.{' '}
          {safeReference && <>Reference {safeReference}. </>}Refresh status to check completion.
        </p>
      )}
      {(mutation.error || mutation.reply) && (
        <button
          disabled={mutation.pending || unknown}
          onClick={() => {
            mutation.clear()
            refresh()
          }}
        >
          Refresh action status
        </button>
      )}
    </div>
  )
}
