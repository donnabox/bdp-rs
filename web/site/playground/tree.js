import {wire} from './contract.js'
const root = document.getElementById('tree')
const text = (tag,value) => Object.assign(document.createElement(tag),{textContent:value})
let current='policies/code-flow'
export function refresh(session,add,show,reset=false,captured) {
  const request={method:'GET',path:'/-/list?includeSystem=true',headers:{Accept:'application/json','BDP-Version':wire}}
  const response=captured ?? session.request(request)
  add({request,response},'Browse',false)
  if(response.status!==200){root.textContent='List unavailable. Inspect exchange history.';return}
  const rows=JSON.parse(response.body)
  if(!Array.isArray(rows))throw Error('Expected an array of beads')
  const scroll=reset?0:root.scrollTop
  const opened=new Set([...root.querySelectorAll('details[open]')].map(el=>el.dataset.key))
  if(reset)current=captured ? '' : 'policies/code-flow'
  root.replaceChildren()
  function branch(parent,label,key,initial=true){
    const details=document.createElement('details')
    details.dataset.key=key
    details.open=reset?initial:opened.has(key)
    const items=document.createElement('div')
    details.append(text('summary',label),items)
    parent.append(details)
    return items
  }
  function leaf(parent,row,label,kind){
    const b=text('button',label)
    b.title=row.id.id
    b.append(text('small',kind))
    b.setAttribute('aria-current',String(current===b.title))
    b.onclick=()=>{
      current=b.title
      for(const sibling of root.querySelectorAll('button'))sibling.setAttribute('aria-current',String(b===sibling))
      show(current)
    }
    parent.append(b)
  }
  const ordinary=rows.filter(r=>!r.id.id.startsWith('sys/') && !['Package','PackageDefinition','Operation','BeadType'].includes(r.type))
  const data=branch(root,'Beads · '+ordinary.length,'beads')
  for(const row of ordinary)leaf(data,row,row.id.id,row.type)
  const bindings=rows.filter(r=>r.type==='Package' && r.id.id.startsWith('sys/packages/'))
  const packages=branch(root,'Packages · '+bindings.length,'packages')
  const index=new Map(rows.map(r=>[r.id.id,r]))
  for(const row of bindings){
    const name=row.body.name
    const group=branch(packages,name,row.id.id,name==='demo')
    leaf(group,row,'Binding','Package')
    const definition=index.get(row.body.definition?.id)
    if(definition)leaf(group,definition,'Definition','')
    for(const [member,ref] of Object.entries(row.body.members)){
      const item=index.get(ref.id)
      if(item)leaf(group,item,member,item.type==='BeadType'?'Type':item.type)
    }
  }
  if (captured && response.headers.Link) root.append(text('small','First page only. Inspect Link in Raw.'))
  root.scrollTop=scroll
}
