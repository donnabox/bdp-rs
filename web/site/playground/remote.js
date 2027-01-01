import {wire, checkVersion} from './contract.js'

const sandbox = 'browser://sandbox/'
const names = new Set(['add','list','show','remove','default','help','login','logout','whoami','status','providers'])
const connectHelp = `Show or change the service used by this tab.

Usage: bdp connect [URL | NAME | --clear]

  URL      Connect to an HTTPS service, HTTP on localhost, or browser://sandbox/.
  NAME     Connect to a saved service by name.
  --clear  Clear the connection and default, returning to the writable sandbox.

With no argument, print the current URL. Live services allow anonymous reads
only and must permit this page through CORS. No cookies or credentials are sent.

Examples:
  bdp connect
  bdp connect https://example.org/demo/
  bdp connect sandbox
  bdp connect --clear`

const disconnectHelp = `Clear this tab’s connection and default and return to the writable sandbox.

Usage: bdp disconnect

Equivalent to bdp connect --clear.`

const remoteCommands = new Map([
  ['add', {
    summary:'Save a service URL under a name.',
    usage:'NAME URL [--protocol bdp]',
    details:`Use a new name starting with a letter or digit. The remaining characters
can be letters, digits, underscores or hyphens (63 characters total).
Use HTTPS, HTTP on localhost or browser://sandbox/. Only BDP is supported.
Saving a URL does not contact it or change your connection.`,
    examples:['bdp remote add docs https://example.org/demo/', 'bdp connect docs']
  }],
  ['list', {
    summary:'List saved services and their URLs.',
    details:'The connected and default services are marked. The sandbox is always available.',
    examples:['bdp remote list']
  }],
  ['show', {
    summary:'Print the URL of a saved service.',
    usage:'NAME',
    details:'Look up NAME in this tab without connecting to the service.',
    examples:['bdp remote show sandbox']
  }],
  ['default', {
    summary:'Show, set or clear the default service.',
    usage:'[NAME | --clear]',
    details:`With no argument, print the default name. NAME selects a saved service
and connects to it. --clear removes the default and returns to the sandbox
if the default is currently connected.`,
    examples:['bdp remote default', 'bdp remote default sandbox', 'bdp remote default --clear']
  }],
  ['remove', {
    summary:'Forget a saved service.',
    usage:'NAME',
    details:`Disconnect first if NAME is connected or set as the default.
The built-in sandbox cannot be removed. Service data is unaffected.`,
    examples:['bdp remote remove docs']
  }]
])

const remoteHelp = `Manage services saved in this tab until you refresh the page.

Usage: bdp remote <COMMAND>

Commands:
${[...remoteCommands].map(([name,cmd])=>'  '+name.padEnd(10)+cmd.summary).join('\n')}

Run bdp remote <COMMAND> --help for usage and examples.

Choose a service for one command without changing the connection:
  bdp -R sandbox show issues/checks
  bdp --remote sandbox show issues/checks
  bdp show //sandbox/issues/checks`

function remoteReference(name,cmd) {
  const usage=['bdp remote',name,cmd.usage].filter(Boolean).join(' ')
  return `${cmd.summary}

Usage: ${usage}

${cmd.details}

Examples:
  ${cmd.examples.join('\n  ')}`
}

function require(ok, msg) { if (!ok) throw Error(msg) }

