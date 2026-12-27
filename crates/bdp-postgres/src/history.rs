//! Snapshot for an isolated, anonymous, PG installation.
//! Preserve jsonb values directly instead of passing them through a float.
use super::*;
mod evidence;
pub use evidence::WriterEvidence;
mod trace;
pub use trace::Trace;

pub struct Revision {
    pub id: String,
    pub rev: String,
    pub ordinal: i64,
    pub transaction: String,
    pub operation: String,
    pub representation: String,
}

pub struct Journal {
    pub trace: Trace,
    pub epoch: String,
    pub revisions: Vec<Revision>,
}

impl Journal {
    /// Checkpoint of this exact snapshot, including settlements without writes.
    pub fn position(&self) -> i64 {
        self.revisions
            .last()
            .map_or(0, |r| r.ordinal)
            .max(self.trace.frames.keys().next_back().copied().unwrap_or(0))
    }
}

/// A preview never hands the adapter a write.
pub enum Decision<R> {
    Preview(R),
    Apply(Write),
    /// Closed application graph whose occurrences are resolved by the
    /// planner from authoritative bodies, not native adjacency heuristics.
    Application(Write),
}

impl PgScope {
    /// One ordinary workspace mutation. Acquire the scope lock before reading
    /// state so a waiting planner observes the preceding commit. All writers
    /// to this dedicated database must use the same transaction lock.
    /// Validate the exact revision and prepare the receipt before committing.
    /// A failed planner, renderer or canceled task drops the transaction.
    pub async fn write_one<R, E: From<BdpError>>(
        &self,
        plan: impl FnOnce(&Journal) -> Result<Decision<R>, E>,
        render: impl FnOnce(&Revision, Option<String>) -> Result<R, E>,
    ) -> Result<R, E> {
        self.write_attributed(None, plan, render).await
    }

    /// Same transaction and no-op behavior as write_one. Attribution is
    /// scoped to the new revision, never to the session or prior head.
    pub async fn write_attributed<R, E: From<BdpError>>(
        &self,
        evidence: Option<&WriterEvidence>,
        plan: impl FnOnce(&Journal) -> Result<Decision<R>, E>,
        render: impl FnOnce(&Revision, Option<String>) -> Result<R, E>,
    ) -> Result<R, E> {
        let mut writer = self
            .writer
            .as_ref()
            .ok_or_else(|| BdpError::Backend("no writer".into()))?
            .lock()
            .await;
        let tx = writer.transaction().await.map_err(be)?;
        tx.query_one(
            "select pg_advisory_xact_lock(hashtextextended($1, 623))",
            &[&self.scope_name],
        )
        .await
        .map_err(be)?;
        let mut scoped = PgScope {
            traced: self.traced,
            common: self.common,
            importing: false,
            changed: false,
            client: tx,
            scope_name: self.scope_name.clone(),
            writer: None,
        };
        let (write, mode) = match plan(&scoped.journal().await?)? {
            Decision::Preview(result) => {
                scoped.client.rollback().await.map_err(be)?;
                return Ok(result);
            }
            Decision::Apply(w) => (w, EdgeMode::Native),
            Decision::Application(w) => (w, EdgeMode::Installed),
        };
        let txn = Uuid::new_v4().to_string();
        let saved = scoped.apply_record(&write, &txn, mode, None, evidence).await?;
        let missing = || BdpError::Backend("missing staged revision".into());
        let pin = saved.rev.ok_or_else(missing)?;
        let after = scoped.journal().await?;
        let row = after
            .revisions
            .iter()
            .rev()
            .find(|r| r.id == saved.id.0.as_ref() && r.rev == pin.0.as_ref())
            .ok_or_else(missing)?;
        let result = render(row, scoped.changed.then_some(txn))?;
        scoped.client.commit().await.map_err(be)?;
        Ok(result)
    }
}

