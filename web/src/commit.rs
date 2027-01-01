pub async fn mutate_attributed(store:&Memory,c:&Installation,base:&str,m:Member,a:&Value,_:Option<&()>)->Result<ResultRow,FailureAt>{
 m.validate(base,a).map_err(Before)?;
 let cut=store.journal().await.map_err(|_|Unavailable)?;
 let old=cut.revisions.iter().rev().find(|r| r.id==a["target"]["id"].as_str().unwrap_or("") && !r.id.starts_with("sys/"));
 let old_doc=old.and_then(|r|serde_json::from_str::<Value>(&r.representation).ok());
 let name=old_doc.as_ref().filter(|r|r["retired"]!=true).and_then(|v|v["type"].as_str()).or_else(||a["type"].as_str()).unwrap_or("");
 let alt=c.lookup_type(name).ok().flatten().and_then(|(owner,key)|{
 let entry=match key{"Issue"=>c.for_demo("Issue"),"Memory"=>c.for_demo("Memory"),_=>return None};
 (entry.authority()==owner).then_some(entry)
 });
 let c=alt.as_ref().unwrap_or(c);
 match plan(c,m,a,&cut)?{
 Decision::Preview(v)=>Ok(v),
 Decision::Apply(w)=>{
 let (ids,tx)=store.db.apply_one_local(w)?;let transaction=tx.map(|t|t.0.to_string());
 let row=store.db.rows().into_iter().rev().find(|r| r.id==ids[0].id.0.as_ref()).ok_or(Unknown)?;
 let value=if m==Member::Delete{json!({"dryRun":false,"cascadeRequired":false,"affected":[{"id":row.id,"rev":row.rev}]})}else{serde_json::from_str(&row.representation).map_err(|_|Unknown)?};
 Ok(ResultRow{value,transaction})
 }
 }
}
