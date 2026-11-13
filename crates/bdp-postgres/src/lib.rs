//! Postgres-backed BDP scope — the event-sourced store (Shelly, charter priority #1).
//!
//! Architecture: the `resources` append-only revision log is the source of truth; the `edges`
//! table is a materialized projection of every ref-property (the traversal AND
//! constraint-enforcement surface); a transaction = an atomic log-append + projection update;
//! the changefeed IS the log tailed by a cursor. See `migrations/0001_init.sql`.
//!
//! Skeleton: the connection pool and queries get wired next. `get` returns a Backend stub so the
//! crate compiles and the shape is pinned.

use bdp_primitives::*;

/// A postgres-backed, opened BDP scope.
pub struct PgScope {
    // pool: sqlx::PgPool,   // added when the write/read path is wired
    pub scope: Scope,
}

impl PgScope {
    pub fn new(scope: Scope) -> Self {
        Self { scope }
    }
}

impl BdpScope for PgScope {
    fn capabilities(&self) -> Vec<PrimitiveCapabilities> {
        // Advertised as each primitive is wired. `get` is mandatory and always present.
        vec![PrimitiveCapabilities::Get(GetCaps { selector: false })]
    }

    async fn get(
        &self,
        _r: &ResourceId,
        _selector: Option<&Selector>,
    ) -> Result<BdpResult<Representation>, BdpError> {
        Err(BdpError::Backend("PgScope::get not wired yet".into()))
    }
}
