use std::task::{Context,Poll,Waker};
fn ready<F:Future>(f:F)->F::Output{
 let Poll::Ready(v)=std::pin::pin!(f).poll(&mut Context::from_waker(Waker::noop())) else{panic!("not immediate")}; v
}
fn response(s:&local::Local,r:&Value)->Value{
 let method=r["method"].as_str().unwrap_or("GET");
 let path=r["path"].as_str().unwrap_or("");
 let mut req=http::Request::builder().method(method).uri(path);
 let mut host=false;
 if let Some(h)=r["headers"].as_object(){for(k,v)in h{
 if k.eq_ignore_ascii_case("host"){host=true}
 req=req.header(k,v.as_str().unwrap_or(""));
 }}
 if !host{req=req.header("host","playground.invalid")}
 let bytes=bytes::Bytes::from(r["body"].as_str().unwrap_or("").to_string());
 let a=match req.body(bytes){
 Ok(req) if !path.contains('#')&&path.starts_with('/')=>ready(s.respond(req)).unwrap(),
 _=>local::invalid()
 };
 let headers:BTreeMap<_,_>=a.headers().iter().map(|(k,v)|{
 let name=match k.as_str(){"bdp-version"=>"BDP-Version","content-type"=>"Content-Type","link"=>"Link","cache-control"=>"Cache-Control","vary"=>"Vary","allow"=>"Allow",n=>n};
 (name,v.to_str().unwrap_or(""))
 }).collect();
 json!({"status":a.status().as_u16(),"headers":headers,"body":std::str::from_utf8(a.body()).unwrap()})
}
fn init()->local::Local{
 let s=local::Local::new();
 let body=json!({"arguments":{"requestedId":{"kind":"exact","value":"policies/code-flow"},"type":"Policy","body":{"title":"Code flow policy","body":"Branch from `main`. Merge only after CI passes."}},"outputFormat":"json"});
 let r=response(&s,&json!({"method":"POST","path":"/sys/packages/core/create/-/call","headers":{"content-type":"application/json","accept":"application/json"},"body":body.to_string()}));
 assert_eq!(r["status"],200);
 for (id,kind,fields) in [
 ("issues/review","Issue",json!({"title":"Review the code flow","description":"Check the **merge policy** before the next release.\n\n- Read `policies/code-flow`.\n- Verify that a failing check blocks the merge.","closed":false})),
 ("issues/checks","Issue",json!({"title":"Enable checks","description":"Enabled **required checks** on `main`. A failing build now blocks the merge.","closed":true})),
 ("memories/merge","Memory",json!({"title":"Merge rule","body":"Wait for green CI.\n\nA passing build belongs to one revision. **Run the checks again** after rebasing."}))]{
 let req=json!({"arguments":{"requestedId":{"kind":"exact","value":id},"type":kind,"body":fields},"outputFormat":"json"});
 let r=response(&s,&json!({"method":"POST","path":"/sys/packages/core/create/-/call","headers":{"content-type":"application/json","accept":"application/json"},"body":req.to_string()}));
 assert_eq!(r["status"],200);
 }
 s
}
thread_local!{
 static SESSION:local::Local=init();
 static BUF:RefCell<Vec<u8>>=RefCell::new(Vec::new());
}
#[unsafe(no_mangle)]pub extern "C" fn reserve(n:usize)->*mut u8{
 BUF.with_borrow_mut(|v|{v.resize(n,0);v.as_mut_ptr()})
}
#[unsafe(no_mangle)]pub extern "C" fn invoke()->usize{
 BUF.with_borrow_mut(|v|{let x:Value=serde_json::from_slice(v).unwrap();let answer=if let Some(raw)=x.get("descriptor").and_then(Value::as_str){
 let valid=crate::unique_names(raw.as_bytes()) && serde_json::from_str::<Value>(raw).ok().is_some_and(|d|{
    d["version"]==crate::VERSION && crate::create::compile("ServiceDescriptor").is_valid(&d)
 });
 Value::Bool(valid)
 }else{SESSION.with(|s|if let Some(args)=x.get("argv"){current::cli(s,args,x["base"].as_str(),x.get("live").and_then(Value::as_array).map(Vec::as_slice))}else{response(s,&x)})};*v=answer.to_string().into_bytes();v.len()})
}
#[unsafe(no_mangle)]pub extern "C" fn output()->*const u8{BUF.with_borrow(|v|v.as_ptr())}
