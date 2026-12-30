// Search results live only in the open view. Do not replace an Evidence excerpt
// with text from another page or sheet: those excerpts also feed research.
export type SearchHit = { label: string; excerpt: string; at?: number | string }

export function matchText(
  text: string,
  needle: string,
  label: string,
  at?: SearchHit['at'],
): SearchHit | undefined {
  const offset = text.toLowerCase().indexOf(needle)
  if (offset < 0) return
  const start = Math.max(0, offset - 22)
  const end = Math.min(text.length, offset + Math.min(needle.length, 60) + 32)
  const excerpt =
    (start ? '…' : '') + text.slice(start, end).replace(/\s+/g, ' ') + (end < text.length ? '…' : '')
  return { label, excerpt, at }
}
