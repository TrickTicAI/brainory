import { PlusIcon } from '../../icons'
import { Pill } from '../../kit'
import { CutoffBars, Meter } from '../../ui/charts'
import { KindTile } from '../../ui/parts'
import type { RecallResult, ScoredItem } from './types'

/** About four characters a token: a rough size for the budget bar, labelled as an estimate. */
export const estimateTokens = (item: Pick<ScoredItem, 'title' | 'content' | 'summary'>) =>
  Math.ceil(((item.title?.length ?? 0) + (item.content?.length ?? item.summary?.length ?? 0)) / 4)

/** How far reranking moved an item: its place by retrieval score against its final place. */
export function movement(items: readonly ScoredItem[]): (number | undefined)[] {
  const scored = items.map((item, index) => ({ index, score: item.retrieval_score }))
  if (scored.some((s) => typeof s.score !== 'number')) return items.map(() => undefined)
  const before = [...scored].sort((a, b) => (b.score as number) - (a.score as number)).map((s) => s.index)
  return items.map((_, index) => before.indexOf(index) - index)
}

export function Results({ result, openItem, budget, save }: { result: RecallResult; openItem: (id: string) => void; budget?: number; save?: () => void }) {
  const moves = movement(result.items)
  const tokens = result.items.map(estimateTokens)
  const used = tokens.reduce((s, t) => s + t, 0)
  const limit = result.effective_token_budget ?? budget ?? 8000
  // The best of what was sent and the best of what was left out, so the cutoff always has both sides.
  const score = (i: ScoredItem) => ({ name: i.title, value: i.relevance_score ?? i.rerank_score ?? 0 })
  const considered = [...result.items.map(score).sort((a, b) => b.value - a.value).slice(0, 10), ...result.rejected.map(score).sort((a, b) => b.value - a.value).slice(0, 6)]
  return (
    <section aria-label="Recall result" className="ui-page">
      <div className={`ui-strip ${result.items.length ? '' : 'warn'}`} role="status">
        <span className="ui-strip-words">
          <b>{result.items.length ? `${result.items.length} ${result.items.length === 1 ? 'memory' : 'memories'} would be recalled` : 'Nothing would be recalled'}</b>
          <span className="ui-muted"> · about {used.toLocaleString('en-US')} of {limit.toLocaleString('en-US')} tokens · {result.semantic_available ? 'meaning and words' : 'words only (meaning search unavailable)'}
            {result.rerank ? (result.rerank.applied ? ` · reordered by ${result.rerank.model ?? 'the ranking model'} in ${result.rerank.latency_ms} ms` : ` · not reordered: ${result.rerank.skipped_reason?.replaceAll('_', ' ') ?? 'not requested'}`) : ''}
          </span>
          {!result.items.length && <span className="ui-muted"> {result.empty_reason?.replaceAll('_', ' ') ?? 'No memory matched closely enough. Memory chose to say nothing rather than guess.'}</span>}
        </span>
        {save && <button type="button" className="st-btn sm" onClick={save}><PlusIcon size={13} />Save as a test question</button>}
      </div>
      <div className="ui-grid ui-split">
        <section className="st-card ui-list" aria-label="Would recall">
          <h3 className="ui-list-head">Would recall</h3>
          {result.items.map((i, index) => {
            const m = moves[index]
            return (
              <button type="button" key={i.id} className="ui-item" data-memory-id={i.id} onClick={() => openItem(i.id)}>
                <span className="ui-rank ui-mono">{index + 1}</span>
                <KindTile kind={i.kind} />
                <span className="ui-item-main">
                  <span className="ui-item-title">{i.title}</span>
                  <span className="ui-item-sub">{i.summary || i.content}</span>
                </span>
                {m !== undefined && <span className={`ui-move ui-mono ${m > 0 ? 'ui-up' : m < 0 ? 'ui-down' : 'ui-faint'}`} title="Places moved by reranking">{m > 0 ? `↑${m}` : m < 0 ? `↓${-m}` : '—'}</span>}
                <span className="ui-score-cell"><Meter value={i.relevance_score ?? 0} label={`Relevance ${i.relevance_score ?? 'unknown'}`} /></span>
                <span className="ui-mono ui-score-num">{typeof i.relevance_score === 'number' ? i.relevance_score.toFixed(2) : '—'}</span>
              </button>
            )
          })}
          {!result.items.length && <p className="ui-muted ui-pad">Nothing would be injected.</p>}
          {result.rejected.length > 0 && (
            <>
              <h3 className="ui-list-head">Considered, but left out</h3>
              {result.rejected.map((i) => (
                <button type="button" key={i.id} className="ui-item ui-item-dim" data-memory-id={i.id} onClick={() => openItem(i.id)}>
                  <KindTile kind={i.kind} />
                  <span className="ui-item-main"><span className="ui-item-title">{i.title}</span><span className="ui-item-sub">{i.summary || i.content}</span></span>
                  <span className="ui-mono ui-score-num">{typeof i.relevance_score === 'number' ? i.relevance_score.toFixed(2) : '—'}</span>
                </button>
              ))}
            </>
          )}
        </section>
        <div className="ui-grid">
          <section className="st-card ui-pad">
            <h3>Why these and not others</h3>
            <p className="ui-muted ui-small">Every memory that was considered, best first. Above the cutoff line is sent.</p>
            {considered.length ? <CutoffBars items={considered} cutoff={result.relevance_threshold} label="Relevance of each considered memory against the cutoff" />
              : <p className="ui-muted">Nothing was close enough to consider.</p>}
          </section>
          <section className="st-card ui-pad">
            <h3>Token budget</h3>
            <p className="ui-muted ui-small">About {used.toLocaleString('en-US')} of {limit.toLocaleString('en-US')} tokens, estimated from length.{result.effective_token_budget ? '' : ' The service did not confirm the budget it used.'}</p>
            <div className="ui-budget" role="img" aria-label={`About ${used} of ${limit} tokens used`}>
              {tokens.map((t, i) => <i key={i} className="ui-grow" style={{ width: `${(t / Math.max(limit, used)) * 100}%`, animationDelay: `${i * 40}ms` }} title={`${result.items[i].title}: about ${t} tokens`} />)}
            </div>
          </section>
          <details className="st-card ui-pad ui-more">
            <summary>How it was found</summary>
            <p className="ui-small">Mode {result.retriever_mode} · cutoff {result.relevance_threshold} · {result.semantic_available ? 'meaning search on' : 'meaning search unavailable'}</p>
            <p className="ui-small ui-muted">Retrieval {result.provenance?.retrieval_version ?? 'not reported'} · model {result.provenance?.model ?? 'not reported'} · space {result.provenance?.space ?? 'not reported'} · snapshot {result.provenance?.snapshot ?? 'not reported'}</p>
            {result.omissions?.length ? result.omissions.map((o, i) => (
              <div key={i} className="ui-inline ui-small">
                <Pill tone="off">left out</Pill>{o.reason}
                {o.evidence_id && <button type="button" className="st-btn sm ghost" data-memory-id={o.evidence_id} onClick={() => openItem(o.evidence_id!)}>Open authorized omission evidence</button>}
              </div>
            )) : <p className="ui-small ui-muted">No other explanation was given. Hidden or unavailable sources are never shown.</p>}
          </details>
        </div>
      </div>
    </section>
  )
}
