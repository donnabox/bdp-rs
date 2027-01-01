const CORE:&str="urn:bdp:rc7:7073a5cac4917afd3ac9159e5b7e446cd20b090255fadf7e09dcd03b17060bf4:core";
const MODEL:&str="urn:bdp:rc7:7073a5cac4917afd3ac9159e5b7e446cd20b090255fadf7e09dcd03b17060bf4:model";
impl Reflection{
 pub fn new(origin:Option<&str>,caps:Value,rows:Value,pkgs:Value)->anyhow::Result<Self>{
 let base=origin.map(str::to_owned).unwrap_or_else(||format!("{}/",BASE));
 let rows:Vec<Value>=serde_json::from_value(rows)?;
 let packages=serde_json::from_value(pkgs)?;
 anyhow::ensure!(rows.iter().all(|r|r["type"]=="Operation"&&whole(&base,&caps,r)),"invalid inventory");
 Ok(Self{base,caps,rows,packages})
 }
 // Live help reflects the selected service, including its installed Core commands.
 // This catalog is for display only. Never use it to dispatch through the sandbox.
 pub fn live_help(&self, topic:&[String])->anyhow::Result<String>{
 let rows=self.rows.iter().filter(|r|r["authority"]==MODEL && r["body"]["packageAuthority"].is_string());
 let catalog=project::Catalog::published(rows.map(|row|(row,self.binding(row))),|w|matches!(w,
 "connect"|"disconnect"|"remote"|"help"|"list"|"show"|"update"|"create"|"delete"|"operations"|"types"|"scope"|"service"|"capabilities"|"revisions"))?;
 Ok(catalog.published_help(topic)?)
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
