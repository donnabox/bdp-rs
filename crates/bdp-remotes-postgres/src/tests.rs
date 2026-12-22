use crate::remotes::*;
use bdp_primitives::*;
use serde_json::json;
use tokio_postgres::{Client, NoTls};

fn edit(value: serde_json::Value) -> Edit {
    serde_json::from_value(value).unwrap()
}
fn endpoint() -> serde_json::Value {
    json!({"uri":"https://example.org/tasks","protocol":"bdp","allowPlaintext":false})
}
fn add(name: &str) -> Edit {
    edit(json!({"kind":"add","remote":{"name":name,"destination":{"endpoint":endpoint()}}}))
}
fn bind(subject: serde_json::Value) -> Edit {
    edit(json!({"kind":"bindLogin","subject":subject,"login":{"provider":"oauth","account":"one"}}))
}

#[test]
fn named_defaults_and_shared_endpoints() {
    let r = Registry::default()
        .edited(add("west"))
        .unwrap()
        .edited(add("east"))
        .unwrap();
    assert_eq!(r.remotes[0].name, "east");
    assert!(r.clone().edited(add("east")).is_err());
    let mut r = r
        .edited(bind(json!({"kind":"named","name":"east"})))
        .unwrap();
    assert!(r.remotes[1].destination.login.is_none());
    for placement in [
        json!({"kind":"user"}),
        json!({"kind":"directory","directory":"/src"}),
        json!({"kind":"directory","directory":"/other"}),
    ] {
        r = r
            .edited(edit(
                json!({"kind":"choose","placement":placement,"name":"east"}),
            ))
            .unwrap();
    }
    assert!(r
        .clone()
        .edited(Edit::Remove {
            name: "east".into(),
            force: false
        })
        .is_err());
    r = r
        .edited(Edit::Remove {
            name: "east".into(),
            force: true,
        })
        .unwrap();
    assert!(r.user_default.is_none() && r.directories.is_empty());
    assert_eq!(r.remotes[0].name, "west");
}

#[test]
fn directory_connections_keep_login_only_on_exact_match() {
    let connection =
        edit(json!({"kind":"connect","directory":"/src","endpoint":endpoint(),"force":false}));
    let subject = json!({"kind":"connected","directory":"/src"});
    let r = Registry::default()
        .edited(connection.clone())
        .unwrap()
        .edited(bind(subject))
        .unwrap();
    assert_eq!(r.clone().edited(connection.clone()).unwrap(), r);
    let placement = Placement::Directory {
        directory: "/src".into(),
    };
    assert!(r
        .clone()
        .edited(Edit::Clear {
            placement: placement.clone()
        })
        .is_err());
    let mut new = connection;
    if let Edit::Connect { endpoint, .. } = &mut new {
        endpoint.scope = Some("urn:uuid:changed".into())
    }
    assert!(r.clone().edited(new.clone()).is_err());
    if let Edit::Connect { force, .. } = &mut new {
        *force = true
    }
    let r = r.edited(new).unwrap();
    assert!(
        matches!(&r.directories[0].selection,Selection::Connected{destination} if destination.login.is_none())
    );
    let r = r
        .edited(Edit::Disconnect {
            directory: "/src".into(),
        })
        .unwrap();
    assert_eq!(r, Registry::default());
    let r = r
        .edited(add("work"))
        .unwrap()
        .edited(Edit::Choose {
            placement: placement.clone(),
            name: "work".into(),
        })
        .unwrap();
    assert!(r
        .clone()
        .edited(Edit::Disconnect {
            directory: "/src".into()
        })
        .is_err());
    assert!(r
        .edited(Edit::Clear { placement })
        .unwrap()
        .directories
        .is_empty());
}

#[test]
fn child_endpoints_preserve_the_requested_channel() {
    for uri in [
        "pipe:/opt/bin/provider serve",
        "stdio:/opt/bin/provider serve --stdio",
    ] {
        let mut e = add("extension");
        if let Edit::Add { remote, .. } = &mut e {
            remote.destination.endpoint.uri = uri.into();
        }
        let registry = Registry::default().edited(e).unwrap();
        assert_eq!(registry.remotes[0].destination.endpoint.uri, uri);
    }
}

