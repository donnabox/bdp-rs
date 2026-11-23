//! [`Subject`] — an object-safe mirror of `BdpScope` so the harness can hold a runtime matrix of
//! heterogeneous subjects (`&dyn Subject`). A blanket impl covers every `BdpScope` — backends and
//! `RemoteScope` plug in unchanged. Futures are non-`Send` by design (crate docs).

use bdp_primitives::{
    BdpError, BdpResult, BdpScope, ChangeEvent, CreateBody, Filter, Guards, Id, JsonPatch, Page,
    PrimitiveCapabilities, Resource, ResolvedResource, ResourceId, ScopeCapabilities, Selector, Write,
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
}
