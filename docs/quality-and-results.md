# Quality and results

Memory that is never checked drifts: stale rules, duplicates and confident
mistakes get recalled again and again. Brainory measures itself in four
ways, all visible on the **Quality** page and through `tricktic-mem scorecard`.

## 1. Graded usefulness of every recall

Every automatic recall is recorded: which memories went to which session. When
the session ends, the Judge reads what happened and grades each recalled
memory once:

| Grade | Meaning |
| --- | --- |
| Helped | The session used it, and it was right. |
| Mixed | Partly useful, or useful but partly wrong. |
| Did not help | Irrelevant, or wrong. |
| Not enough evidence | The session does not show either way. Kept, but not counted. |

An agent's own `memory.mark_useful` mark beats the Judge's grade. Grades decide
what is archived (five independent "did not help", no "helped", thirty days
unused) and feed the scorecard's *Helping* score.

## 2. A fixed recall benchmark, run every week and every release

Once 20 recalls have a decisive grade (helped or did not help), the worker
freezes up to 200 of the newest as a versioned benchmark set. It then replays
the same questions once per release and once per week, and records:

| Measure | Meaning |
| --- | --- |
| Precision at 1 | How often the first result was a memory graded *helped* |
| Precision at 3 | Share of the top three results graded *helped* |
| Hit rate | Questions with at least one *helped* memory in the top three |
| Empty rate | Questions that returned nothing |
| Wrong in top three | Questions with a *did not help* memory in the top three |

Each run is compared with the previous run of the same set and labelled with
the release it ran on, so a change in recall quality shows up as a change
between releases. The replay uses a fixed, provider-free setting (word
matching and the release's own ranking rules, no Search or Ranking model) in a
read-only database transaction, so it costs nothing and changes nothing.
That makes it a test of the release's recall rules on your memory, not of the
Search and Ranking models you connected. The set never stores question text or
memory content, and erasing a source removes its questions.

## 3. An on/off comparison

Is memory worth having at all? Turn on the comparison on the Quality page and
a share of new sessions (10% by default) is randomly held out: they get no
automatic memory, though agents can still recall on purpose. Memory then
compares the tokens and exploration (file reads and searches) that sessions
used with and without automatic memory, over the last 30 days.

It reports *savings*, *worse*, *no difference* or *not enough data*, with a 95%
confidence interval and a 5% practical margin. It needs at least 30 finished
sessions in each group, and it stores only counts, never prompts or content.

## 4. The scorecard

A daily score from 0 to 10, with a target of 9, for each project and for your
whole account:

| Score | Weight | Built from |
| --- | --- | --- |
| Used | 30% | How often sessions receive memory |
| Helping | 45% | Graded usefulness and, when available, the on/off comparison |
| Looked after | 25% | Five daily care checks: memory size kept in bounds with evidence, live precision not getting worse, no old health alarms, recent audits or tuning, and recall cut-offs tuned |

A score with too little evidence shows "not available" and says why, rather
than a guess. Scores are saved each night, so the page also shows the change
over 1, 7 and 30 days.

![The Quality page's scorecard, on invented data](../screenshots/quality-light.png)

*The scorecard on the invented data the screenshots use, not real results.*

## Our results

We publish our own results here once there is enough evidence to mean
something: the first benchmark runs and at least a full week of graded
recalls. Until then there are no figures on this page, rather than early
numbers that would mislead.

When they appear, each figure will say what it measures, when it was read,
which release produced it and its limits: it is one person's memory across
their own projects, not a controlled study, and the benchmark uses the
provider-free setting described above.

---

▶ Watch Brainory being built on [YouTube: TrickTic](https://www.youtube.com/@TrickTicAI).
