// Immutable, content-free evidence. Do not join historical AI grades to today's
// samples: their owner authorization, redaction and retention can differ.
const evidence = 'https://github.com/TrickTicAI/brainory/blob/fee944aea461bda49601b50176a2d2c47ab7d358/docs/ops/'
export function HistoricalGraderReview() {
  return <aside aria-label="Historical AI review">
    <h4>Historical AI review</h4>
    <p>The <a href={evidence + 'ex-87-ai-sample-review-2026-10-30.md'} target="_blank" rel="noopener noreferrer">30 October 2026 review: 87 case IDs and AI assessments</a> covers 20 cases per project and seven personal cases. Reviewer: AI, Codex, gpt-6.1-sol (codex-cli 0.165.0). Original machine verdicts were withheld from the reviewer.</p>
    <p>The report records the rubric and selection limits. These are AI assessments, not owner grades. A match to the samples below is unverified; independent daily precision remains unavailable. Missing outcome evidence means cannot tell.</p>
    <p>The separate <a href={evidence + 'ex-87-automatic-memory.md#remaining-grader-and-replay-proof'} target="_blank" rel="noopener noreferrer">240-case audit</a> measures historical agreement, not daily precision.</p>
  </aside>
}
