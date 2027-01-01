use super::*;
use crate::{predicates::Predicates, selector::Selector};
use std::collections::BTreeMap;
#[derive(Debug, PartialEq)]
pub enum ReadError {
    Missing,
    Retired,
    Invalid,
    Unavailable,
}

pub struct View<'a> {
    pub catalog: Option<&'a Installation>,
    pub cut: Journal,
}

impl View<'_> {
    pub fn show(
        &self,
        id: &str,
        pin: Option<&str>,
        select: Option<&Selector>,
    ) -> Result<String, ReadError> {
        self.selected(id, pin, select).map(|(row, _)| row)
    }

    // Retain the authorized source for presentation lookup on this exact read.
    pub fn selected(
        &self,
        id: &str,
        pin: Option<&str>,
        select: Option<&Selector>,
    ) -> Result<(String, Option<&str>), ReadError> {
        use ReadError::*;
        if pin == Some("") {
            return Err(Invalid);
        }
        if let Some(c) = self.catalog {
            if let Some(row) = c.points().get(id).filter(|r| !protected(r)) {
                if pin.is_some_and(|p| row["id"]["rev"] != p) {
                    return Err(Missing);
                }
                return match select {
                    None => Ok(row.to_string()),
                    Some(s) => s.installed(c, id).map_err(|_| Unavailable)?.ok_or(Missing),
                }
                .map(|row| (row, None));
            }
        }
        let r = self
            .cut
            .revisions
            .iter()
            .rev()
            .find(|r| r.id == id && pin.is_none_or(|p| r.rev == p))
            .ok_or(Missing)?;
        if pin.is_none() && r.operation == "delete" {
            return Err(Retired);
        }
        match select {
            None => Ok(r.representation.clone()),
            Some(s) => s.project(&r.representation).map_err(|_| Unavailable),
        }
        .map(|row| (row, Some(r.representation.as_str())))
    }

    pub fn list(
        self,
        system: bool,
        limit: usize,
        query: &BTreeMap<String, String>,
    ) -> Result<Vec<String>, ReadError> {
        let filter = Predicates::bind(query, self.catalog).map_err(|_| ReadError::Invalid)?;
        let mut heads = BTreeMap::new();
        for r in self.cut.revisions {
            if r.operation == "delete" {
                heads.remove(&r.id);
            } else {
                heads.insert(r.id, r.representation);
            }
        }
        if system {
            if let Some(c) = self.catalog {
                for (id, v) in c.points() {
                    if protected(v) {
                        if !heads.contains_key(id) {
                            return Err(ReadError::Unavailable);
                        }
                        continue;
                    }
                    if heads.insert(id.clone(), v.to_string()).is_some() {
                        return Err(ReadError::Unavailable);
                    }
                }
            }
        }
        let mut items = vec![];
        // BTreeMap keys are decoded IDs. Bound precedes filtering, limit and paging.
        for (id, text) in heads {
            if query.get("afterId").is_some_and(|bound| &id <= bound) {
                continue;
            }
            if !system && id.starts_with("sys/") {
                continue;
            }
            if filter.matches(&text).map_err(|_| ReadError::Unavailable)? {
                items.push(text);
                if items.len() == limit {
                    break;
                }
            }
        }
        Ok(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    #[ignore = "requires BDP_DOCUMENTS and disposable BDP_PG"]
    async fn installed_points() {
        let c = crate::workspace::tests::install();
        let conn = std::env::var("BDP_PG").unwrap();
        let store = PgScope::connect(&conn, crate::store::token())
            .await
            .unwrap();
        let store = crate::workspace::open::admit(store, &c, true)
            .await
            .unwrap();
        let view = || async {
            View {
                catalog: Some(&c),
                cut: store.journal().await.unwrap(),
            }
        };
        let empty = BTreeMap::new();
        assert!(view().await.list(false, 0, &empty).unwrap().is_empty());
        let v = view().await;
        for (id, row) in c.points() {
            let whole = v.show(id, None, None).unwrap();
            if protected(row) {
                assert!(matches_record(
                    row,
                    &serde_json::from_str(&whole).unwrap(),
                    Context::Point
                ));
            } else {
                assert_eq!(whole, row.to_string());
            }
            let pin = row["id"]["rev"].as_str().unwrap();
            assert_eq!(v.show(id, Some(pin), None).unwrap(), whole);
            assert_eq!(v.show(id, Some("wrong"), None), Err(ReadError::Missing));
        }
        let filter = BTreeMap::from([("type".into(), "model/PackageDefinition".into())]);
        assert_eq!(view().await.list(true, 0, &filter).unwrap().len(), 3);
        let base = "http://127.0.0.1/v-bdp/";
        for id in ["sysadmin/x", "a", "x/sys/y"] {
            mutate(&store,&c,base,Member::Create,&json!({"type":"Bin","requestedId":{"kind":"exact","value":id},"body":{"rack":"A"}})).await.unwrap();
        }
        let list = view().await.list(true, 0, &empty).unwrap();
        assert_eq!(list.len(), 32);
        assert_eq!(view().await.list(true, 2, &empty).unwrap(), list[..2]);
        assert_eq!(view().await.list(false, 0, &empty).unwrap().len(), 3);
        let filter = BTreeMap::from([
            ("type".into(), "warehouse/Bin".into()),
            ("body.rack".into(), "A".into()),
        ]);
        assert_eq!(view().await.list(true, 0, &filter).unwrap().len(), 3);
    }
}
