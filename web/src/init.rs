impl Local{
 pub fn new()->Self{
 let c=Installation::new();
 let db=crate::store::InMemScope::new("play");
 let system=c.points().iter().filter(|(_,v)|crate::protected(v)).map(|(id,v)|crate::Revision{id:id.clone(),rev:v["id"]["rev"].as_str().unwrap().into(),operation:"create".into(),representation:v.to_string()}).collect();
 Self{graph_writes:false,trace_calls:false,catalog:Some(Arc::new(c)),history:Default::default(),positions:Default::default(),store:Memory{db,system},mount:String::new(),base:crate::BASE.into(),authority:"playground.invalid".into()}
 }
}
impl Local{pub fn installed_member(&self,op:&serde_json::Value)->Option<crate::binding::Member>{
 let c=self.catalog.as_ref()?;let id=op["id"]["id"].as_str()?;
 if c.points().get(id)?!=op{return None}c.callable(id)
}}
