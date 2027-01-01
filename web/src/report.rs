impl Local {
 async fn report(&self,req:Request<Incoming>)->Result<Answer,Answer>{
 if req.method()!=Method::POST{return Err(method("POST"))}
 let h=req.headers();
 input(h,"application/json")?;
 read_metadata(h,true)?;
 import_key(h,false)?;
 if req.uri().query().is_some(){return Err(invalid())}
 let r=request::decode(req.body()).map_err(|_|invalid())?;
 if r.get("idempotencyKey").is_some()||r.get("calledBy").is_some(){return Err(unsupported())}
 let fmt=delivery(h,false,r["outputFormat"].as_str(),true)?;
 let a=r["arguments"].as_object().ok_or_else(invalid)?;
 if a.keys().any(|k|!matches!(k.as_str(),"kind"|"limit"|"includeClosed")){return Err(invalid())}
 let kind=match a.get("kind"){None=>None,Some(v) if v=="Issue"||v=="Memory"=>v.as_str(),_=>return Err(invalid())};
 let limit=match a.get("limit"){None=>100,Some(v)=>v.as_u64().filter(|n|(1..=100).contains(n)).ok_or_else(invalid)?};
 let closed=match a.get("includeClosed"){None=>false,Some(v)=>v.as_bool().ok_or_else(invalid)?};
 let view=View{catalog:self.catalog.as_deref(),cut:self.store.journal().await.map_err(|_|unavailable())?};
 let demo=&self.catalog.as_ref().unwrap().points()["sys/packages/demo"]["body"]["packageAuthority"];
 let mut rows=vec![];
 for text in view.list(false,usize::MAX,&BTreeMap::new()).map_err(|_|unavailable())?{
 let v:Value=serde_json::from_str(&text).map_err(|_|unavailable())?;
 if &v["authority"]==demo&&kind.is_none_or(|k|v["type"]==k)&&(closed||v["body"]["closed"]!=true){rows.push(v)}
 if rows.len() as u64==limit{break}
 }
 if fmt==Format::Markdown{
 let mut text=format!("# Demo report\n\n{} records\n",rows.len());
 for v in &rows{
 text.push_str(&format!("\n- {}",media::list_row(&self.base,v,self.catalog.as_deref())?))
 }
 return Ok(media::front(&rows,&text))
 }
 Ok(settle(&crate::store::token(),false,200,json!({"kind":"success","value":rows}),None))
 }
}
