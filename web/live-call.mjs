// Exercise the Rust projection, including a binding, member name and ID that
// are all different. Neither the help spelling nor the action path is fixed.
import assert from 'node:assert/strict'
import {createSession} from './site/playground/session.js'

const session=createSession()
const target='/actions/42'
const argv=['corpus','search','--limit','5','--text','ATL']
const good={'Content-Type':'application/json','bdp-call-id':'"unique"','bdp-cause':'"root"'}
for(const base of ['https://example.org/','https://example.org/selected/']){
  async function run({args=argv,edit=()=>{},status=200,headers=good,body='{"kind":"success","value":{"hits":[]}}',count=0}={}){
    const calls=[]
    const result=await session.read(args,req=>{
      assert.equal(req.method,'GET')
      assert.equal(req.body,'')
      assert.equal(req.headers.Accept,'application/json')
      if(req.path.startsWith(target+'/-/call?')){
        calls.push(req.path)
        return {status,headers,body}
      }
      const path=req.path===target?'/sys/packages/demo/current-report':req.path
      const reply=session.request({...req,path})
      assert.equal(reply.status,200,path)
      const value=JSON.parse(reply.body)
      for(const row of Array.isArray(value)?value:[value]){
        if(row.id)row.id.scope=base
        if(row.type==='Package' && row.body.name==='demo'){
          row.body.name='corpus'
          row.body.members={search:{id:target.slice(1)}}
        }
        if(row.type==='Operation' && row.body.memberName==='report'){
          row.id.id=target.slice(1)
          row.body.memberName='search'
          row.body.signature.parameters=[
            {name:'text',type:{kind:'scalar',of:'string'},required:true},
            {name:'limit',type:{kind:'scalar',of:'integer'},required:false}
          ]
        }
      }
      edit(req.path,value)
      return {...reply,body:JSON.stringify(value)}
    },base)
    assert.equal(calls.length,count,result.stderr)
    return {...result,path:calls[0]}
  }
  const positive=await run({count:1})
  assert.equal(positive.exit,0,positive.stderr)
  assert.deepEqual(JSON.parse(positive.stdout),{kind:'success',value:{hits:[]}})
  assert.equal(positive.path,target+'/-/call?bdp-args=%7B%22limit%22%3A5%2C%22text%22%3A%22ATL%22%7D')
  const encoded=await run({args:['corpus','search','--text','A + %2B & café','--output-format=json'],count:1})
  assert.match(encoded.path,/A%20%2B%20%252B%20%26%20caf%C3%A9/)
  for(const args of [argv.slice(0,4),[...argv,'--output-format','markdown'],argv.with(3,'many'),[...argv,'--limit','5']])
    assert.notEqual((await run({args})).exit,0)
  for(const change of [
    row=>delete row.body.safe,
    row=>row.body.safe=false,
    row=>row.body.signature.parameters[0].metadata={sensitive:true},
    row=>row.body.definition.rev='wrong',
    row=>row.id.scope='https://foreign.example/',
    (row,rows)=>rows.push(row)
  ]){
    const denied=await run({edit:(path,rows)=>{
      if(path==='/-/operations')change(rows.find(row=>row.id.id===target.slice(1)),rows)
    }})
    assert.notEqual(denied.exit,0)
    assert.ok(!denied.exchanges.some(e=>e.request.path===target))
  }
  for(const edit of [
    (path,v)=>{if(path===target)v.body.safe=false},
    (path,v)=>{if(path==='/-/capabilities')delete v.intrinsics.call},
    (path,v)=>{if(path==='/-/capabilities')v.replyMetadata=[{name:'proof',type:{kind:'scalar',of:'string'},required:true}]}
  ])assert.notEqual((await run({edit})).exit,0)
  for(const field of ['bdp-cause','bdp-call-id']){
    for(const bad of [undefined,'123','"a", "b"','plain']){
      const refused=await run({count:1,headers:{...good,[field]:bad}})
      assert.match(refused.stderr,/Settlement unknown/)
      assert.equal(refused.stdout,'')
    }
  }
  for(const body of ['{}','{"kind":"failure","error":false}','{"kind":"success","value":0,"value":1}'])
    assert.notEqual((await run({count:1,body})).exit,0)
  const failure=await run({count:1,status:409,body:'{"kind":"failure","error":"no hits"}'})
  assert.equal(failure.exit,4)
  assert.equal(JSON.parse(failure.stdout).error,'no hits')
  const refused=await run({count:1,status:405,headers:{'Content-Type':'application/problem+json'},
    body:'{"type":"tag:bdp.dev,2026:problem/method-not-allowed","title":"POST only","status":405,"code":"method-not-allowed","retry":"never"}'})
  assert.equal(refused.exit,4,refused.stderr)
  assert.equal(JSON.parse(refused.stdout).status,405)
}