impl<C: tokio_postgres::GenericClient + Sync> PgScope<C> {
    /// One MVCC cut including the log identity on an empty scope. Only
    /// the explicit tracing profile can read mixed journals.
    pub async fn journal(&self) -> Result<Journal, BdpError> {
        let rows = self.client.query(
            "with log as (
                select *, case when op='delete' then
                  lag(type_id) over (partition by id order by ordinal)
                  else type_id end as retained_authority,
                  max(ordinal) filter (where op in ('create','revive') or
                  provenance->>'inception'='import' and provenance ? 'source')
                  over (partition by id order by ordinal) as origin
                from resources where scope=$1
             )
             select e.epoch, r.id, r.rev, r.ordinal, r.transaction, r.op, r.type_scope,
              (jsonb_build_object(
               'id',jsonb_build_object('id',r.id,'rev',r.rev),
               'type',r.kind,'body',r.properties,'createdAt',r.created_at,
               'provenance', (r.provenance - 'source' - 'previousRevision' - 'creation')
                 || jsonb_build_object('committedAt',r.committed_at)
                 || case when r.prev_rev is null then '{}'::jsonb
                         else jsonb_build_object('previousRevision',r.prev_rev) end
                 || case when first.provenance->>'inception'='import' then
                      case when first.provenance->'source' ? 'creation'
                        then jsonb_build_object('creation',first.provenance#>'{source,creation}')
                        else '{}'::jsonb end
                    when first.op in ('create','revive') then
                      jsonb_build_object('creation',
                         (first.provenance - 'inception' - 'previousRevision' - 'source')
                         || jsonb_build_object('committedAt',first.committed_at))
                    else '{}'::jsonb end)
               || case when r.retained_authority is null then '{}'::jsonb else jsonb_build_object('authority',r.retained_authority) end
               || case when r.metadata is null or r.metadata='{}' then '{}'::jsonb else jsonb_build_object('metadata',r.metadata) end
               || case when r.op='delete' then jsonb_build_object('retired',true) else '{}'::jsonb end)::text
             from bdp_change_epochs e left join log r on true
             left join log first on first.ordinal=r.origin and first.id=r.id
             where e.scope=$1 and ($2 or not exists (select from bdp_call_frames where scope=$1))
             union all
             select e.epoch,null,null,f.ordinal,null,null,null,
               (f.fields || jsonb_build_object('epoch',e.epoch,'ordinal',f.ordinal,'at',f.committed_at))::text
             from bdp_change_epochs e join bdp_call_frames f using(scope)
             where $2 and e.scope=$1
             order by 4", &[&self.scope_name,&self.traced]).await.map_err(be)?;
        let epoch = rows
            .first()
            .map(|r| r.get::<_, String>(0))
            .filter(|s| !s.is_empty())
            .ok_or_else(|| BdpError::Backend("missing epoch or mixed journal".into()))?;
        let mut revisions = Vec::new();
        let mut trace = Trace::default();
        for row in rows {
            if self.traced {
                let Some(n) = row.get::<_, Option<i64>>(3) else {
                    continue;
                };
                if row.get::<_, Option<&str>>(1).is_none() {
                    trace.frame(n, row.get(7))?;
                    continue;
                }
                trace.resource(n, row.get(4))?;
            }
            let Some(id) = row.get::<_, Option<String>>(1) else {
                continue;
            };
            if row.get::<_, Option<String>>(6).is_some() {
                return Err(BdpError::Backend("foreign type scope".into()));
            }
            revisions.push(Revision {
                id,
                rev: row.get(2),
                ordinal: row.get(3),
                transaction: row.get(4),
                operation: row.get(5),
                representation: row.get(7),
            });
        }
        Ok(Journal {
            trace,
            epoch,
            revisions,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::restore::CurrentRow;
    use serde_json::Value;

    #[tokio::test]
    async fn cut_uses_destination_commits_and_only_supplied_creation() {
        let mut scope = crate::tests::scope().await;
        assert!(scope.journal().await.is_err());
        scope.prepare_change_log().await.unwrap();
        let empty = scope.journal().await.unwrap();
        assert!(empty.revisions.is_empty());
        let row=CurrentRow{
            id:Id("example".into()),expected:None,
            body:CreateBody{authority:None,r#type:Kind("Document".into()),metadata:None,
             body:RawJson(Bytes::from_static(br#"{"v":[null,false,0]}"#))},
            created_at:Some(Timestamp("1999-03-09T00:00:00Z".into())),
            source_provenance:Some(RawJson(Bytes::from_static(br#"{"principals":[],"inception":"create","committedAt":"2001-01-01T00:00:00Z","creation":{"principals":[],"committedAt":"2000-01-01T00:00:00Z"}}"#)))
        };
        let first = scope
            .restore_current(std::slice::from_ref(&row), false)
            .await
            .unwrap()
            .remove(0);
        let mut replacement = row;
        replacement.expected = first.rev;
        replacement.body.body = RawJson(Bytes::from_static(br#"{"v":2}"#));
        replacement.source_provenance = None;
        scope.restore_current(&[replacement], false).await.unwrap();
        let cut = scope.journal().await.unwrap();
        assert_eq!(cut.epoch, empty.epoch);
        assert_eq!(cut.revisions.len(), 2);
        let [a, b] = [0, 1]
            .map(|i| serde_json::from_str::<Value>(&cut.revisions[i].representation).unwrap());
        assert_eq!(a["createdAt"], b["createdAt"]);
        assert_eq!(a["body"]["v"], serde_json::json!([null, false, 0]));
        assert_eq!(
            a["provenance"]["creation"]["committedAt"],
            "2000-01-01T00:00:00Z"
        );
        assert_ne!(a["provenance"]["committedAt"], "2001-01-01T00:00:00Z");
        assert!(a["provenance"].get("previousRevision").is_none());
        assert!(a["provenance"].get("source").is_none());
        assert_eq!(b["provenance"]["previousRevision"], a["id"]["rev"]);
        assert!(b["provenance"].get("creation").is_none());
    }

    #[tokio::test]
    async fn current_edits_and_tombstone_retain_creation() {
        let mut scope = crate::tests::scope().await;
        scope.prepare_change_log().await.unwrap();
        let target = ResourceId::head(Scope::This, Id("doc".into()));
        for n in [1, 2] {
            scope
                .put(
                    target.clone(),
                    CreateBody {
                        authority: (n == 2)
                            .then(|| ResourceId::head(Scope::This, Id("urn:example:docs".into()))),
                        r#type: Kind("Document".into()),
                        metadata: None,
                        body: RawJson(format!(r#"{{"n":{n}}}"#).into()),
                    },
                    Guards::default(),
                )
                .await
                .unwrap();
        }
        scope.delete(target, Guards::default()).await.unwrap();
        let cut = scope.journal().await.unwrap();
        assert_eq!(cut.revisions.len(), 3);
        let [a, b, c] = [0, 1, 2]
            .map(|i| serde_json::from_str::<Value>(&cut.revisions[i].representation).unwrap());
        assert_eq!(a["body"]["n"], 1);
        assert_eq!(b["body"]["n"], 2);
        assert!(a.get("authority").is_none());
        assert_eq!(b["authority"], "urn:example:docs");
        assert_eq!(c["authority"], b["authority"]);
        assert_eq!(c["retired"], true);
        assert_eq!(c.get("body"), Some(&Value::Null));
        assert_eq!(
            a["provenance"]["creation"]["committedAt"],
            a["provenance"]["committedAt"]
        );
        for row in [b, c] {
            assert_eq!(row["provenance"]["creation"], a["provenance"]["creation"]);
            assert_eq!(row["provenance"]["inception"], "create");
        }
    }
}
