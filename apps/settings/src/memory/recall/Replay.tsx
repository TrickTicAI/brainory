import { useState } from 'react'
import { extension, MemoryError } from '../client'
import { MutationStatus, useMutation } from '../mutation'
import type { PanelProps } from '../registry'
import { Failure, useResource } from '../resource'
import { Results } from './Results'
import { validRecall } from './client'
import type { RecallCase, Replay } from './types'
export function ReplayCase({
  client,
  caps,
  openItem,
  value,
}: Pick<PanelProps, 'client' | 'caps' | 'openItem'> & { value: RecallCase }) {
  const [id, setId] = useState(''),
    [previous, setPrevious] = useState(''),
    [approximate, setApproximate] = useState(false)
  const [comparison, setComparison] = useState<{
    added: string[]
    removed: string[]
    summary: string
    left?: Replay
    right?: Replay
  }>()
  const mutation = useMutation(client, () => setId(''))
  const replay = useResource(id, async (signal) => {
    if (!id) return undefined
    const data = (await client.request<Replay>(`/recall-replays/${encodeURIComponent(id)}`, signal)).data
    if (
      !data ||
      data.id !== id ||
      !['exact', 'approximate', 'unavailable'].includes(data.fidelity) ||
      (data.result && !validRecall(data.result))
    )
      throw new MemoryError('upstream_invalid_response')
    return data
  })
  const allowed = Boolean(
    caps.fence &&
      caps.fence.mode !== 'off' &&
      caps.scope.capabilities.includes('recall') &&
      value.allowed_actions?.includes('replay') &&
      !value.needs_review &&
      extension(caps, 'POST', '/recall-cases/{id}/replays') &&
      extension(caps, 'GET', '/recall-replays/{id}'),
  )
  const start = async () => {
    if (!allowed || !caps.fence) return
    setComparison(undefined)
    const reply = await mutation.run({
      method: 'POST',
      path: `/recall-cases/${encodeURIComponent(value.id)}/replays`,
      revision: value.revision,
      key: crypto.randomUUID(),
      fence: caps.fence,
      body: {
        case_revision: value.revision,
        purpose: 'recall_test',
        retrieval_only: true,
        accept_approximate: approximate,
        settings: value.settings,
        bounds: {
          items: Math.min(50, value.settings.limit),
          output_tokens: Math.min(16000, value.settings.token_budget),
          timeout_seconds: 30,
          model_calls: 2,
          concurrent_runs: 1,
          cost_ceiling: 0,
        },
      },
    })
    const next = (reply?.data as { id?: string })?.id
    if (typeof next === 'string') {
      if (replay.data?.status === 'completed') setPrevious(id)
      setId(next)
    }
  }
  const cancel = () => {
    if (!caps.fence || !replay.data || !replay.data.allowed_actions?.includes('cancel')) return
    void mutation
      .run({
        method: 'POST',
        path: `/recall-replays/${encodeURIComponent(id)}/cancel`,
        revision: replay.data.revision,
        key: crypto.randomUUID(),
        fence: caps.fence,
        body: { expected_revision: replay.data.revision },
      })
      .then(() => replay.refresh())
  }
  const compare = async () => {
    if (!caps.fence) return
    const result = await mutation.run({
      method: 'POST',
      path: '/recall-comparisons',
      key: crypto.randomUUID(),
      fence: caps.fence,
      body: { replay_ids: [previous, id], purpose: 'recall_test' },
    })
    const data = result?.data as typeof comparison
    if (
      data &&
      Array.isArray(data.added) &&
      Array.isArray(data.removed) &&
      data.added.length <= 100 &&
      data.removed.length <= 100 &&
      typeof data.summary === 'string' &&
      (!data.left?.result || validRecall(data.left.result)) &&
      (!data.right?.result || validRecall(data.right.result))
    )
      setComparison(data)
  }
  const running = replay.data && ['pending', 'running', 'queued'].includes(replay.data.status)
  return (
    <article aria-label="Case replay">
      <h4>Retrieval-only replay</h4>
      <p>
        Uses current permissions, policy and source availability. Maximum 50 items / 16,000 tokens / 30
        seconds / 2 model calls. Cost ceiling: zero; paid dispatch is refused. No tools, answers or production
        learning.
      </p>
      <label>
        <input type="checkbox" checked={approximate} onChange={(e) => setApproximate(e.target.checked)} />
        Accept explicitly reported approximate inputs for this zero-cost replay
      </label>
      <button type="button" className="st-btn sm"
        disabled={!allowed || mutation.pending || Boolean(running) || mutation.error !== undefined}
        onClick={() => void start()}
      >
        Replay reviewed case
      </button>
      {!allowed && (
        <p>
          Replay unavailable: verify capability, policy and reviewed expectations. Erased or revoked sources
          need renewed review and cannot be restored through replay.
        </p>
      )}
      {id && (
        <button type="button" className="st-btn sm" disabled={!extension(caps, 'GET', '/recall-replays/{id}')} onClick={replay.refresh}>
          Refresh replay status
        </button>
      )}
      {running && (
        <button type="button" className="st-btn sm"
          disabled={
            mutation.pending ||
            !extension(caps, 'POST', '/recall-replays/{id}/cancel') ||
            !replay.data?.allowed_actions?.includes('cancel')
          }
          onClick={cancel}
        >
          Cancel replay
        </button>
      )}
      {replay.error !== undefined && <Failure error={replay.error} retry={replay.refresh} />}
      {replay.data && (
        <>
          <p role="status">
            Replay {replay.data.status} · {replay.data.fidelity}. {replay.data.reason}
          </p>
          {replay.data.substitutions?.map((s, i) => (
            <p key={i}>Substitution: {s}</p>
          ))}
          <p>
            Latency {replay.data.latency_ms ?? 'unknown'} ms · cost {replay.data.cost?.status ?? 'unknown'}{' '}
            {replay.data.cost?.amount} {replay.data.cost?.currency}
          </p>
          {replay.data.fidelity !== 'unavailable' && replay.data.result && (
            <Results result={replay.data.result} openItem={openItem} />
          )}
        </>
      )}
      {previous && (
        <button type="button" className="st-btn sm"
          disabled={
            mutation.pending ||
            replay.data?.status !== 'completed' ||
            !extension(caps, 'POST', '/recall-comparisons')
          }
          onClick={() => void compare()}
        >
          Compare last two replays
        </button>
      )}
      {comparison && replay.data && replay.error === undefined && (
        <section>
          <h4>Replay comparison</h4>
          <p>{comparison.summary}</p>
          <p>Added evidence: {comparison.added.join(', ') || 'none'}</p>
          <p>Removed evidence: {comparison.removed.join(', ') || 'none'}</p>
          <div className="memory-evidence-grid">
            {(['left', 'right'] as const).map((side) => {
              const compared = comparison[side]
              return (
                <section key={side}>
                  <h4>{side === 'left' ? 'Earlier replay' : 'Later replay'}</h4>
                  {compared ? (
                    <>
                      <p>
                        {compared.fidelity} · latency {compared.latency_ms ?? 'unknown'} ms · cost{' '}
                        {compared.cost?.status ?? 'unknown'} {compared.cost?.amount}
                      </p>
                      {compared.fidelity !== 'unavailable' && compared.result ? (
                        <Results result={compared.result} openItem={openItem} />
                      ) : (
                        <p>Evidence unavailable for this comparison.</p>
                      )}
                    </>
                  ) : (
                    <p>Detailed provenance and ranking comparison unavailable from this authority.</p>
                  )}
                </section>
              )
            })}
          </div>
        </section>
      )}
      <MutationStatus mutation={mutation} client={client} />
    </article>
  )
}
