//! THE RESERVED-ROOT EXCEPTION, exercised on a scope that actually advertises it.
//!
//! `reserved_root_write_refusal` refuses writes under `sys/` unless an intrinsic defines them, per
//! Donna's ruling closing gastownhall/bdp#504. The ALLOW arm — `sys/aliases/{name}` on a scope
//! advertising `aliases` — could not execute anywhere in this workspace: `bdp-inmem`, `bdp-fs` and
//! `bdp-postgres` all hard-code `aliases: None`. An arm that cannot execute holds whatever belief
//! its author had, so this file stands up a scope that DOES advertise it.
//!
//! Donna, 2026-12-01: "sys/aliases was a namespace we specifically SUPPORT create/put/delete on to
//! create, delete, or update aliases. We found our first exception!" — which is why `delete` is in
//! the matrix below alongside `put`, and why this file exists at all rather than the arm waiting to
//! run for the first time against a real deployment.

use bdp_inmem::InMemScope;
use bdp_primitives as p;
use bdp_protocol::http::{send, Outgoing};
use bdp_protocol::Server;

/// An `InMemScope` that advertises `aliases`, and is otherwise identical.
///
/// A decorator rather than a flag on the store, so the store under test stays the one the rest of
/// the suite exercises and the ONLY difference is the advertisement the guard reads.
struct AliasingScope(InMemScope);

impl p::BdpScope for AliasingScope {
    fn capabilities(&self) -> Vec<p::PrimitiveCapabilities> {
        self.0.capabilities()
    }

    fn scope_capabilities(&self) -> p::ScopeCapabilities {
        p::ScopeCapabilities { aliases: Some(p::AliasCaps { indexed: false }), ..self.0.scope_capabilities() }
    }

    async fn get(
        &self,
        r: &p::ResourceId,
        selector: Option<&p::Selector>,
    ) -> Result<p::BdpResult<p::Resource>, p::BdpError> {
        self.0.get(r, selector).await
    }

    async fn create(
        &self,
        requested: Option<p::RequestedId>,
        body: p::CreateBody,
    ) -> Result<p::BdpResult<p::ResourceId>, p::BdpError> {
        self.0.create(requested, body).await
    }

    async fn put(
        &self,
        target: p::ResourceId,
        body: p::CreateBody,
        guards: p::Guards,
    ) -> Result<p::BdpResult<p::ResourceId>, p::BdpError> {
        self.0.put(target, body, guards).await
    }

    async fn delete(
        &self,
        target: p::ResourceId,
        guards: p::Guards,
    ) -> Result<p::BdpResult<p::ResourceId>, p::BdpError> {
        self.0.delete(target, guards).await
    }
}

struct Got {
    status: u16,
    body: String,
}

async fn hit(addr: &str, method: &'static str, target: &str, ct: Option<&str>, body: &str) -> Got {
    let headers = match ct {
        Some(c) => vec![("content-type".to_string(), c.to_string())],
        None => Vec::new(),
    };
    let r = send(Outgoing {
        method,
        host: addr,
        target,
        headers,
        body: body.as_bytes().to_vec(),
    })
    .await
    .expect("transport");
    Got { status: r.status, body: String::from_utf8_lossy(&r.body).to_string() }
}

const ALIAS_BODY: &str = r#"{"type":"alias","body":{"target":{"id":"target-1"}}}"#;

