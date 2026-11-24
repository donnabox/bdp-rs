//! [`Subject`] — an object-safe mirror of `BdpScope` so the harness can hold a runtime matrix of
//! heterogeneous subjects (`&dyn Subject`). A blanket impl covers every `BdpScope` — backends and
//! `RemoteScope` plug in unchanged. Futures are non-`Send` by design (crate docs).

use bdp_primitives::{
    BdpError, BdpResult, BdpScope, CallValue, ChangeEvent, CreateBody, ExportRecord, Filter, Guards,
    Id, ImportReport, ImportStrategy, JsonPatch, Outcome, Page, PrimitiveCapabilities, RawJson,
    Refusal, Request, Resource, ResolvedResource, ResourceId, ScopeCapabilities, Selector, Write,
};

use crate::BoxFut;

type R<T> = Result<BdpResult<T>, BdpError>;

/// The conformance-facing interface. Every method mirrors `BdpScope`; cases are written against
/// `&dyn Subject` and so run over any backend or transport without change.
pub trait Subject: Send + Sync {
    fn capabilities(&self) -> Vec<PrimitiveCapabilities>;

    /// The scope-wide traits, mirrored from `BdpScope` — cases gate on the DECLARED models.
    fn scope_capabilities(&self) -> ScopeCapabilities;

    fn get<'a>(&'a self, r: &'a ResourceId, sel: Option<&'a Selector>)
        -> BoxFut<'a, R<Resource>>;

    fn resolve<'a>(&'a self, refs: &'a [ResourceId], sel: Option<&'a Selector>)
        -> BoxFut<'a, R<Vec<ResolvedResource>>>;

    fn list<'a>(&'a self, filter: &'a Filter, page: Page) -> BoxFut<'a, R<Vec<ResourceId>>>;

    fn changes<'a>(&'a self, page: Page, filter: Option<&'a Filter>, sel: Option<&'a Selector>)
        -> BoxFut<'a, R<Vec<ChangeEvent>>>;

    fn create<'a>(&'a self, id: Option<Id>, body: CreateBody) -> BoxFut<'a, R<ResourceId>>;

    fn put<'a>(&'a self, target: ResourceId, body: CreateBody, guards: Guards) -> BoxFut<'a, R<ResourceId>>;

    fn patch<'a>(&'a self, target: ResourceId, patch: JsonPatch, guards: Guards)
        -> BoxFut<'a, R<ResourceId>>;

    fn delete<'a>(&'a self, target: ResourceId, guards: Guards) -> BoxFut<'a, R<ResourceId>>;

    fn apply<'a>(&'a self, writes: &'a [Write]) -> BoxFut<'a, R<Vec<ResourceId>>>;

    /// export — bulk read as a stream of [`ExportRecord`]s.
    ///
    /// Mirrored here so a case can reach it at all. `CapKind` has carried `Export` and `Import`
    /// from the start and `gate` honours a case requiring either, but this trait had no method for
    /// them, so they were requirements nothing could exercise while inmem and postgres advertised
    /// AND implemented both.
    fn export<'a>(
        &'a self,
        filter: &'a Filter,
        sel: Option<&'a Selector>,
        revisions: bool,
        page: Page,
    ) -> BoxFut<'a, R<Vec<ExportRecord>>>;

    /// import — the bulk WRITE side.
    ///
    /// EXPECT THIS SIGNATURE TO CHURN. Lydia, 2026-11-24: import is gaining push-like resume, so
    /// `ImportReport` becomes `ImportAck` and records gain an ordinal, prefix-accept with
    /// backpressure, and a fourth per-record fate. The decision is made and not yet specced, so
    /// cases here assert the OBLIGATION (import is a write, not a filter) and deliberately assert
    /// nothing about the returned report.
    fn import<'a>(&'a self, records: &'a [ExportRecord], strategy: ImportStrategy)
        -> BoxFut<'a, R<ImportReport>>;

    /// pull — read a channel's events (core.lumen#pull).
    ///
    /// MIRRORED, NOT NEW. The cases for this already exist and were skipping as
    /// `not probeable: the Subject trait exposes no pull method` — 9 rows across the 9-subject
    /// grid. `Subject` is a blanket impl over `BdpScope`, so a method landing on `BdpScope` does
    /// not reach the suite by itself; this mirror is the gate.
    fn pull<'a>(
        &'a self,
        channel: &'a ResourceId,
        page: Page,
        filter: Option<&'a Filter>,
        sel: Option<&'a Selector>,
    ) -> BoxFut<'a, R<Vec<RawJson>>>;

    /// call — invoke an operation (core.lumen#call).
    ///
    /// Also 9 previously-unprobeable rows. The return is an `Outcome`, not a `Result`: a domain
    /// failure rides the outcome rather than the error channel, so a case asserting "it faulted"
    /// has to read the arm and not merely the `Err`.
    fn call<'a>(&'a self, operation: &'a ResourceId, request: Request)
        -> BoxFut<'a, R<Outcome<CallValue, Refusal>>>;
}

