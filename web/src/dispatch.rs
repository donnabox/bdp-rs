const CORE:&str="urn:bdp:rc7:7073a5cac4917afd3ac9159e5b7e446cd20b090255fadf7e09dcd03b17060bf4:core";
const MODEL:&str="urn:bdp:rc7:7073a5cac4917afd3ac9159e5b7e446cd20b090255fadf7e09dcd03b17060bf4:model";
impl Reflection{
 pub fn new(caps:Value,rows:Value,pkgs:Value)->anyhow::Result<Self>{
 let base=format!("{}/",BASE);
 let rows:Vec<Value>=serde_json::from_value(rows)?;
 let packages=serde_json::from_value(pkgs)?;
 anyhow::ensure!(rows.iter().all(|r|r["type"]=="Operation"&&whole(&base,&caps,r)),"invalid inventory");
 Ok(Self{base,caps,rows,packages})
 }
 pub fn catalog(&self)->anyhow::Result<project::Catalog>{
 Ok(project::Catalog::published(self.domains().map(|row|(row,self.binding(row))),|w|matches!(w,"core"|"help"|"list"|"show"|"update"|"create"|"delete"|"operations"|"types"|"scope"|"service"|"capabilities"|"revisions"))?)
 }
 pub fn member(&self,member:&str)->anyhow::Result<&Value>{
 let mut found=self.rows.iter().filter(|r|r["body"]["packageAuthority"]==CORE&&r["body"]["memberName"]==member);
 let r=found.next().ok_or_else(||anyhow::anyhow!("no installed member"))?;
 anyhow::ensure!(found.next().is_none()&&self.binding(r).is_some_and(|v|v["body"]["name"]=="core"),"invalid Core binding");
 Ok(r)
 }
}
