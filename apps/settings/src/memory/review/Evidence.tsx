import { When } from '../../ui/parts'
import type { Detail, Source } from '../types'

const SOURCE_WORDS: Record<string, string> = {
  session: 'Agent session', manual: 'Added by you', commit: 'Commit', document: 'Document', review: 'Review', import: 'Imported', capture: 'Captured work',
}

/** Where a memory came from and who decided on it, as one timeline. */
export function Evidence({ sources, reviews }: { sources: Source[]; reviews: Detail['reviews'] }) {
  return (
    <div className="ui-timeline" aria-label="Source evidence">
      {sources.length === 0 && reviews.length === 0 && <p className="ui-muted ui-small">No source is recorded for this memory.</p>}
      {sources.map((source) => (
        <div key={source.id}>
          <span className="ui-kind ui-dot-kind" aria-hidden="true">●</span>
          <div className="ui-item-main">
            <b className="ui-small">{SOURCE_WORDS[source.type] ?? source.type} · <span className="ui-mono">{source.source_id}</span></b>
            {source.evidence_note && <span className="ui-muted ui-small">{source.evidence_note}</span>}
            <span className="ui-faint ui-small">{source.excerpt_ref ?? 'Source reference unavailable'} · <When at={source.created_at} /></span>
          </div>
        </div>
      ))}
      {reviews.map((review) => (
        <div key={review.id}>
          <span className="ui-kind ui-dot-kind review" aria-hidden="true">✓</span>
          <div className="ui-item-main">
            <b className="ui-small">{review.decision.charAt(0).toUpperCase() + review.decision.slice(1)}</b>
            {review.notes && <span className="ui-muted ui-small">{review.notes}</span>}
            <span className="ui-faint ui-small"><When at={review.created_at} /></span>
          </div>
        </div>
      ))}
    </div>
  )
}