impl<S: BdpScope + ?Sized> Subject for S {
    fn capabilities(&self) -> Vec<PrimitiveCapabilities> {
        BdpScope::capabilities(self)
    }

    fn scope_capabilities(&self) -> ScopeCapabilities {
        BdpScope::scope_capabilities(self)
    }

    fn get<'a>(&'a self, r: &'a ResourceId, sel: Option<&'a Selector>) -> BoxFut<'a, R<Resource>> {
        Box::pin(BdpScope::get(self, r, sel))
    }

    fn resolve<'a>(&'a self, refs: &'a [ResourceId], sel: Option<&'a Selector>) -> BoxFut<'a, R<Vec<ResolvedResource>>> {
        Box::pin(BdpScope::resolve(self, refs, sel))
    }

    fn list<'a>(&'a self, filter: &'a Filter, page: Page) -> BoxFut<'a, R<Vec<ResourceId>>> {
        Box::pin(BdpScope::list(self, filter, page))
    }

    fn changes<'a>(&'a self, page: Page, filter: Option<&'a Filter>, sel: Option<&'a Selector>) -> BoxFut<'a, R<Vec<ChangeEvent>>> {
        Box::pin(BdpScope::changes(self, page, filter, sel))
    }

    fn create<'a>(&'a self, id: Option<Id>, body: CreateBody) -> BoxFut<'a, R<ResourceId>> {
        Box::pin(BdpScope::create(self, id, body))
    }

    fn put<'a>(&'a self, target: ResourceId, body: CreateBody, guards: Guards) -> BoxFut<'a, R<ResourceId>> {
        Box::pin(BdpScope::put(self, target, body, guards))
    }

    fn patch<'a>(&'a self, target: ResourceId, patch: JsonPatch, guards: Guards) -> BoxFut<'a, R<ResourceId>> {
        Box::pin(BdpScope::patch(self, target, patch, guards))
    }

    fn delete<'a>(&'a self, target: ResourceId, guards: Guards) -> BoxFut<'a, R<ResourceId>> {
        Box::pin(BdpScope::delete(self, target, guards))
    }

    fn apply<'a>(&'a self, writes: &'a [Write]) -> BoxFut<'a, R<Vec<ResourceId>>> {
        Box::pin(BdpScope::apply(self, writes))
    }

    fn export<'a>(
        &'a self,
        filter: &'a Filter,
        sel: Option<&'a Selector>,
        revisions: bool,
        page: Page,
    ) -> BoxFut<'a, R<Vec<ExportRecord>>> {
        Box::pin(BdpScope::export(self, filter, sel, revisions, page))
    }

    fn import<'a>(&'a self, records: &'a [ExportRecord], strategy: ImportStrategy)
        -> BoxFut<'a, R<ImportReport>> {
        Box::pin(BdpScope::import(self, records, strategy))
    }

    fn pull<'a>(
        &'a self,
        channel: &'a ResourceId,
        page: Page,
        filter: Option<&'a Filter>,
        sel: Option<&'a Selector>,
    ) -> BoxFut<'a, R<Vec<RawJson>>> {
        Box::pin(BdpScope::pull(self, channel, page, filter, sel))
    }

    fn call<'a>(&'a self, operation: &'a ResourceId, request: Request)
        -> BoxFut<'a, R<Outcome<CallValue, Refusal>>> {
        Box::pin(BdpScope::call(self, operation, request))
    }
}