#[tokio::test]
async fn a_scope_advertising_aliases_may_write_under_sys_aliases_and_nowhere_else_under_sys() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let server = Server::new(AliasingScope(InMemScope::new("aliasing")));

    let mut done = false;
    tokio::select! {
        r = server.serve(listener) => { let _ = r; }
        () = async {
            // A real target, so the alias points at something that exists.
            let seed = hit(&addr, "POST", "/-/create", Some("application/json"),
                r#"{"requestedId":{"kind":"exact","value":"target-1"},"type":"issue","body":{"n":1}}"#).await;
            assert_eq!(seed.status, 201, "seed failed: {}", seed.body);

            // ---- THE EXCEPTION FIRES: bind, read back, repoint, remove ----
            let bind = hit(&addr, "PUT", "/sys/aliases/nickname", Some("application/json"), ALIAS_BODY).await;
            assert!(
                (200..300).contains(&bind.status),
                "a scope advertising `aliases` MUST accept a put at sys/aliases/{{name}} — core: \
                 `put` binds or repoints it. Got {}: {}",
                bind.status, bind.body
            );

            let read = hit(&addr, "GET", "/sys/aliases/nickname", None, "").await;
            assert_eq!(
                read.status, 200,
                "the binding must read back — core makes this read the is-an-alias test: {}",
                read.body
            );
            assert!(
                read.body.contains("target-1"),
                "the binding must carry its target: {}",
                read.body
            );

            // REPOINTING is the same `put` again, and it must not be mistaken for a forbidden
            // create-under-sys on the second call.
            let repoint = hit(&addr, "PUT", "/sys/aliases/nickname", Some("application/json"), ALIAS_BODY).await;
            assert!(
                (200..300).contains(&repoint.status),
                "repointing an existing alias must stay allowed: {} {}",
                repoint.status, repoint.body
            );

            // DELETE is explicitly part of the mechanism, and was the hole: the guard covered
            // create/put/patch and left `delete` open until Donna named it.
            let unbind = hit(&addr, "DELETE", "/sys/aliases/nickname", None, "").await;
            assert!(
                (200..300).contains(&unbind.status),
                "a scope advertising `aliases` MUST accept delete at sys/aliases/{{name}} — core: \
                 `delete` removes it. Got {}: {}",
                unbind.status, unbind.body
            );

            // ---- AND THE CARVE-OUT IS NARROW: advertising `aliases` opens ONE subtree ----
            // This is the half that would rot first. A guard relaxed to "this scope does aliases,
            // so /sys is writable" would pass every assertion above and be wrong.
            for (method, target, ct, body) in [
                // THE VERB LIST IS NARROWER THAN THE PREFIX. core.lumen#Alias sanctions exactly
                // `put` (binds or repoints) and `delete` (removes) at a binding. `create` is NOT
                // an alias verb — binding is `put` — and core's two `create` mentions in that
                // section are about the SCOPE-ROOT namespace colliding with an alias name, not
                // about minting at sys/aliases/{name}. Its one `patch` mention is the OVERLAY,
                // where patch on an alias NAME acts on the TARGET; core is explicit that "the
                // binding itself is addressed directly at sys/aliases/{name}, never through the
                // overlay". So neither verb reaches a binding, even here.
                //
                // These two rows are the ones a prefix-only carve-out would have let through, and
                // it did until Donna said to check the spec for the exact verbs.
                ("POST", "/-/create", Some("application/json"),
                 r#"{"type":"alias","body":{"target":{"id":"target-1"}},"requestedId":{"kind":"exact","value":"sys/aliases/byCreate"}}"#),
                ("PATCH", "/sys/aliases/nickname", Some("application/json-patch+json"),
                 r#"[{"op":"replace","path":"/body/target","value":{"id":"target-1"}}]"#),
                ("PUT", "/sys/other", Some("application/json"), r#"{"type":"issue","body":{}}"#),
                ("PUT", "/sys/changes", Some("application/json"), r#"{"type":"issue","body":{}}"#),
                ("DELETE", "/sys/changes", None, ""),
                // The alias ROOT itself is not a binding — a name is required beneath it.
                ("PUT", "/sys/aliases", Some("application/json"), ALIAS_BODY),
                ("PUT", "/sys/aliases/", Some("application/json"), ALIAS_BODY),
            ] {
                let r = hit(&addr, method, target, ct, body).await;
                assert_eq!(
                    r.status, 400,
                    "`aliases` opens sys/aliases/{{name}} ONLY — {method} {target} must still be \
                     refused, got {}: {}",
                    r.status, r.body
                );
                assert!(
                    r.body.contains("invalid-parameter"),
                    "{method} {target} should be `invalid-parameter`: {}",
                    r.body
                );
            }
            done = true;
        } => {}
    }
    assert!(done, "the probe body did not finish");
}
