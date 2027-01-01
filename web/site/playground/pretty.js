// Reindent JSON without rewriting numeric literals, escapes or duplicate keys.
// Leave other terminal output (including Markdown and JSON Lines) alone.
export function prettyJSON(text) {
  if (!/^\s*[[{]/.test(text)) return text
  try { JSON.parse(text) } catch { return text }
  let depth = 0
  const newline = () => '\n' + '  '.repeat(depth)
  const output = []
  for (const [token] of text.matchAll(/"(?:[^"\\]|\\.)*"|\{\s*\}|\[\s*\]|[^\s"{}[\],:]+|\S/g)) {
    switch (token) {
      case '{': case '[':
        if (++depth > 128) return text
        output.push(token, newline())
        break
      case '}': case ']':
        depth--
        output.push(newline(), token)
        break
      case ',': output.push(',', newline()); break
      case ':': output.push(': '); break
      default: output.push(token)
    }
  }
  return output.join('')
}
