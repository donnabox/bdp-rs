//! Preserve protocol status through the command exit boundary.
pub(crate) fn exit_status_for(e: &anyhow::Error) -> u8 {
    if e.is::<bdp_cli::project::Refusal>() {
        return 1;
    }
    match e.downcast_ref::<Faulted>().map(|f| f.status) {
        Some(501) => 3,
        Some(s) if (400..500).contains(&s) => 4,
        Some(_) => 5,
        // Not a protocol fault at all — a bad flag value, an unreadable file. §10's "other".
        None => 5,
    }
}

/// A protocol fault, with its status kept so [`exit_status_for`] can map it.
#[derive(Debug)]
pub(crate) struct Faulted {
    pub(crate) status: u16,
    pub(crate) message: String,
}

impl std::fmt::Display for Faulted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Faulted {}
