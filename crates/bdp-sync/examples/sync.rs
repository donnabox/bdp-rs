//! Minimal offline driver for the reusable library.
use bdp_sync::{
    coordinator::Result,
    issue::{discover, sync, Link, Options},
};
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let dir = args.next().ok_or("state directory required")?;
    let mut endpoint = || -> Result<_> {
        Ok((
            args.next().ok_or("port")?.parse::<u16>()?,
            args.next().ok_or("scope")?,
        ))
    };
    let (a, left) = endpoint()?;
    let (b, right) = endpoint()?;
    let mut opts = Options {
        visibility: args.next().ok_or("visibility")?,
        ..Default::default()
    };
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--init" => opts.init = true,
            "--single-writer" => opts.single_writer = true,
            "--full" => opts.full = true,
            "--confirmed-journal" => opts.confirmed_journal = true,
            "--add" | "--remove" if opts.link.is_none() => {
                opts.link = Some(Link {
                    add: flag == "--add",
                    kind: args.next().ok_or("kind")?,
                    source: args.next().ok_or("source")?,
                    target: args.next().ok_or("target")?,
                })
            }
            _ => return Err("invalid option".into()),
        }
    }
    let count = sync(
        dir.as_ref(),
        [discover(a, &left).await?, discover(b, &right).await?],
        opts,
    )
    .await?;
    println!("{count}");
    Ok(())
}
