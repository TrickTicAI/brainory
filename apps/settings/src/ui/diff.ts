/**
 * A word-level difference between two texts, for showing what a proposed
 * memory changes. Longest common subsequence over words; whitespace is kept
 * with the word before it. Long texts fall back to "all changed" to bound the
 * work (the table is n×m).
 */
export type Part = { kind: 'same' | 'added' | 'removed'; text: string }

const words = (text: string) => text.match(/\S+\s*/g) ?? []

export function wordDiff(before: string, after: string, limit = 600): Part[] {
  const a = words(before), b = words(after)
  if (a.length * b.length > limit * limit) return [{ kind: 'removed', text: before }, { kind: 'added', text: after }]
  const n = a.length, m = b.length
  const table: number[][] = Array.from({ length: n + 1 }, () => new Array<number>(m + 1).fill(0))
  const same = (i: number, j: number) => a[i].trim() === b[j].trim()
  for (let i = n - 1; i >= 0; i--)
    for (let j = m - 1; j >= 0; j--)
      table[i][j] = same(i, j) ? table[i + 1][j + 1] + 1 : Math.max(table[i + 1][j], table[i][j + 1])
  const parts: Part[] = []
  const push = (kind: Part['kind'], text: string) => {
    const last = parts.at(-1)
    if (last?.kind === kind) last.text += text
    else parts.push({ kind, text })
  }
  let i = 0, j = 0
  while (i < n && j < m) {
    if (same(i, j)) { push('same', b[j]); i++; j++ }
    else if (table[i + 1][j] >= table[i][j + 1]) push('removed', a[i++])
    else push('added', b[j++])
  }
  while (i < n) push('removed', a[i++])
  while (j < m) push('added', b[j++])
  return parts
}