function pathCheck(raw) {
  require(!/[\\\s#\u0000-\u001f]/.test(raw) && !/%(?![0-9a-f]{2})/i.test(raw), 'Invalid URL or path.')
  for (const s of raw.split('?')[0].split('/')) {
    const part = decodeURIComponent(s)
    require(!['.','..'].includes(part) && !/[/\\\x00-\x1f]/.test(part), 'Invalid path segment.')
  }
}

export function baseURL(input) {
  if (/^browser:\/\/sandbox\/?$/i.test(input)) return sandbox
  pathCheck(input)
  require(/^https?:\/\/[^/?#]+/i.test(input) && !/[?#]/.test(input), 'Use a service URL without query or fragment.')
  const u = new URL(input)
  require(!u.username && !u.password, 'Do not put credentials in the URL.')
  require(u.protocol==='https:' || ['localhost','127.0.0.1','[::1]'].includes(u.hostname), 'Use HTTPS, or HTTP on localhost.')
  if (!u.pathname.endsWith('/')) u.pathname += '/'
  return u.href
}

export async function readLive(base, request) {
  require(request.method==='GET' && !request.body, 'Live connections are read-only.')
  const path = request.path
  pathCheck(path)
  require(path.startsWith('/') && !path.startsWith('//'), 'Use a path relative to this service.')
  const url = new URL(base + path.slice(1))
  require(url.href.startsWith(base), 'Stay within the connected mount.')
  const headers = new Headers(request.headers)
  for (const key of headers.keys())
    require(['accept','bdp-version','if-none-match','cache-control'].includes(key), 'This anonymous session cannot send '+key+'.')
  require(headers.get('BDP-Version')===wire, 'Expected BDP-Version '+wire)
  let response
  try {
    response=await fetch(url,{headers, credentials:'omit', redirect:'error', cache:'no-store',
      referrerPolicy:'no-referrer', signal:AbortSignal.timeout(12000)})
  } catch (error) {
    throw Error(error.name==='TimeoutError' ? 'Service timed out.' :
      'Cannot reach service. Check the URL, CORS, redirects and local network permissions.')
  }
  const values=Object.fromEntries(response.headers)
  for (const name of ['Content-Type','BDP-Version','Link','Vary','ETag']) {
    const key=name.toLowerCase()
    if (key in values) { values[name]=values[key]; delete values[key] }
  }
  if ([401,403].includes(response.status)) throw Error('HTTP '+response.status+' · Anonymous access denied.')
  if(response.status===406) throw Error('Service does not offer '+wire+'.')
  checkVersion(values)
  const media=values['Content-Type']?.split(';')[0].trim().toLowerCase()
  if (response.ok && ['application/json','text/markdown'].includes(headers.get('Accept')))
    require(media===headers.get('Accept'),'Unexpected service response format.')
  const reader=response.body?.getReader()
  const decoder=new TextDecoder('utf-8',{fatal:true})
  let size=0, body=''
  while (reader) {
    const {done,value}=await reader.read()
    if (done) break
    size+=value.length
    if (size>4*1024*1024) { await reader.cancel(); throw Error('Response exceeds the 4 MiB playground limit.') }
    body+=decoder.decode(value,{stream:true})
  }
  return {status:response.status,headers:values,body:body+decoder.decode()}
}

export function connections(session) {
  const remotes=new Map([['sandbox',sandbox]])
  let active=null, selectedName='sandbox', fallback=null
  function find(name) {
    require(remotes.has(name),'Unknown remote. Run bdp remote list.')
    return remotes.get(name)
  }
  // Resolve one command separately from the persisted connection. Only target
  // operands can be qualified. Never rewrite property values or JSON as routes.
  function route(input) {
    const argv = []
    let name
    function choose(value) {
      require(name===undefined,'Use only one remote selector per command.')
      require(value && !value.startsWith('-'),'Expected a remote name.')
      name=value
    }
    for (let i=0;i<input.length;i++) {
      const arg=input[i]
      if (arg==='--') { argv.push(...input.slice(i)); break }
      if (arg==='-R'||arg==='--remote') choose(input[++i])
      else if (arg.startsWith('--remote=')) choose(arg.slice(9))
      else argv.push(arg)
    }
    const verb=argv[0]==='core'?1:0
    if (['show','revisions','update','delete'].includes(argv[verb])) {
      for (let i=verb+1;i<argv.length;i++) {
        const prefix=argv[i].startsWith('--target=')?'--target=':''
        if (!prefix && i!==verb+1 && argv[i-1]!=='--target') continue
        const value=argv[i].slice(prefix.length)
        if (!value.startsWith('//')) continue
        const match=/^\/\/([^/]+)\/([^/].*)$/su.exec(value)
        require(match,'Expected //NAME/ID.')
        choose(match[1])
        argv[i]=prefix+match[2]
        if (!prefix && i===verb+1 && match[2].startsWith('-')) argv[i]='--target='+match[2]
      }
    }
    if (name===undefined) return {argv,target:active}
    require(argv.length && !['connect','disconnect','remote'].includes(argv[0]),'Provide a command for the selected remote.')
    const base=find(name)
    return {argv,target:base===sandbox?null:{name,base}}
  }
  async function verify(base) {

    const request={method:'GET',path:'/',headers:{Accept:'application/json','BDP-Version':wire},body:''}
    const response=await readLive(base,request)
    require(response.status===200,'Discovery failed with HTTP '+response.status)
    require(/^application\/json(?:;|$)/i.test(response.headers['Content-Type']) && session.validRoot(response.body),
      'Expected a valid '+wire+' service descriptor at the selected root.')
    const {supportedVersions:versions}=JSON.parse(response.body)
    if (versions) {
      const offered=new Set(versions.map(v=>v.version))
      require(offered.size===versions.length && offered.has(wire) &&
        versions.every(v=>/^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-(?:0|[1-9]\d*|\d*[a-zA-Z-][\w-]*)(?:\.(?:0|[1-9]\d*|\d*[a-zA-Z-][\w-]*))*)?(?:\+[a-zA-Z0-9-]+(?:\.[a-zA-Z0-9-]+)*)?$/.test(v.version) &&
          /^https?:\/\//i.test(v.spec) && new URL(v.spec).hostname),'Invalid advertised versions.')
    }
    return {request,response}
  }
  async function select(name,base) {
    if (base===sandbox) {
      active=null
      selectedName=name ?? 'sandbox'
      return {switch:true,text:'Connected to '+sandbox+' · local, writable'}
    }
    const exchange=await verify(base)
    selectedName=name
    active={name,base}
    return {switch:true,exchange,text:'Connected to '+base+' · read-only'}
  }
  function clear() {
    active=null
    selectedName='sandbox'
    fallback=null
    return {switch:true,text:'Connected to '+sandbox+' · local, writable'}
  }
  async function manage([cmd,op,...args]) {
    const isHelp=value=>value==='--help'||value==='-h'
    if (cmd==='remote') {
      if (op===undefined||isHelp(op)) return {text:remoteHelp}
      const subcommand=remoteCommands.get(op)
      require(subcommand,'Unknown subcommand. Run bdp remote --help.')
      if (args.some(isHelp)) return {text:remoteReference(op,subcommand)}
    } else if (isHelp(op)||args.some(isHelp)) {
      return {text:cmd==='connect'?connectHelp:disconnectHelp}
    }
    if (cmd==='disconnect' && !op && !args.length) return clear()
    if (cmd==='connect'&&!args.length) {
      if (op===undefined) return {text:active?.base ?? sandbox}
      if (op==='--clear') return clear()
      if (/^(?:https?|browser):/i.test(op)) return select(null,baseURL(op))
      return select(op,find(op))
    }
    if (cmd==='remote') {
      const [name,raw]=args
      if (op==='add'&&(args.length===2||args.slice(2).join(' ')==='--protocol bdp'||args.slice(2).join(' ')==='--protocol=bdp')) {
        require(/^[a-zA-Z0-9][a-zA-Z0-9_-]{0,62}$/.test(name)&&!names.has(name),'Invalid remote name.')
        require(!remotes.has(name),'Remote already exists.')
        const url=baseURL(raw)
        remotes.set(name,url)
        return {text:'Saved '+name+'. Run bdp connect '+name+' to connect.'}
      }
      if (op==='list'&&!args.length) return {text:[...remotes].map(([k,u])=>
        k+'  '+u+(k===selectedName?'  (connected)':'')+(fallback===k?'  (default)':'')).join('\n')}
      if (op==='show'&&args.length===1) return {text:find(name)}
      if (op==='remove'&&args.length===1) {
        find(name)
        require(name!=='sandbox','The built-in sandbox cannot be removed.')
        require(name!==selectedName&&name!==fallback,'Disconnect and clear the default before removing this remote.')
        remotes.delete(name)
        return {text:'Removed '+name}
      }
      if (op==='default'&&args.length<=1) {
        if (name===undefined) return {text:fallback||'No default remote.'}
        if (name==='--clear') {
          if (fallback && selectedName===fallback) return clear()
          fallback=null
          return {text:'Default cleared.'}
        }
        const result=await select(name,find(name))
        fallback=name
        return result
      }
    }
    const command=cmd==='remote' ? 'remote '+op : cmd
    throw Error('Check the command with bdp '+command+' --help.')
  }
  return {get active(){return active},manage,route,verify,find}
}
