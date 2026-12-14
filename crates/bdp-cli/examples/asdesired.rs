//! Exercise the full asdesired CLI without writing to an issue tracker.
//! Discovery and Core GET are real. Package calls echo their address and request.
use bdp_protocol::{testing::MembersScope, Server};

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let members = serde_json::from_str(include_str!("../tests/fixtures/asdesired/members.json"))
        .expect("generated asdesired members");
    let port: u16 = std::env::args().nth(1).map(|p| p.parse().expect("port number")).unwrap_or(47353);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    eprintln!("asdesired echo scope at http://{} (no issue storage)", listener.local_addr()?);
    Server::new(MembersScope::from_members(&members)).serve(listener).await
}
