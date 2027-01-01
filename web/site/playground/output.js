import {readFields} from './yaml.js'
export function frontMatter(body) {
  const parts = body.match(/^---\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)([\s\S]*)$/)
  if (!parts) return
  try { return {fields:readFields(parts[1]), prose:parts[2], source:parts[1]} }
  catch { return }
}

export function valueOfResponse(response) {
  const md = frontMatter(response.body)
  if (md) return md.fields
  try { return JSON.parse(response.body) } catch { return null }
}

// Keep preview text inert, including URLs and markup in user-supplied fields.
// Bind links to resources in this result. Never interpret arbitrary body text as a request.
function collectionLinks(fields, discovery, base) {
  const rows = Array.isArray(fields) ? fields : fields?.items
  const targets = new Map()
  if (!Array.isArray(rows)) return targets
  const encode = s => encodeURIComponent(s).replace(/[!'()*]/g,c=>'%'+c.charCodeAt(0).toString(16).toUpperCase())
  for (const row of rows) {
    const {id,rev,scope} = row?.id ?? {}
    if (scope != null || typeof id !== 'string' || id.split('/').some(k=>['','.','..','-'].includes(k))) continue
    const path = '/' + id.split('/').map(encode).join('/')
    const pin = !discovery && typeof rev === 'string' ? '?revision='+encode(rev) : ''
    targets.set(base+path.slice(1)+pin,{path:path+pin,id,rev:pin ? rev : undefined})
  }
  return targets
}
const plain = s=>s.replace(/\\([!-/:-@\[-\u0060{-~])/g,'$1')
export function renderProse(article, text, fields, discovery, follow, base='https://playground.invalid/') {
  const targets = collectionLinks(fields, discovery, base)
  let list
  for (const line of text.split('\n')) {
    if (!line.trim()) { list = undefined; continue }
    const bullet = /^[-*] /.test(line)
    const heading = /^#{1,6} /.test(line)
    if (!bullet) list = undefined
    if (bullet && !list) {
      list = document.createElement('ul')
      article.append(list)
    }
    const el = document.createElement(bullet ? 'li' : heading ? 'h3' : 'p')
    const content = line.replace(/^(?:[-*]|#{1,6}) /,'')
    const link = bullet && content.match(/^\[((?:\\.|[^\]\\])*)\]\((https?:\/\/[^)\s]+)\)(.*)$/)
    const target = link && targets.get(link[2])
    if (target && follow) {
      const anchor = document.createElement('a')
      anchor.textContent = plain(link[1])
      anchor.href = '#read'+target.path
      anchor.title = 'GET '+target.path
      anchor.onclick = event => {
        event.preventDefault()
        follow(target)
      }
      el.append(anchor,plain(link[3]))
      list.append(el)
      continue
    }
    for (const part of content.split(/(\*\*[^*]+\*\*|`[^`]+`|\[[^\]]+\]\(https?:\/\/[^)]*\))/g)) {
      if (part.startsWith('**') && part.endsWith('**')) {
        const bold = document.createElement('strong')
        bold.textContent = part.slice(2,-2)
        el.append(bold)
      } else if (part.startsWith('`') && part.endsWith('`')) {
        const code = document.createElement('code')
        code.textContent = part.slice(1,-1)
        el.append(code)
      } else el.append(part.replace(/\\([!-/:-@\[-`{-~])/g,'$1').replace(/^\[([^\]]+)\]\(https?:\/\/[^)]*\)$/, '$1'))
    }
    ;(list || article).append(el)
  }
}
