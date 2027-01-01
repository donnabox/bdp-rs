use serde_json::{json,Value};
use crate::{reflection::Reflection,local::Local,VERSION,id_path,pct_encode,response};
use anyhow::{ensure,bail};
use clap::{ValueEnum,CommandFactory};
#[derive(Parser)]
struct Global{
 #[arg(long="output-format",global=true,value_enum)]
 output_mode:Option<OutputMode>
}
include!("type_word.rs");
include!("write_flags.rs");
struct Client<'a>{base:Option<&'a str>,local:&'a Local, exchanges:Vec<Value>, supplied:Option<&'a [Value]>, pending:Option<Value>, unsettled:bool}
include!("live_call.rs");
impl Client<'_>{
 fn send(&mut self,path:&str,fmt:&str,args:Option<Value>)->Result<Value>{
 let res=self.exchange(path,fmt,args)?;
 ensure!(res["status"]==200,"status {}",res["status"]);
 Ok(res)
 }
 fn exchange(&mut self,path:&str,fmt:&str,args:Option<Value>)->Result<Value>{
 let accept=match fmt{"markdown"=>"text/markdown","json"=>"application/json","jsonl"=>"application/jsonl","page"=>"application/json;bdp=page",_=>bail!("unsupported format")};
 let mut req=json!({"path":path,"method":"GET","headers":{"Accept":accept,"BDP-Version":VERSION},"body":""});
 if let Some(arguments)=args{
 req["method"]="POST".into();req["headers"]["Content-Type"]="application/json".into();
 req["body"]=json!({"arguments":arguments,"outputFormat":fmt}).to_string().into();
 }
 let res=if let Some(inputs)=self.supplied{
 ensure!(req["method"]=="GET","Live mode is read-only");
 let Some(reply)=inputs.get(self.exchanges.len()) else{
    self.pending=Some(req); bail!("awaiting response")
 };
 ensure!(reply["request"]==req,"live request sequence changed");
 reply["response"].clone()
 }else{response(self.local,&req)};
 self.exchanges.push(json!({"request":req,"response":res}));
 Ok(res)
 }
 fn get(&mut self,path:&str)->Result<Value>{
 let res=self.send(path,"json",None)?;
 let raw=res["body"].as_str().unwrap_or_default();
 ensure!(crate::unique_names(raw.as_bytes()),"Invalid JSON response");
 Ok(serde_json::from_str(raw)?)
 }
 fn catalog(&mut self)->Result<Reflection>{
 ensure!(self.get("/")?["version"]==VERSION,"version mismatch");
 let caps=self.get("/-/capabilities")?;
 ensure!(caps["intrinsics"]["call"].is_object(),"Call not offered");
 Reflection::new(self.base,caps,self.get("/-/operations")?,self.get("/-/list?includeSystem=true&type=Package")?)
 }
 fn post(&mut self,row:&Value,fmt:&str,args:Value)->Result<Value>{
 let id=row["id"]["id"].as_str().unwrap();
 let path=format!("/{}",id_path(id).map_err(Refusal)?);
 ensure!(self.get(&path)?==*row,"operation changed");
 self.send(&format!("{path}/-/call"),fmt,Some(args))
 }
 fn execute(&mut self,mut argv:Vec<String>)->Result<String>{
 if argv.first().is_some_and(|s|s=="bdp"){argv.remove(0);}
 let mut global=vec!["bdp".to_string()];let mut words=vec![];let mut it=argv.into_iter();
 while let Some(w)=it.next(){
 if w=="--"{words.push(w);words.extend(it);break}
 if w=="--output-format"{global.push(w);global.push(it.next().ok_or_else(||anyhow::anyhow!("missing output format"))?)}
 else if w.starts_with("--output-format="){global.push(w)}
 else{words.push(w)}
 }
 let fmt=Global::try_parse_from(global)?.output_mode;
 let help=words.first().is_some_and(|s|s=="help");
 if help{words.remove(0);words.push("--help".into())}
 if self.supplied.is_some(){
   let verb=words.first().map(String::as_str).unwrap_or("");
   let intrinsic=matches!(verb,"show"|"list"|"types"|"operations"|"scope"|"service"|"capabilities"|"revisions");
   if !intrinsic {
     let end=words.iter().take_while(|w|w.as_str()!="--").position(|w|w=="--help"||w=="-h")
         .or_else(||words.is_empty().then_some(0));
     ensure!(self.base.is_some(),"Live mode requires the selected service URL.");
     let Some(end)=end else {
       ensure!(!matches!(verb,"core"|"create"|"update"|"delete"), "Live mode supports intrinsic reads and safe domain commands only.");
       ensure!(matches!(fmt,None|Some(OutputMode::Json)), "Live installed commands require JSON output");
       let visible=self.catalog()?;
       return self.live_call(&visible,&words)
     };
     let commands=self.catalog()?.live_catalog()?.published_help(&words[..end])?;
     let intro=if end==0 {
        "Live BDP · anonymous intrinsic reads and safe domain commands (JSON GET).\nReads: scope, service, capabilities, types, operations, list, show, revisions\nConnections: connect, disconnect, remote\n\n"
     }else{
        "Live mode can run safe domain commands via anonymous JSON GET. Arguments appear in the URL.\n\n"
     };
     return Ok(format!("{intro}{commands}"))
   }
 }
 let core=words.first().is_some_and(|s|s=="core");
 if core{words.remove(0);}
 let first=words.first().map(String::as_str).unwrap_or("");
 let text=|v:Value|v["body"].as_str().unwrap_or("").to_owned();
 let format=match fmt.unwrap_or(if matches!(first,"scope"|"revisions"){OutputMode::Json}else{OutputMode::Markdown}){
 OutputMode::Json=>"json",OutputMode::Markdown=>"markdown",OutputMode::Page=>"page",OutputMode::Jsonl=>"jsonl",_=>bail!("unsupported format")
 };
 if !core&&!matches!(first,"show"|"list"|"create"|"update"|"delete"|"types"|"operations"|"scope"|"service"|"capabilities"|"revisions"){
 let visible=self.catalog()?;let projected=visible.catalog()?;
 if let Some(i)=words.iter().take_while(|w|w.as_str()!="--").position(|w|w=="--help"||w=="-h").or_else(||words.is_empty().then_some(0)){
 let h=projected.published_help(&words[..i])?;
 return Ok(if i==0{format!("{}\n{}",Command::command().render_help(),h)}else{h})
 }
 let call=projected.parse(&words)?;
 let row=visible.domains().find(|r|r["id"]["id"]==call.address).ok_or_else(||anyhow::anyhow!("operation disappeared"))?;
 ensure!(visible.binding(row).is_some(),"unverified package");
 return Ok(text(self.post(row,format,Value::Object(call.arguments))?))
 }
 if core&&matches!(first,"scope"|"service"|"capabilities"){bail!("not a Core command")}
 let app=if core{"bdp core"}else{"bdp"};
 let (words,extra,lookup)=if matches!(first,"create"|"update"){self.project_write(&words)?}else{(words.clone(),String::new(),None)};
 let parsed=Command::try_parse_from(std::iter::once(app.to_string()).chain(words.clone()));
 let cmd=match parsed{Ok(v)=>v,Err(e) if e.exit_code()==0||words.is_empty()=>return Ok(e.to_string()+&extra),Err(e)=>return Err(e.into())};
 let (cached,inventory)=lookup.unzip();
 let visible=if self.supplied.is_some(){None}else if cached.is_some(){cached}else if core||matches!(cmd,Command::List{..}|Command::Create(_)|Command::Update(_)|Command::Delete{..}){Some(self.catalog()?)}else{None};
 let op=visible.as_ref().map(|v|v.member(first)).transpose()?;
 let args=match cmd{
 Command::Scope=>{ensure!(format=="json","scope requires JSON");return Ok(json!({"service":self.get("/")?,"capabilities":self.get("/-/capabilities")?}).to_string())},
 Command::Operations|Command::Types|Command::Service|Command::Capabilities=>{
 let path=if first=="service"{"/".to_string()}else{format!("/-/{first}")};return Ok(text(self.send(&path,format,None)?))},
 Command::Revisions{id,limit,after}=>{
 let mut path=format!("/{}/-/revisions",id_path(&id).map_err(Refusal)?);
 let mut q=vec![];if let Some(l)=limit{q.push(format!("limit={l}"))}if let Some(a)=after{q.push(format!("after={}",pct_encode(&a)))}
 if !q.is_empty(){path.push('?');path.push_str(&q.join("&"))}
 return Ok(text(self.send(&path,format,None)?))
 },
 Command::Show{ids,target,projection}=>{
 let refs=ids.into_iter().chain(target).map(reference).collect::<Result<Vec<_>>>()?;
 let select=projection.parse()?;
 ensure!(select.as_ref().is_none_or(|v|v.get("expand").is_none()),"expansion unavailable");
 let mut values=vec![];
 for(id,pin)in refs{
 if let Some(op)=op{
 let mut a=json!({"target":{"id":id}});
 if let Some(p)=pin{a["target"]["rev"]=p.into()}
 if let Some(v)=&select{a["select"]=v.clone()}
 values.push(text(self.post(op,format,a)?));
 }else{
 let mut path=format!("/{}",id_path(&id).map_err(Refusal)?);let mut q=vec![];
 if let Some(p)=pin{q.push(format!("revision={}",pct_encode(&p)))}
 if let Some(v)=&select{q.push(format!("select={}",pct_encode(&v.to_string())))}
 if !q.is_empty(){path.push('?');path.push_str(&q.join("&"))}
 values.push(text(self.send(&path,format,None)?));
 }}
 return Ok(values.join("\n"))
 },
 Command::List{projection,include_system,limit,scan,after_id,sort,predicates,type_name,exact_type,authority}=>{
 if self.supplied.is_some(){
 ensure!(projection.parse()?.is_none()&&sort.is_empty()&&predicates.is_empty()&&type_name.is_none()&&exact_type.is_none()&&authority.is_none(),"Live List supports --include-system, --limit, --scan and --after-id");
 let mut path="/-/list".to_string();
 let mut q=vec![];
 if include_system{q.push("includeSystem=true".to_string())}
 if let Some(n)=limit{q.push(format!("limit={n}"))}
 if scan{q.push("orderById=true".to_string())}
 if let Some(bound)=after_id{q.push(format!("afterId={}",pct_encode(&bound)))}
 if !q.is_empty(){path.push('?');path.push_str(&q.join("&"))}
 return Ok(text(self.send(&path,format,None)?))
 }
 ensure!(!scan&&after_id.is_none(),"installed Core List disables sorting and comparisons required by --scan");
 ensure!(projection.parse()?.is_none()&&sort.is_empty()&&predicates.is_empty()&&type_name.is_none()&&exact_type.is_none()&&authority.is_none(),"List selector, sort and conditions unavailable");
 let mut a=json!({});if include_system{a["includeSystem"]=true.into()}if let Some(l)=limit{ensure!(l<=op.unwrap()["body"]["limits"]["maxResultSize"].as_u64().unwrap_or(u64::MAX),"limit exceeds offer");a["limit"]=l.into()}a
 },
 write @ (Command::Create(_)|Command::Update(_))=>{
 let mut a:Value=serde_json::from_str(&match write{Command::Create(v)=>v.arguments()?,Command::Update(v)=>v.arguments()?,_=>unreachable!()})?;
 if let Some(word)=a["type"].as_str(){
 let types=match inventory{Some(v)=>v,None=>self.get("/-/types")?};
 a["type"]=type_word(word,a.get("authority"),&visible.as_ref().unwrap().packages,types.as_array().ok_or_else(||anyhow::anyhow!("Incomplete type inventory"))?)?.into();
 }
 a
 },

 Command::Delete{guard,if_affected,cascade,dry_run}=>include!("delete.rs")
 };
 let op=op.unwrap();
 let member=self.local.installed_member(op).ok_or_else(||anyhow::anyhow!("unverified member"))?;
 member.validate(&format!("{}/",crate::BASE),&args).map_err(|_|anyhow::anyhow!("invalid or unsupported arguments"))?;
 Ok(text(self.post(op,format,args)?))
 }
}
pub fn cli(s:&Local,x:&Value,base:Option<&str>,live:Option<&[Value]>)->Value{
 let mut client=Client{base,local:s,exchanges:vec![],supplied:live,pending:None,unsettled:false};
 let result=serde_json::from_value(x.clone()).map_err(anyhow::Error::from).and_then(|a|client.execute(a));
 if let Some(request)=client.pending{return json!({"pending":request})}
 let (mut stdout,stderr,exit)=match result{Ok(out)=>(out,String::new(),0),Err(e)=>{
 let last=client.exchanges.last().map(|v|&v["response"]);
 if let Some(r)=last.filter(|r|!client.unsettled&&r["status"]!=200){(r["body"].as_str().unwrap_or("").to_owned(),format!("Error: {e}\n"),4)}else{(String::new(),format!("Error: {e}\n"),1)}
 }};
 if !stdout.is_empty()&&!stdout.ends_with('\n'){stdout.push('\n')}
 json!({"stdout":stdout,"stderr":stderr,"exit":exit,"exchanges":client.exchanges})
}
