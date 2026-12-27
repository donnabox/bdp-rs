//! Application-level receipts for one dedicated local test
//! listener. No request target, response data or header values are logged.
use super::*;
use hyper::body::Body as _;
use sha2::{Digest, Sha256};
use std::{fs::File, io::Write, path::Path, sync::Mutex};

struct Log {
    file: File,
    attempt: u64,
    run: uuid::Uuid,
}
pub(super) struct Sink(Mutex<Log>);
#[derive(Clone)]
pub(super) struct Export(pub String, pub usize);

pub(super) fn digest(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl Sink {
    #[cfg(not(unix))]
    pub(super) fn create(_: &Path) -> std::io::Result<Self> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    #[cfg(unix)]
    pub(super) fn create(path: &Path) -> std::io::Result<Self> {
        use rustix::fs::{Mode, OFlags, open, openat};
        use std::{io::ErrorKind, os::unix::fs::MetadataExt};
        let parent = path.parent().ok_or(ErrorKind::InvalidInput)?;
        let name = path.file_name().ok_or(ErrorKind::InvalidInput)?;
        if !path.is_absolute() || parent.canonicalize()? != parent {
            return Err(ErrorKind::InvalidInput.into());
        }
        let flags = OFlags::CLOEXEC | OFlags::NOFOLLOW;
        let dir = File::from(open(
            parent,
            flags | OFlags::DIRECTORY | OFlags::RDONLY,
            Mode::empty(),
        )?);
        let meta = dir.metadata()?;
        if meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o077 != 0 {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let file = File::from(openat(
            &dir,
            name,
            flags | OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
            Mode::from_bits_retain(0o600),
        )?);
        let meta = file.metadata()?;
        if !meta.is_file() || meta.mode() & 0o777 != 0o600 {
            return Err(ErrorKind::PermissionDenied.into());
        }
        Ok(Self(Mutex::new(Log {
            file,
            attempt: 0,
            run: uuid::Uuid::new_v4(),
        })))
    }
    pub(super) fn record(&self, step: &str, id: Option<u64>, mut data: serde_json::Value) -> u64 {
        let mut log = self.0.lock().unwrap();
        let n = id.unwrap_or_else(|| {
            log.attempt += 1;
            log.attempt
        });
        data["run"] = json!(log.run.to_string());
        data["attempt"] = json!(n);
        data["step"] = json!(step);
        if writeln!(&mut log.file, "{data}").is_err() {
            // A damaged record stream cannot be used as evidence.
            eprintln!("invalid evidence stream");
        }
        n
    }
    pub(super) fn observe(&self, id: u64, req: &Request<Incoming>, local: &Local) {
        let single = |name: &str, expected: &str| {
            let mut all = req.headers().get_all(name).iter();
            all.next().map(|v| v.as_bytes()) == Some(expected.as_bytes()) && all.next().is_none()
        };
        let uri = req.uri();
        let target = uri.path_and_query().map_or("", |s| s.as_str());
        let export = uri.path() == format!("{}/-/export", local.mount);
        self.record(
            "request",
            Some(id),
            json!({
                "target":digest(target.as_bytes()),
                "origin":uri.authority().is_none()&&uri.scheme().is_none()&&target.starts_with('/'),
                "get":req.method()==hyper::Method::GET,
                "host":single("host",&local.authority),
                "version":single("bdp-version",VERSION),
                "accept":single("accept",if export{"application/jsonl"}else{"application/json"}),
                "empty":req.body().is_end_stream()&&req.body().size_hint().exact()==Some(0)
            }),
        );
    }
    pub(super) fn prepared(&self, id: u64, answer: &Answer) {
        let mut data =
            json!({"status":answer.status().as_u16(),"bytes":answer.body().size_hint().exact()});
        if let Some(e) = answer.extensions().get::<Export>() {
            data["export"] = json!(e.0);
            data["length"] = json!(e.1);
        }
        self.record("prepared", Some(id), data);
    }
}