#[test]
fn invalid_input_is_rejected() {
    for uri in [
        "https://a:b@example.org",
        "https://example.org/?token=x",
        "https://example.org/#x",
        "pipe:relative",
        "stdio:relative",
        "usp:/opt/bin/provider",
        "file:///tmp/db",
    ] {
        let mut e = add("bad");
        if let Edit::Add { remote, .. } = &mut e {
            remote.destination.endpoint.uri = uri.into()
        }
        assert!(Registry::default().edited(e).is_err());
    }
    assert!(serde_json::from_value::<LoginBinding>(
        json!({"provider":"oauth","account":"one","token":"forbidden"})
    )
    .is_err());
    assert!(Registry::default()
        .edited(Edit::Clear {
            placement: Placement::Directory {
                directory: "/src/../root".into()
            }
        })
        .is_err());
}

async fn connection(user: &str) -> Client {
    let mut config = std::env::var("BDP_REGISTRY_TEST_PG")
        .unwrap()
        .parse::<tokio_postgres::Config>()
        .unwrap();
    if !user.is_empty() {
        config.user(user);
    }
    let (client, driver) = config.connect(NoTls).await.unwrap();
    tokio::spawn(async move { driver.await.unwrap() });
    client
}
fn request(args: serde_json::Value) -> Request {
    Request(RawJson(json!({"arguments":args}).to_string().into()))
}
fn op(name: &str) -> ResourceId {
    ResourceId::head(
        Scope::This,
        Id(format!("sys/packages/remotes/{name}").into()),
    )
}

#[tokio::test]
#[ignore = "requires a fresh disposable PostgreSQL database and two test login roles"]
async fn postgres_registry() {
    let (a, b) = tokio::join!(
        PgRegistry::open(connection("registry_a").await),
        PgRegistry::open(connection("registry_a").await)
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    let start = a.snapshot().await.unwrap();
    assert_eq!(start, b.snapshot().await.unwrap());
    let mut create = add("work");
    if let Edit::Add { make_default, .. } = &mut create {
        *make_default = Some(Placement::User {})
    }
    let args = json!({"revision":start.revision,"edit":create});
    let reply = a
        .call(&op("apply"), request(args.clone()))
        .await
        .unwrap()
        .value
        .unwrap();
    let Outcome::Ok(CallValue::Reply(Reply(raw))) = reply.outcome else {
        panic!("expected snapshot")
    };
    let saved: Snapshot = serde_json::from_slice(&raw.0).unwrap();
    assert_eq!(saved.registry.user_default.as_deref(), Some("work"));
    assert_eq!(saved, b.snapshot().await.unwrap());
    let stale = b
        .call(&op("apply"), request(args))
        .await
        .unwrap()
        .value
        .unwrap();
    assert!(matches!(
        stale.outcome,
        Outcome::Fault(BdpError::PreconditionFailed { .. })
    ));
    let mut bad = add("partial");
    if let Edit::Add { make_default, .. } = &mut bad {
        *make_default = Some(Placement::Directory {
            directory: "relative".into(),
        })
    }
    assert!(a.apply(saved.revision.clone(), bad).await.is_err());
    assert_eq!(saved, b.snapshot().await.unwrap());
    let (left, right) = tokio::join!(
        a.apply(saved.revision.clone(), add("left")),
        b.apply(saved.revision.clone(), add("right"))
    );
    assert!(matches!(
        (&left, &right),
        (Ok(_), Err(BdpError::PreconditionFailed { .. }))
            | (Err(BdpError::PreconditionFailed { .. }), Ok(_))
    ));
    let winner = left.or(right).unwrap();
    drop((a, b));
    let reopened = PgRegistry::open(connection("registry_a").await)
        .await
        .unwrap();
    let result = reopened
        .call(&op("snapshot"), request(json!({})))
        .await
        .unwrap()
        .value
        .unwrap();
    let Outcome::Ok(CallValue::Reply(Reply(raw))) = result.outcome else {
        panic!("expected snapshot")
    };
    assert_eq!(winner, serde_json::from_slice::<Snapshot>(&raw.0).unwrap());
    assert!(reopened
        .call(&op("snapshot"), Request(RawJson("[]".into())))
        .await
        .is_err());
    let other = PgRegistry::open(connection("registry_b").await)
        .await
        .unwrap();
    assert_eq!(
        other.snapshot().await.unwrap().registry,
        Registry::default()
    );
    assert_eq!(
        connection("registry_b")
            .await
            .query("select registry from public.bdp_personal_remotes", &[])
            .await
            .unwrap()
            .len(),
        1
    );
}
