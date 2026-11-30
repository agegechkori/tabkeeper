/**
 * How well `query` matches `text` as a fuzzy search: its characters in order, not necessarily
 * next to each other, case aside. Higher is better: characters next to each other, at the start
 * of a word, and early in the text. Undefined if they aren't all there, in order.
 */
export function fuzzyScore(query: string, text: string): number | undefined {
  const q = query.toLowerCase().replace(/\s+/g, '');
  if (!q) return 0;
  const t = text.toLowerCase();
  let score = 0;
  let from = 0;
  let previous = -2;
  for (const c of q) {
    const at = t.indexOf(c, from);
    if (at === -1) return undefined;
    score += 1;
    if (at === previous + 1) score += 4;
    if (at === 0 || /[^a-z0-9]/.test(t[at - 1]!)) score += 3;
    score -= Math.min(at - from, 10) * 0.1;
    previous = at;
    from = at + 1;
  }
  // A shorter text that matches as well is likelier the one meant.
  return score - t.length * 0.01;
}

/** The items whose `key` best matches `query`, best first, at most `limit`. */
export function fuzzyFind<T>(query: string, items: T[], key: (item: T) => string, limit: number): T[] {
  return items
    .map((item) => ({ item, score: fuzzyScore(query, key(item)) }))
    .filter((s): s is { item: T; score: number } => s.score !== undefined)
    .sort((a, b) => b.score - a.score)
    .slice(0, limit)
    .map((s) => s.item);
}
