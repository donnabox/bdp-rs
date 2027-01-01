import {refresh} from './tree.js'
import {connections,readLive} from './remote.js?v=routes2'
function browse(reset=false,captured) {
  if (targets.active && !captured) return browseLive(reset)

  refresh(session,add,id=>attempt(()=>{
    const cmd=(id.startsWith('-')?'bdp show --target=':'bdp show ')+(/^[a-zA-Z0-9_./-]+$/.test(id)?id:JSON.stringify(id))
    run(cmd)
    if(!matchMedia('(max-width:850px)').matches) $('command').focus({preventScroll:true})
    if(matchMedia('(max-width:850px)').matches) $('command').scrollIntoView({block:'start'})
  }), reset,captured)
}
document.getElementById('refresh').onclick=()=>attempt(()=>browse())
import {prettyJSON} from './pretty.js'
import {argvFor} from './argv.js'
import {frontMatter, renderProse, valueOfResponse} from './output.js?v=cooked1'
import {examples} from './requests.js'
import {wire, commit, checkVersion} from './contract.js'

// A private build can provide a standalone Rust adapter instead.
const {createSession} = await import('./session.js?v=connect1')

const session = createSession()
const targets=connections(session)
const $ = id => document.getElementById(id)
const node = (tag, text, name='') => {
  const el = document.createElement(tag)
  el.textContent = text
  el.className = name
  return el
}
const json = 'application/json'
const md = 'text/markdown'
const id = 'policies/code-flow'
const show = 'bdp show ' + id
const history = []
function prepare() {
  const recipes = $('recipes')
  if (session.install) { recipes.parentElement.hidden = true; return }
  const options = targets.active ? ['/', '/-/capabilities','/-/list','/-/types','/-/operations'].map(path=>({
    name:path,method:'GET',path,headers:{Accept:json,'BDP-Version':wire},body:''
  })) : examples(history.filter(item=>!item.target))
  recipes.replaceChildren(new Option('Prepare an HTTP request…',''))
  for (const [i,req] of options.entries()) recipes.add(new Option(req.method+'   '+req.name, String(i)))
  recipes.onchange = () => {
    if (!recipes.value) return
    const req = options[recipes.value]
    loadRequest(req)
    $('origin').textContent='Draft'
    $('answer').replaceChildren(node('pre','Press Send to see the response.'))
    $('status').textContent=''
    selected = null
    for (const el of $('log').children) el.removeAttribute('aria-current')
    $('hint').textContent = req.name === 'Commit Delete' ?
      'Send retires the test policy. Its first revision remains readable.' :
      'You can edit this request before sending it.'
  }
  if (targets.active) {
    $('hint').textContent='Anonymous GET · Paths are relative to the connected mount.'
    return
  }
  const has = name => options.some(req=>req.name===name)
  $('hint').textContent = !has('Core List') ? 'Choose Operations and press Send to discover installed Calls.' :
    has('Create a test policy') ? 'Try Core List, or create a test policy to unlock Update and Delete.' :
    has('Commit Delete') ? 'Preview complete. Inspect the response before selecting Commit Delete.' :
    has('Preview Delete') ? 'Edit the test policy or preview its deletion. Only a preview unlocks the commit example.' :
    'Compare the history with the first revision after deletion.'
}
let requestTarget, selected, raw, initialRev, initialExchange, lessons
const mode = $('mode')
mode.href = 'https://github.com/gastownhall/bdp/tree/' + commit + '/specs'
mode.title = 'Open the stamped playground specification'
function message(text, style) {
  $('transcript').append(node('div',text.replace(/\r?\n$/,''),style))
  $('screen').scrollTop = $('screen').scrollHeight
}
function writeHeaders(headers) {
  $('headers').value = Object.entries(headers).map(([k,v]) => k + ': ' + v).join('\n')
  $('headers').rows = Math.max(2, Object.keys(headers).length)
}
function readHeaders() {
  const headers = Object.create(null)
  for (const line of $('headers').value.split('\n')) {
    if (!line.trim()) continue
    const colon = line.indexOf(':')
    const name = line.slice(0,colon).trim()
    if (colon < 1 || !/^[\w-]+$/.test(name) || Object.keys(headers).some(k=>k.toLowerCase() === name.toLowerCase()))
      throw Error('Use one Name: value per header, without duplicates.')
    headers[name] = line.slice(colon+1).trim()
  }
  return headers
}
function setHeader(name, value) {
  const headers = readHeaders()
  for (const k of Object.keys(headers)) if (k.toLowerCase() === name.toLowerCase()) delete headers[k]
  if (value) headers[name] = value
  writeHeaders(headers)
}
function isMarkdown(response) {
  return response?.headers['Content-Type']?.split(';')[0].trim().toLowerCase() === md
}
function preview(answer,markdown,request,terminal,target) {
    const {fields, prose, source} = markdown
    const ref = fields?.$bdp?.id
    // Documentation is a preview only. Keep about in the wire front matter.
    const member = ['BeadType','Type','Operation'].includes(fields?.type) && ref
    const about = member && typeof fields.about === 'string' ? fields.about : ''
    const text = fields?.$bdp?.bodyProperty !== undefined ? prose : prose || about
    const title = typeof fields?.title === 'string' ? fields.title :
      about && typeof fields.memberName === 'string' ? fields.memberName : ''
    const doc = fields?.type === 'PackageDefinition' && fields.document
    const details = node('details','')
    details.className = 'frontmatter'
    details.open = !text && !title && !doc
    details.append(node('summary','Front matter'),node('pre',source))
    answer.append(details)
    if (text || title) {
      const article = node('article','')
      if (ref) article.append(node('code', ref.id + (ref.rev ? '@'+ref.rev : '')))
      if (title) article.append(node('h3', title))
      const discovery = ['/-/types','/-/operations'].includes(request.path.split('?')[0])
      renderProse(article,text,fields,discovery,({path,id,rev})=>attempt(()=>{
        if (terminal) {
          const operand = id + (rev ? "@"+rev : "")
          const arg = /^[a-zA-Z0-9_./@-]+$/.test(operand) ? operand : JSON.stringify(operand)
          if (target && target.base!==targets.active?.base && targets.find(target.name)!==target.base)
            throw Error('The saved remote has changed.')
          const scope=target?.base===targets.active?.base?'':'-R '+(target?.name ?? 'sandbox')+' '
          run("bdp "+scope+"show " + (arg.startsWith("-") ? "--target=" : "") + arg)
          $("command").focus({preventScroll:true})
          return
        }
        const request={method:'GET',path,headers:{Accept:md,'BDP-Version':wire}}
        if (target) return fetchLive(request,'Link',target)
        add({request,response:session.request(request)},'Link',true,null)
        for(const leaf of document.querySelectorAll('#tree button'))
          leaf.setAttribute('aria-current',String(leaf.title===id))
        answer.tabIndex=-1
        answer.focus({preventScroll:true})
      }),target?.base)
      answer.append(article)
    }
    if (typeof doc === 'string') answer.append(node('pre',doc))
}
function terminalOutput(result,argv,target) {
  const last = result.exchanges.at(-1)
  const explicit = argv.some((arg,i)=>arg==='--output-format=markdown' ||
    (arg==='--output-format' && argv[i+1]==='markdown'))
  const markdown = !result.exit && !explicit && isMarkdown(last?.response) && frontMatter(result.stdout)
  if (!markdown) {
    message(prettyJSON(result.stdout || result.stderr),result.exit ? 'error' : '')
    return
  }
  const rendered = node('div','','rendered')
  preview(rendered,markdown,last.request,true,target)
  $('transcript').append(rendered)
  followPrompt()
}
function draw() {
  if (!selected) return
  const {status,headers,body} = selected.response
  $('status').textContent = status
  $('status').className = status >= 400 ? 'error' : ''
  $('raw').setAttribute('aria-pressed',raw)
  $('view').setAttribute('aria-pressed',!raw)
  const answer = $('answer')
  answer.replaceChildren()
  answer.scrollTop = 0
  if (raw) {
    answer.append(node('pre',Object.entries(headers).map(x=>x.join(': ')).join('\n') + '\n\n' + body))
    return
  }
  const markdown = isMarkdown(selected.response) && frontMatter(body)
  if (markdown) {
    preview(answer,markdown,selected.request,false,selected.target)
  } else {
    const output = prettyJSON(body)
    let data
    try { data = JSON.parse(body) } catch {}
    if (Array.isArray(data) && body.length > 16000 && data.every(row=>row?.id?.id)) {
      const count = node('small', data.length + ' records · Expand to inspect each one.')
      answer.append(count)
      if (selected.request.path === '/-/operations') {
        answer.append(node('p','The installed catalog includes all Core declarations. This session runs Show, List, Create, Update and Delete Calls.'))
      }
      // Top-level objects start at exactly two spaces in the formatted array.
      const records = output.slice(2,-2).split(/,\n(?=  \{)/)
      if (records.length !== data.length) {
        answer.append(node('pre',output))
        return
      }
      for (const [i,row] of data.entries()) {
        const details = node('details','')
        details.append(node('summary', row.id.id))
        details.ontoggle = () => {
          if (details.open && details.children.length === 1)
            details.append(node('pre',records[i].replace(/^  /gm,'')))
        }
        answer.append(details)
      }
      return
    }
    answer.append(node('pre',output))
  }
}
function select(item) {
  selected = item
  raw = isMarkdown(item.response)
  loadRequest(item.request,item.target)
  $('origin').textContent = item.from + ' · #' + item.num + (item.target?.base!==targets.active?.base?' · '+(item.target?.name ?? 'sandbox'):'')
  for (const el of $('log').children) el.setAttribute('aria-current', el.dataset.num === String(item.num))
  prepare()
  if (item.request.method === 'POST' && item.from === 'CLI')
    $('hint').textContent = 'Compare the typed arguments with your command. Sending again repeats this request.'
  if (item.target?.base!==targets.active?.base)
    $('hint').textContent='Send targets '+(item.target?.base ?? 'browser://sandbox/')+'. The terminal connection is unchanged.'
  draw()
}
function loadRequest({method,path,headers,body},target=targets.active) {
  requestTarget=target
  $('method').disabled=!!target
  $('method').value = method
  $('path').value = path
  $('body').value = prettyJSON(body || '')
  $('body').rows = Math.min(14,Math.max(7,$('body').value.split('\n').length))
  $('payload').hidden = method === 'GET'
  writeHeaders(headers)
}
function add(exchange, from, showNow=true, target=targets.active) {
  // Negotiation can fail before a response version is selected.
  const {status,headers,body} = exchange.response
  const refused = (status === 400 || status === 406) &&
    !Object.keys(headers).some(k=>k.toLowerCase()==='bdp-version') &&
    headers['Content-Type']?.startsWith('application/problem+json') &&
    JSON.parse(body).code === (status === 406 ? 'unsupported-version' : 'invalid-parameter')
  if (!refused) {
    const version = checkVersion(headers)
    if (!targets.active && !history.length) mode.textContent = (session.install ? 'Local simulator' : 'Rust / WebAssembly') + ' · ' + version
  }
  if (from === 'CLI') {
    const req = exchange.request
    const discovery = req.method === 'GET' && req.path === '/' &&
      !Object.keys(req.headers).some(k=>k.toLowerCase()==='bdp-version')
    if (!discovery) checkVersion(req.headers)
  }
  const item = {...exchange,from,target,num:history.length + 1}
  history.push(item)
  const {method,path} = item.request
  const entry = node('button','','entry')
  entry.dataset.num = item.num
  entry.append(node('small','#'+item.num),node('strong',method),node('span',path),node('small',target?.base===targets.active?.base?from:target?.name ?? 'sandbox'),
    node('b',item.response.status,item.response.status >= 400 ? 'error' : ''))
  entry.onclick = () => select(item)
  $('log').prepend(entry)
  $('log').scrollTop = 0
  $('count').textContent = history.length + ' recorded'
  if (showNow) select(item)
  if (!targets.active && method==='POST' && status>=200 && status<300 && /\/(create|update|delete)\/-\/call$/.test(path)) browse()
  return item
}
const commandHistory = []
let cursor = 0
let draft = ''
function run(command) {
  if (busy) return
  if (/https?:\/\/[^\s/]*@|https?:\/\/[^\s]*[?#]/i.test(command)) {
    message('Use a service URL without credentials, query or fragment.','error')
    return
  }
  if (command && commandHistory.at(-1)!==command) commandHistory.push(command)
  prompt('')
  if (!command) {message('$','prompt');return}
  message('$ ' + command,'prompt')
  let argv,target
  try { ({argv,target}=targets.route(argvFor(command))) } catch (e) { message(e.message,'error'); return }
  if (['connect','remote','disconnect'].includes(argv[0])) return pending(async()=>{
    const result=await targets.manage(argv)
    if (result.switch) await switchView(result)
    else message(result.text)
  })
  if (target && ['--help','-h','help',undefined].includes(argv[0])) {
    message('Live BDP · anonymous reads only. Try bdp list, bdp show ID, bdp scope, bdp types, bdp operations, bdp revisions ID or bdp remote --help.')
    return
  }
  if (target) return pending(async()=>{
    if (target.base!==targets.active?.base) add(await targets.verify(target.base),'Connect',false,target)
    const result=await session.read(argv,req=>readLive(target.base,req))
    display(result,argv,target)
  })
  display(session.cli(argv),argv,target)
}
function display(result,argv,target) {
  let delivery
  for (const exchange of result.exchanges) delivery=add(exchange,'CLI',false,target)
  if (delivery) select(delivery)
  terminalOutput(result,argv,target)
  const last = result.exchanges.at(-1)
  if (last?.request.path.endsWith('/create/-/call') && last.response.status === 400) {
    const args = JSON.parse(last.request.body).arguments
    const types = result.exchanges.find(e=>e.request.path==='/-/types')
    const type = types && JSON.parse(types.response.body).find(r=>
      r.id.id===args.type || r.body.memberName===args.type)
    const title = type?.body.bodySchema?.properties?.find(p=>p.name==='title')
    if (title?.required && typeof args.body?.title !== 'string')
      message(type.body.memberName+' requires a title. Try --title "My first issue".','prompt')
  }
  if (result.exit && result.exchanges.every(e=>e.response.status<400)) {
    $('origin').textContent = result.exchanges.length ? 'Discovery only' : 'No request sent'
    $('status').textContent = 'CLI exit ' + result.exit
    $('status').className = 'error'
    $('answer').replaceChildren(node('pre',result.stderr))
    selected = null
  }
}
let busy=false
async function pending(action) {
  if (busy) return
  busy=true
  $('screen').setAttribute('aria-busy','true')
  for(const el of document.querySelectorAll('#shell button,#http button,#reset,#refresh,#connect')) el.disabled=true
  try { await action() }
  catch (error) { message(error.message,'error') }
  finally {
    busy=false
    $('screen').removeAttribute('aria-busy')
    for(const el of document.querySelectorAll('#shell button,#http button,#reset,#refresh,#connect')) el.disabled=false
  }
}
function fetchLive(request,origin,target) {
  if (target.base!==targets.active?.base && targets.find(target.name)!==target.base)
    throw Error('The saved remote has changed.')
  return pending(async()=>add({request,response:await readLive(target.base,request)},origin,true,target))
}
async function loadTree(reset) {
  const reply=await readLive(targets.active.base,{method:'GET',path:'/-/list?includeSystem=true',
    headers:{Accept:json,'BDP-Version':wire}})
  browse(reset,reply)
}
function browseLive(reset){return pending(()=>loadTree(reset))}
async function switchView(result) {
  const live=targets.active
  history.length=0
  selected=null
  for(const k of ['tree','log','transcript','answer']) $(k).replaceChildren()
  $('count').textContent='0 recorded'
  $('recipes').replaceChildren()
  $('origin').textContent=''
  $('status').textContent=''
  $('reset').textContent=live?'Disconnect':'↺  Reset store'
  $('method').disabled=!!live
  document.querySelector('.tour').hidden=!!live
  $('connection').hidden=!live
  $('connection').textContent=live?'Read-only · '+live.base:''
  mode.textContent=(live?'Live BDP':'Rust / WebAssembly')+' · '+wire
  showExamples(false)
  $('commands').replaceChildren()
  if (live) {
    for(const command of ['bdp list','bdp types','bdp operations','bdp scope','bdp remote list','bdp disconnect']){
      const b=node('button',command)
      b.onclick=()=>{showExamples(false);prompt(command);$('command').focus()}
      $('commands').append(b)
    }
    add(result.exchange,'Connect')
    message(result.text,'prompt')
    try { await loadTree(true) }
    catch (e) { $('tree').textContent='List unavailable. '+e.message }
  } else {
    const request={method:'GET',path:'/',headers:{Accept:json,'BDP-Version':wire}}
    add({request,response:session.request(request)},'Sandbox')
    browse(true)
    $('commands').replaceChildren(...sandboxButtons)
    message(result.text,'prompt')
  }
}
let sandboxButtons=[]
$('connect').onclick=()=>{
  message('Enter a service URL, saved name or sandbox (browser://sandbox/) for this tab’s writable store. Live access is anonymous and read-only. Try bdp remote --help for details.')
  prompt('bdp connect ')
  $('command').focus()
}
function send() {
  const request = {method:$('method').value,path:$('path').value,headers:readHeaders(),
    body:$('method').value === 'POST' ? $('body').value : ''}
  const target=requestTarget
  if (target) return fetchLive(request,'HTTP',target)
  add({request,response:session.request(request)},'HTTP',true,null)
}
function attempt(action) {
  try { action() } catch (e) {
    $('status').textContent = 'Input error'
    $('status').className = 'error'
    $('answer').replaceChildren(node('pre',e.message))
  }
}
$('http').onsubmit = e => {e.preventDefault(); attempt(send)}
$('shell').onsubmit = e => {
  e.preventDefault()
  attempt(()=>run($('command').value.trim()))
  $('command').focus({preventScroll:true})
}
$('screen').onclick = e => {
  if (e.target.closest('button,textarea,a,details') || !window.getSelection().isCollapsed) return
  $('command').focus({preventScroll:true})
  followPrompt()
}
$('method').onchange = () => attempt(()=>{
  const post = $('method').value === 'POST'
  $('payload').hidden = !post
  setHeader('Content-Type',post ? json : null)
})
for (const [btn, format] of [['json',json],['md',md]]) {
  $(btn).onclick = () => attempt(()=>{
    if ($('method').value === 'POST' && $('body').value.trim()) {
      // Change only the output choice. Never parse and reserialize numeric arguments.
      const body = $('body').value
      if (Object.hasOwn(JSON.parse(body),'outputFormat')) {
        const last = /("outputFormat"\s*:\s*)"(json|markdown)"(\s*}\s*)$/
        if (!last.test(body)) throw Error('Edit outputFormat in the request body to match Accept.')
        $('body').value = body.replace(last, '$1"' + (btn === 'md' ? 'markdown' : 'json') + '"$3')
      }
    }
    setHeader('Accept',format)
  })
}
$('raw').onclick = () => {raw = true; draw()}
$('view').onclick = () => {raw = false; draw()}
function showExamples(open) {
  $('commands').hidden = !open
  $('help').setAttribute('aria-expanded', String(open))
}
$('help').onclick = () => showExamples($('commands').hidden)
$('commands').onkeydown = e => {
  if (e.key==='Escape') { showExamples(false); $('help').focus() }
}
function followPrompt() {
  $('screen').scrollTop = $('screen').scrollHeight
}
function fitCommand() {
  const input = $('command')
  input.style.height = 'auto'
  input.style.height = Math.min(132,input.scrollHeight) + 'px'
}
function fillCommand(command) {
  const input = $('command')
  input.value = command
  fitCommand()
  input.setSelectionRange(command.length,command.length)
  input.scrollTop = input.scrollHeight
  followPrompt()
}
function prompt(command) {
  cursor = commandHistory.length
  draft = command
  fillCommand(command)
}
$('command').oninput = () => { fitCommand(); followPrompt() }
let killed = ''
$('command').onkeydown = event => {
  if (event.isComposing || event.altKey || event.shiftKey) return
  const input = event.currentTarget
  const key = event.key.toLowerCase()
  const ctrl = event.ctrlKey && !event.metaKey
  if ((event.metaKey && !event.ctrlKey && key === 'k') || (ctrl && key === 'l')) {
    event.preventDefault()
    $('transcript').replaceChildren()
    followPrompt()
    return
  }
  if (event.metaKey) return
  if (ctrl && ['a','e','k','u','w','y'].includes(key)) {
    event.preventDefault()
    const text = input.value
    if (key === 'a' || key === 'e') {
      const pos = key === 'a' ? 0 : text.length
      input.setSelectionRange(pos,pos)
      input.scrollTop = pos ? input.scrollHeight : 0
      return
    }
    let start = input.selectionStart, end = input.selectionEnd
    if (key === 'y') {
      if (!killed) return
      input.setRangeText(killed,start,end,'end')
    } else {
      if (start === end) {
        if (key === 'u') start = 0
        if (key === 'k') end = text.length
        if (key === 'w') start = text.slice(0,start).replace(/\S*\s*$/u,'').length
      }
      if (start === end) return
      killed = text.slice(start,end)
      input.setRangeText('',start,end,'end')
    }
    fitCommand()
    followPrompt()
    return
  }
  if (ctrl && key !== 'p' && key !== 'n') return
  const action = ctrl ? (key === 'p' ? 'ArrowUp' : 'ArrowDown') : event.key
  if (action === 'Enter') {
    event.preventDefault()
    $('shell').requestSubmit()
  } else if (action === 'ArrowUp' || action === 'ArrowDown') {
    event.preventDefault()
    if (cursor === commandHistory.length) draft = input.value
    cursor = Math.max(0,Math.min(commandHistory.length,cursor+(action==='ArrowUp'?-1:1)))
    fillCommand(commandHistory[cursor] ?? draft)
  }
}
window.addEventListener('resize',fitCommand)
function lesson(i) {
  const [,text,command] = lessons[i]
  for (const [j,b] of [...$('lessons').children].entries()) b.setAttribute('aria-pressed',i === j)
  $('explain').textContent = text
  if (command) {prompt(command); $('command').focus({preventScroll:true})}
  else if (i === 5 && !session.install) {
    const menu = $('recipes')
    menu.value = [...menu.options].find(o=>o.text.endsWith('Operations · unlock Calls')).value
    menu.onchange()
    menu.focus()
  } else if (i === 1) {
    const initial=history[initialExchange]
    if (initial?.request.path==='/'+id) select(initial)
    else run(show)
    setHeader('Accept',json)
    $('path').focus()
  } else {
    session.install()
    message('Installed Decisions in this example store.','prompt')
    prompt('bdp decisions --help')
  }
}
function reset() {
  session.reset()
  history.length = 0
  commandHistory.length = 0
  killed = ''
  raw = false
  for (const k of ['transcript','log','lessons','commands']) $(k).replaceChildren()
  run(show)
  initialExchange = history.length - 1
  const initial = valueOfResponse(selected.response)
  initialRev = (initial.$bdp ?? initial.outcome?.value ?? initial).id.rev
  const edit = 'bdp update ' + id + ' --if-revision ' + initialRev + ' --title "Integration policy"'
  lessons = [
    ['Explore','The first Show is recorded below. Run bdp list to inspect the store, or select any exchange to inspect it.','bdp list'],
    ['Switch formats','Markdown is the default. Press Send for JSON, then choose Markdown and send again. Compare Preview with Raw.'],
    ['Edit a policy','Run the prepared update. The revision guard only accepts the original state. Inspect the POST body on the right.',edit],
    ['Try a stale edit','After the first edit, run this competing update. Expect 412. The policy keeps its new title.',edit.replace('Integration policy','Competing edit')],
    ['Read history','Run Show with the original revision, then remove the @ suffix to see the current title.',show+'@'+initialRev]
  ]
  if (session.install) lessons.push(['Install Decisions','The example package is now installed. Run help, then try bdp decisions approve decisions/3. Inspect both the lookup and the call.'])
  else lessons.push(['Explore Core','Press Send to discover operations. Use the menu above the request to create a test policy, update it, preview a deletion and inspect its history.'])
  const examplesForBuild = document.querySelectorAll('template[data-example]')
  for (const {dataset:{lesson,label,example}} of examplesForBuild) {
    if (lesson) lessons.push([label,lesson,example])
  }
  lessons.forEach(([name],i)=>{
    const button = node('button',(i+1)+'  '+name)
    button.onclick = ()=>lesson(i)
    $('lessons').append(button)
  })
  const samples = [
    'bdp list',
    show,
    'bdp create --type issue --id issues/first --title "My first issue"',
    'bdp update issues/review --closed true',
    'bdp delete issues/checks',
    'bdp types',
    'bdp operations',
    'bdp revisions '+id,
    document.querySelector('template[data-report]').dataset.example
  ]
  for (const command of samples) {
    const b = node('button','')
    b.title = command
    const verb = command.startsWith('bdp demo report') ? 'demo report' : command.split(' ')[1]
    b.append(node('strong',verb),node('span',verb==='delete' ? 'issues/checks · preview' : command.slice(4+verb.length).trim() ||
      ({list:'Browse beads',types:'Inspect types',operations:'Inspect operations'})[verb]))
    b.onclick = ()=>{showExamples(false); prompt(command); $('command').focus()}
    $('commands').append(b)
  }
  sandboxButtons=[...$('commands').children]
  showExamples(false)
  $('explain').textContent = lessons[0][1]
  browse(true)
  if(matchMedia('(pointer:fine)').matches) $('command').focus({preventScroll:true})
  followPrompt()
}
$('reset').onclick = ()=>targets.active ? run('bdp disconnect') : reset()
try {
  reset()
  // Only a fixed, read-only example may run from a shared link.
  const example = location.hash === '#schema' ? document.querySelector('template[data-schema]') :
    location.hash === '#operation' ? document.querySelector('template[data-operation]') :
    location.hash === '#issue' ? document.querySelector('template[data-issue]') :
    location.hash === '#report' ? document.querySelector('template[data-report]') : null
  if (location.hash === '#list') run('bdp list')
  if (example) {
    lesson(lessons.findIndex(([, ,command])=>command===example.dataset.example))
    run(example.dataset.example)
  }
} catch (error) {
  mode.textContent = 'Startup failed'
  $('answer').textContent = error.message
  for (const control of document.querySelectorAll('button,input,textarea,select')) control.disabled = true
}
