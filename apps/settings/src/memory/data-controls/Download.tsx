import { useEffect, useRef, useState } from 'react'
import { BASE, MemoryError, ROOT } from '../client'
import { Failure } from '../resource'
import type { PanelProps } from '../registry'
import { available, permitted } from '../settings/operations'
import type { DataJob } from './types'
/** No credential in the address or in browser storage. Fetch the bytes with the session, then immediately revoke the local URL. */
export async function download(
  client: PanelProps['client'],
  handle: string,
  expires: number,
  signal: AbortSignal,
) {
  if (!/^[a-zA-Z0-9_-]{1,128}$/.test(handle) || !Number.isFinite(expires) || expires * 1000 <= Date.now())
    throw new MemoryError('download_expired')
  const response = await fetch(`${BASE}/data/downloads/${handle}`, {
    signal,
    cache: 'no-store',
    credentials: 'same-origin',
    redirect: 'error',
    headers: {
      'X-Memory-Binding': client.binding ?? '',
      'X-Memory-Contract': 'ade.memory.facade.v1',
    },
  })
  if (!response.ok)
    throw new MemoryError(
      response.status === 410
        ? 'download_expired'
        : response.status === 403
          ? 'download_revoked'
          : 'unavailable',
      response.status,
    )
  if (Number(response.headers.get('content-length')) > 256 * 1024 * 1024)
    throw new MemoryError('upstream_invalid_response')
  if (
    !response.body ||
    !['application/octet-stream', 'application/zip', 'application/gzip'].includes(
      response.headers.get('content-type')?.split(';')[0] ?? '',
    )
  )
    throw new MemoryError('upstream_invalid_response')
  const reader = response.body.getReader(),
    chunks: Uint8Array<ArrayBuffer>[] = []
  let size = 0
  try {
    while (true) {
      const { done, value } = await reader.read()
      if (signal.aborted) throw new MemoryError('unavailable')
      if (done) break
      size += value.byteLength
      // Facade contract limits bundles to 256 MiB. Never build an unbounded browser blob.
      if (size > 256 * 1024 * 1024) throw new MemoryError('upstream_invalid_response')
      chunks.push(new Uint8Array(value))
    }
  } finally {
    await reader.cancel().catch(() => {})
  }
  return new Blob(chunks, { type: 'application/octet-stream' })
}
export function Download({ job, refresh, ...props }: PanelProps & { job: DataJob; refresh: () => void }) {
  const { caps, client } = props
  const active = useRef<AbortController | undefined>(undefined)
  const [state, setState] = useState<{ busy: boolean; error?: unknown; done?: boolean }>({ busy: false })
  useEffect(() => () => active.current?.abort(), [])
  const allowed =
    job.operation === 'export' &&
    job.state === 'completed' &&
    !job.download_revoked &&
    (job.download_expires_at ?? 0) * 1000 > Date.now() &&
    available(caps, 'GET', `${ROOT}/data/downloads/{handle}`) &&
    permitted(caps, job, 'download', 'POST', `${ROOT}/data/exports/{id}/download`)
  const run = async () => {
    if (!allowed || !caps.fence || state.busy) return
    const controller = new AbortController()
    active.current = controller
    setState({ busy: true })
    try {
      const path = `/data/exports/${encodeURIComponent(job.id)}/download`
      const reply = await client.request<{ handle: string; expires_at: number }>(path, controller.signal, {
        path,
        method: 'POST',
        readOnly: true,
        fence: caps.fence,
        revision: job.revision,
        key: crypto.randomUUID(),
        body: {},
      })
      const blob = await download(
        client,
        reply.data.handle,
        reply.data.expires_at,
        AbortSignal.any([controller.signal, AbortSignal.timeout(900000)]),
      )
      if (controller.signal.aborted) return
      const url = URL.createObjectURL(blob),
        a = document.createElement('a')
      try {
        a.href = url
        a.download = `memory-export-${job.id}.memory-export`
        a.click()
      } finally {
        setTimeout(() => URL.revokeObjectURL(url), 1000)
      }
      setState({ busy: false, done: true })
    } catch (error) {
      if (!controller.signal.aborted) setState({ busy: false, error })
    }
  }
  return (
    <div>
      <p>
        Download:{' '}
        {job.download_revoked
          ? 'revoked'
          : job.download_expires_at
            ? `expires ${new Date(job.download_expires_at * 1000).toLocaleString()}`
            : 'not available'}
        . Authentication is required for every download.
      </p>
      <button disabled={!allowed || state.busy} onClick={() => void run()}>
        {state.busy ? 'Downloading…' : 'Download export'}
      </button>
      {state.error !== undefined && <Failure error={state.error} retry={refresh} />}
      {state.done && <p role="status">Export downloaded.</p>}
    </div>
  )
}
