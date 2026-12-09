import { extension } from '../client'
import { MutationStatus, useMutation } from '../mutation'
import type { PanelProps } from '../registry'
import type { Activity } from './types'
export function JobActions({
  work,
  refresh,
  client,
  caps,
}: { work: Activity; refresh: () => void } & Pick<PanelProps, 'client' | 'caps'>) {
  const mutation = useMutation(client, refresh)
  const allowed = (action: string) =>
    Boolean(
      work.job_id &&
      work.revision !== undefined &&
      caps.fence &&
      !caps.scope.read_only &&
      work.allowed_actions?.includes(action) &&
      extension(caps, 'POST', `/jobs/{id}/${action}`) &&
      (action !== 'retry' ||
        (caps.fence.mode === 'learn' &&
          !caps.fence.paused &&
          work.purpose === 'user' &&
          !/paused|excluded|policy|off_scope/.test(work.reason_code ?? ''))),
    )
  return (
    <div>
      <p>
        Job {work.job_id ? 'reference available' : 'reference not reported'}. Retry requires current policy
        eligibility; cancelled or excluded learning is never silently replayed.
      </p>
      {(['retry', 'cancel'] as const).map((action) => (
        <button
          key={action}
          disabled={
            !allowed(action) || mutation.pending || Boolean(mutation.error) || Boolean(mutation.reply)
          }
          onClick={() => {
            if (!caps.fence || !allowed(action)) return
            void mutation.run({
              method: 'POST',
              path: `/jobs/${encodeURIComponent(work.job_id!)}/${action}`,
              revision: work.revision,
              fence: caps.fence,
              key: crypto.randomUUID(),
              body: { expected_revision: work.revision },
            })
          }}
        >
          {action === 'retry' ? 'Retry work' : 'Cancel work'}
        </button>
      ))}
      {!allowed('retry') && !allowed('cancel') && (
        <p>
          Work actions unavailable: adapter support, revision, permission or policy eligibility is missing.
        </p>
      )}
      <MutationStatus mutation={mutation} client={client} />
    </div>
  )
}
