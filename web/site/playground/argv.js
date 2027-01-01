// Only turn a command line into argv. Option recognition and binding belong to the CLI.
export function argvFor(command) {
  const words = []
  let quote = '', word = '', started = false
  for (let i=0; i<command.length; i++) {
    const c = command[i]
    if (!quote && /\s/.test(c)) {
      if (started) words.push(word)
      word = ''
      started = false
      continue
    }
    started = true
    if (!quote && (c === '"' || c === "'")) quote = c
    else if (c === quote) quote = ''
    else if (c === '\\' && quote !== "'") {
      const next = command[++i]
      if (next === undefined) throw Error('Finish the escape at the end of the command.')
      if (quote && next !== '"' && next !== '\\') word += c
      word += next
    } else word += c
  }
  if (quote) throw Error('Close the quoted argument.')
  if (started) words.push(word)
  if (!['bd','bdp'].includes(words.shift())) throw Error('Start the command with bd or bdp.')
  return words
}
