impl InMemScope{
 pub(crate) fn apply_one_local(&self,w:Write)->Result<(Vec<ResourceId>,Option<Transaction>),BdpError>{self.commit_locked(&mut self.store.write().unwrap(),&[w],false,EdgeMode::Installed)}
 pub(crate) fn rows(&self)->Vec<crate::Revision>{
 let store=self.store.read().unwrap();
 let mut live=std::collections::BTreeMap::new();
 store.log.iter().map(|r|{
 if r.op!="delete"{live.insert(&r.id,r);}
 let origin=live[&r.id];
 let mut v=serde_json::json!({"id":{"id":r.id,"rev":r.rev},"type":origin.kind,"createdAt":r.created_at,"storageClass":"ephemeral","body":r.properties.as_ref().map(|s|serde_json::from_str::<serde_json::Value>(s).unwrap())});
 if let Some(a)=&origin.type_id{v["authority"]=a.clone().into()}
 if r.op=="delete"{v["retired"]=true.into();v["body"]=serde_json::Value::Null;}
 if let Some(m)=&r.metadata{if m!="{}"{v["metadata"]=serde_json::from_str(m).unwrap()}}
 crate::Revision{id:r.id.clone(),rev:r.rev.clone(),operation:r.op.clone(),representation:v.to_string()}
 }).collect()
 }
}
