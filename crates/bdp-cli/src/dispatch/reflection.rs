use super::*;
use bdp_protocol::rc811::{
    Metadata,
    operator::{Reflection, Route},
};
fn catalog(service: &Reflection) -> Result<Catalog> {
    use clap::CommandFactory;
    let root = Cli::command();
    Ok(Catalog::published(
        service.domains().map(|row| (row, service.binding(row))),
        |word| {
            matches!(word, "core" | "help" | "reflected" | "asdesired")
                || root.find_subcommand(word).is_some()
        },
    )?)
}
pub(super) async fn root(base: &str) -> Result<String> {
    let Route::Current(service) = Reflection::open(base).await.map_err(anyhow::Error::msg)? else {
        return Ok(String::new());
    };
    Ok(catalog(&service)?.published_help(&[])?)
}
pub(super) async fn run(
    base: &str,
    words: &[String],
    format: Option<&str>,
    attribution: &attribution::Attribution,
    legacy_principal: bool,
    metadata: &Metadata,
) -> Result<bool> {
    let service = match Reflection::open(base).await.map_err(anyhow::Error::msg)? {
        Route::Current(s) => s,
        Route::Legacy => return Ok(false),
        Route::Refused(a) => {
            current::emit(a, false)?;
            return Ok(true);
        }
    };
    if legacy_principal {
        return Err(Refusal("use --actor-id instead of --principal".into()).into());
    }
    let catalog = catalog(&service)?;
    let topic = if words.first().is_some_and(|w| w == "help") {
        Some(&words[1..])
    } else if words.is_empty() {
        Some(words)
    } else {
        words
            .iter()
            .take_while(|w| *w != "--")
            .position(|w| matches!(w.as_str(), "-h" | "--help"))
            .map(|i| &words[..i])
    };
    if let Some(topic) = topic {
        let body = catalog.published_help(topic)?;
        if topic.is_empty() {
            print_help_text(include_str!("../help.txt"))?;
        }
        print_help_text(&body)?;
    } else {
        if !matches!(format, None | Some("json")) {
            return Err(Refusal("installed command requires JSON".into()).into());
        }
        let call = catalog.parse(words)?;
        let evidence = attribution.evidence(
            service
                .domains()
                .any(|r| r["id"]["id"] == call.address && r["body"]["safe"] == false),
        )?;
        let answer = service
            .invoke(
                &call.address,
                Value::Object(call.arguments),
                metadata,
                evidence.as_deref(),
            )
            .await
            .map_err(anyhow::Error::msg)?;
        current::emit(answer, false)?;
    }
    Ok(true)
}
