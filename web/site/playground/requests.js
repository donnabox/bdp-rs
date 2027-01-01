import {valueOfResponse} from './output.js'
// Prepare editable examples from the current session's recorded exchanges.
// Reading this list never makes a request or executes a write.
import {wire} from './contract.js'
const authority = 'urn:bdp:rc7:7073a5cac4917afd3ac9159e5b7e446cd20b090255fadf7e09dcd03b17060bf4:core'
const model = authority.replace(/:core$/, ':model')
const definition = {
  id:'sys/definitions/d90610ad9e3d0a28f9231a0eea8bd790aa30402dc803d3c65dfa2daa4930bc04',
  rev:'7f66b5aef0cf691bd21198109f8a8bf585b8a20fb42e7e2e14f67ee11630b31a'
}
const scratch = 'policies/experiment'
const policy = 'policies/code-flow'
const url = id => '/' + id.split('/').map(encodeURIComponent).join('/')
const headers = {Accept:'text/markdown', 'BDP-Version':wire}
// Exchanges are immutable. Let reset release the parsed catalogs with the history.
const values = new WeakMap()
export function examples(history) {
  const options = []
  const get = (name,path) => options.push({name,method:'GET',path,headers:path.endsWith('/-/revisions') ? {...headers,Accept:'application/json'} : headers,body:''})
  get('Discover the service','/')
  get('Capabilities','/-/capabilities')
  get('Types','/-/types')
  get('Operations · unlock Calls','/-/operations')
  get('Show policy',url(policy))
  get('List beads','/-/list')
  get('First two IDs','/-/list?orderById=true&limit=2')
  get('IDs after issues/review','/-/list?orderById=true&afterId=issues%2Freview&limit=2')
  get('List including system beads','/-/list?includeSystem=true')
  const packagePath = '/-/list?includeSystem=true&type=Package'
  get('Installed packages',packagePath)
  let packages = []
  get('Policy revisions',url(policy)+'/-/revisions')
  let operations = [], current, created, preview, retiredRev, deleted = false
  for (const {request:req,response:r} of history) {
    if (r.status !== 200) continue
    if (!values.has(r)) values.set(r,valueOfResponse(r))
    const data = values.get(r)
    if (!data) continue
    if (req.path === '/-/operations') operations = Array.isArray(data) ? data : []
    if (req.path === packagePath) packages = data.items ?? data
    const row = data.outcome?.value ?? data.$bdp ?? data
    if (row?.id?.id === scratch && !req.path.includes('?')) {
      if (row.id.rev !== current?.id.rev) preview = undefined
      deleted = row.retired === true
      current = row
      created ??= row
    }
    if (req.method === 'POST' && row?.affected?.some(ref=>ref.id===scratch)) {
      if (row.dryRun === true) preview = row
      if (row.dryRun === false) {
        deleted = true
        preview = undefined
        retiredRev = row.affected.find(ref=>ref.id===scratch).rev
      }
    }
  }
  if (Array.isArray(packages)) {
    for (const row of packages) {
      const pin = row.body?.definition
      if (row.type !== 'Package' || row.authority !== model || !pin?.id || !pin.rev) continue
      get('Definition · '+row.body.name,url(pin.id)+'?revision='+encodeURIComponent(pin.rev))
    }
  }
  function call(member,name,args) {
    const matches = operations.filter(op=>op.type==='Operation' && op.authority===model &&
      op.body?.definition?.id===definition.id && op.body.definition.rev===definition.rev &&
      op.body.packageAuthority === authority && op.body.memberName === member)
    if (matches.length !== 1) return
    const path = url(matches[0].id.id) + '/-/call'
    options.push({name,path,method:'POST',headers:{...headers,'Content-Type':'application/json'},
      body:JSON.stringify({arguments:args,outputFormat:'markdown'},null,2)})
  }
  call('list','Core List',{})
  call('show','Core Show',{target:{id:policy}})
  if (!created) call('create','Create a test policy',{
    type:'Policy',requestedId:{kind:'exact',value:scratch},
    body:{title:'Release policy',body:'Review changes before publishing.'}
  })
  if (created) {
    get('Read test policy',url(scratch))
    get('First revision',url(scratch)+'?revision='+encodeURIComponent(created.id.rev))
    if (retiredRev) get('Read tombstone',url(scratch)+'?revision='+encodeURIComponent(retiredRev))
    get('Test policy history',url(scratch)+'/-/revisions')
    if (!deleted && current.id.rev) {
      const guard = {target:{id:scratch},ifRevision:current.id.rev}
      call('update','Update test policy',{...guard,body:{kind:'merge',value:{title:'Reviewed release policy'}}})
      call('delete','Preview Delete',{...guard,dryRun:true})
      if (preview && !preview.cascadeRequired) call('delete','Commit Delete',{...guard,dryRun:false,ifAffected:preview.affectedToken})
    }
  }
  return options
}
