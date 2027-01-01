import './live-call.mjs'
import {chromium} from 'playwright-core'
import assert from 'node:assert/strict'
import http from 'node:http'
import {createSession} from './site/playground/session.js'
const s=createSession(),requests=[]
let wrongPin=false
const peer=http.createServer((req,res)=>{
 const {method,url,headers}=req
 requests.push({method,url,headers})
 res.setHeader('Access-Control-Allow-Origin','http://127.0.0.1:18469')
 res.setHeader('Access-Control-Allow-Headers','BDP-Version,Accept')
 res.setHeader('Access-Control-Expose-Headers','BDP-Version,Link,BDP-Call-Id,BDP-Cause')
 if(method==='OPTIONS'){res.writeHead(204);res.end();return}
 if(url==='/bad/'){res.writeHead(200,{'Content-Type':'application/json','BDP-Version':'0.2.3-rc.8.1.3'});res.end('{"version":"old"}');return}
 if(url==='/redirect/'){res.writeHead(302,{Location:'/out/'});res.end();return}
 const path=url.slice('/demo'.length)
 if(path.startsWith('/sys/packages/demo/current-report/-/call?')){
   res.writeHead(200,{'BDP-Version':'0.2.3-rc.8.1.3','Content-Type':'application/json',
     'BDP-Call-Id':'"id"','BDP-Cause':'"cause"'})
   res.end('{"kind":"success","value":"From installed HTTP Call"}')
   return
 }
 const r=s.request({method,path,headers:{Accept:headers.accept,'BDP-Version':headers['bdp-version']}})
 if(path==='/sys/packages/demo/current-report'){
   const row=JSON.parse(r.body)
   row.id.scope='http://'+headers.host+'/demo/'
   r.body=JSON.stringify(row)
 }
 // Give the remote installation a different binding from the sandbox.
 if(headers.accept==='application/json' && ['/-/operations','/-/list?includeSystem=true&type=Package'].includes(path)){
   const rows=JSON.parse(r.body)
   for(const row of rows){
     row.id.scope='http://'+headers.host+'/demo/'
     if(row.body.name==='demo'){
       row.body.name='library'
       if(wrongPin)row.body.definition.rev='other'
     }
   }
   r.body=JSON.stringify(rows)
 }
 res.writeHead(r.status,r.headers); res.end(r.body.replaceAll('Code flow policy','From live HTTP').replaceAll('https://playground.invalid/','http://'+headers.host+'/demo/'))
})
await new Promise(resolve=>peer.listen(0,'127.0.0.1',resolve))
const url='http://127.0.0.1:'+peer.address().port
const browser=await chromium.launch({channel:'chrome',headless:true})
try{
for(const width of [1440,375]){
const p=await browser.newPage({viewport:{width,height:940}})
p.on('pageerror',console.error)
p.setDefaultTimeout(18000)
await p.goto('http://127.0.0.1:18469/playground/')
await p.waitForSelector('#tree button')
const cmd=async x=>{await p.fill('#command',x);await p.press('#command','Enter');await p.waitForSelector('#screen:not([aria-busy=true])'); const t=await p.innerText('#transcript>div:last-child');console.log(x,t.slice(0,70));return t}
async function checkConnectionHelp(){
  const count=requests.length
  const connect=await cmd('bdp connect --help')
  assert.match(connect,/Usage: bdp connect .*--clear/)
  assert.doesNotMatch(connect,/\bremote\b|\bbd\b/)
  assert.equal(await cmd('bd connect -h'),connect)
  assert.match(await cmd('bdp disconnect --help'),/Usage: bdp disconnect/)
  const branch=await cmd('bdp remote --help')
  assert.equal(await cmd('bdp remote'),branch)
  assert.doesNotMatch(branch,/\bbd\b/)
  const usage={add:'NAME URL [--protocol bdp]',list:'',show:'NAME',default:'[NAME | --clear]',remove:'NAME'}
  assert.deepEqual([...branch.split('Commands:\n')[1].split('\n\n')[0].matchAll(/^  (\w+) +\S.+$/gm)].map(m=>m[1]).sort(),Object.keys(usage).sort())
  for(const [name,args] of Object.entries(usage)){
    const prefix='bdp remote '+name
    const leaf=await cmd(prefix+' --help')
    assert.ok(leaf.split('\n').includes(('Usage: '+prefix+' '+args).trim()))
    assert.ok(leaf.includes('Example'))
    assert.doesNotMatch(leaf,/\bbd\b|Commands:/)
    assert.equal(await cmd(prefix+' -h'),leaf)
  }
  assert.match(await cmd('bdp remote unknown --help'),/bdp remote --help/)
  assert.equal(requests.length,count)
}
await checkConnectionHelp()
assert.doesNotMatch(await p.innerText('footer'),/\bbd\b/)
const start=requests.length
assert.match(await cmd('bd connect'),/browser:\/\/sandbox\//)
assert.match(await cmd('bd remote list'),/sandbox .*connected/)
assert.match(await cmd('bd remote show sandbox'),/browser:/)
assert.match(await cmd('bd remote remove sandbox'),/cannot be removed/)
assert.match(await cmd('bd remote add sandbox https://example.org/'),/already exists/)
assert.match(await cmd('bd connect bdp://sandbox/'),/Unknown remote/)
assert.match(await cmd('bd remote add here browser://sandbox/'),/Saved/)
for (const label of ['Home','Specification']) assert.ok(await p.locator('.site-links a',{hasText:label}).isVisible())
await cmd('bd connect here')
assert.match(await cmd('bd remote list'),/here .*connected/)
const input=p.locator('#command')
await input.fill('bd list --limit 3')
const press=key=>input.press(key)
await press('Control+a')
assert.equal(await input.evaluate(el=>el.selectionStart),0)
await press('Control+e')
assert.equal(await input.evaluate(el=>el.selectionStart),17)
await press('Control+w')
assert.equal(await input.inputValue(),'bd list --limit ')
await press('Control+y')
await press('Control+u')
assert.equal(await input.inputValue(),'')
await press('Control+y')
await press('Control+a')
await press('Control+k')
assert.equal(await input.inputValue(),'')
await press('Control+y')
await press('Meta+k')
assert.equal(await p.locator('#transcript>*').count(),0)
assert.equal(await input.inputValue(),'bd list --limit 3')
await press('Control+p')
assert.equal(await input.inputValue(),'bd remote list')
await press('Control+n')
assert.equal(await input.inputValue(),'bd list --limit 3')
await cmd('bd list')
await press('Control+l')
assert.equal(await p.locator('#transcript>*').count(),0)
await cmd('bd remote default here')
assert.match(await cmd('bd remote default'),/here/)
await cmd('bd remote default --clear')
await cmd('bd remote remove here')
await cmd('bd create --type issue --id issues/shortcut --title SavedHere')
assert.match(await cmd('bd show issues/shortcut'),/SavedHere/)
await cmd('bd remote add test '+url+'/demo')
assert.match(await cmd('bd remote list'),/test/)
assert.match(await cmd('bd remote show test'),/demo/)
assert.equal(requests.length,start)
for(const name of ['sandbox','test']){
  const marker=name==='sandbox'?/Code flow policy/:/From live HTTP/
  for(const x of ['bdp show //'+name+'/policies/code-flow','bdp -R '+name+' show policies/code-flow','bdp --remote '+name+' show policies/code-flow','bd show --remote='+name+' policies/code-flow']){
    assert.match(await cmd(x),marker)
    await p.click('#http .url button')
    await p.waitForSelector('#screen:not([aria-busy=true])')
    assert.match(await p.innerText('#answer'),marker)
  }
}
await cmd('bd -R test list')
await p.locator('#transcript>div:last-child li a').last().click()
await p.waitForSelector('#screen:not([aria-busy=true])')
assert.match(await p.innerText('#transcript>div:last-child'),/From live HTTP/)
assert.match(await cmd('bd connect'),/browser:/)
assert.match(await cmd('bdp -R test library --help'),/report/)
assert.match(await cmd('bdp connect'),/browser:/)
const before=requests.length
assert.match(await cmd('bd -R test show //sandbox/issues/checks'),/only one remote/)
assert.match(await cmd('bd show //unknown/issues/checks'),/Unknown remote/)
assert.equal(requests.length,before)
await cmd('bd connect '+url+'/demo/')
await cmd('bd connect test')
assert.match(await p.innerText('#connection'),/demo/)
await checkConnectionHelp()
assert.match(await cmd('bdp connect'),/demo/)
const startHelp=requests.length
assert.match(await cmd('bdp --help'),/library/)
assert.match(await cmd('bdp library --help'),/report/)
assert.match(await cmd('bdp help library report'),/--include-closed/)
assert.match(await cmd('bdp core -h'),/show/)
assert.match(await cmd('bdp demo --help'),/unknown installed command/)
wrongPin=true
assert.match(await cmd('bdp library --help'),/unknown installed command/)
wrongPin=false
const reads=requests.slice(startHelp).filter(r=>r.method!=='OPTIONS')
assert.deepEqual(reads.map(r=>[r.method,r.url]),Array(6).fill(
  ['/demo/','/demo/-/capabilities','/demo/-/operations','/demo/-/list?includeSystem=true&type=Package']
).flat().map(path=>['GET',path]))
const callStart=requests.length
assert.match(await cmd('bdp library report --kind Issue'),/From installed HTTP Call/)
const delivery=requests.slice(callStart).filter(r=>r.method!=='OPTIONS')
assert.deepEqual(delivery.slice(4).map(r=>[r.method,r.url]),[
 ['GET','/demo/sys/packages/demo/current-report'],
 ['GET','/demo/sys/packages/demo/current-report/-/call?bdp-args=%7B%22kind%22%3A%22Issue%22%7D']
])
assert.equal(delivery.at(-1).headers.cookie,undefined)
assert.equal(delivery.at(-1).headers.authorization,undefined)
const liveStart=requests.length
for (const text of ['bdp show //sandbox/issues/checks','bdp -R sandbox show issues/checks','bdp --remote sandbox show issues/checks']) assert.match(await cmd(text),/Enable checks/)
assert.equal(requests.length,liveStart)
assert.match(await cmd('bd connect'),/demo/)
assert.match(await cmd('bd show policies/code-flow'),/From live HTTP/)
assert.match(await cmd('bd list'),/From live HTTP/)
await p.locator('#transcript>div:last-child li a').last().click()
await p.waitForSelector('#screen:not([aria-busy=true])')
assert.match(await p.innerText('#transcript>div:last-child'),/From live HTTP/)
assert.match(await cmd('bdp scope'),/capabilities/)
assert.match(await cmd('bd create --type issue --title bad'),/intrinsic reads/)
assert.match(await cmd('bd connect '+url+'/bad/'),/valid/)
await cmd('bd connect '+url+'/redirect/')
assert.match(await cmd('bd connect'),/demo/)
assert.match(await cmd('bd remote remove test'),/Disconnect/)
await p.fill('#path','/../bad')
await p.click('#http .url button')
assert.match(await p.innerText('#transcript>div:last-child'),/Invalid path/)
await p.fill('#path','/policies/code-flow')
await p.click('#http .url button')
await p.waitForSelector('#screen:not([aria-busy=true])')
assert.match(await p.innerText('#answer'),/From live HTTP/)
await cmd('bd connect sandbox')
assert.match(await cmd('bd show issues/shortcut'),/SavedHere/)
await cmd('bd disconnect')
assert.match(await cmd('bdp show policies/code-flow'),/Code flow policy/)
await cmd('bd remote default test')
assert.match(await cmd('bd remote default'),/test/)
await cmd('bd remote default --clear')
await cmd('bd connect --clear')
await cmd('bd remote remove test')
assert.match(await cmd('bd remote list'),/sandbox .*connected/)
assert.ok(requests.every(r=>['GET','OPTIONS'].includes(r.method)&&!r.headers.cookie&&!r.headers.authorization&&r.url!='/out/'))
assert.ok(await p.evaluate(()=>document.documentElement.scrollWidth<=innerWidth))
console.log(width,'PASS',requests.length)
await p.close()
}
}finally{await browser.close();peer.close()}
