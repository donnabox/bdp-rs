//! Application-level receipts for one dedicated local test
//! listener. No request target, response data or header values are logged.
use super::service::local::{Answer, Export, Observer};
use bdp_protocol::rc811::VERSION;
use hyper::body::Body as _;
use hyper::{Request, body::Incoming};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{fs::File, io::Write, path::Path, sync::Mutex};

struct Log {
    file: File,
    attempt: u64,
    run: uuid::Uuid,
}
pub(super) struct Sink(Mutex<Log>);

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
}

impl Observer for Sink {
    fn export(&self, bytes: &[u8]) -> Export {
        (digest(bytes), bytes.len())
    }

    fn record(&self, step: &str, id: Option<u64>, mut data: serde_json::Value) -> u64 {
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
    fn observe(&self, id: u64, req: &Request<Incoming>, mount: &str, authority: &str) {
        let single = |name: &str, expected: &str| {
            let mut all = req.headers().get_all(name).iter();
            all.next().map(|v| v.as_bytes()) == Some(expected.as_bytes()) && all.next().is_none()
        };
        let uri = req.uri();
        let target = uri.path_and_query().map_or("", |s| s.as_str());
        let export = uri.path() == format!("{}/-/export", mount);
        self.record(
            "request",
            Some(id),
            json!({
                "target":digest(target.as_bytes()),
                "origin":uri.authority().is_none()&&uri.scheme().is_none()&&target.starts_with('/'),
                "get":req.method()==hyper::Method::GET,
                "host":single("host",authority),
                "version":single("bdp-version",VERSION),
                "accept":single("accept",if export{"application/jsonl"}else{"application/json"}),
                "empty":req.body().is_end_stream()&&req.body().size_hint().exact()==Some(0)
            }),
        );
    }
    fn prepared(&self, id: u64, answer: &Answer) {
        let mut data =
            json!({"status":answer.status().as_u16(),"bytes":answer.body().size_hint().exact()});
        if let Some(e) = answer.extensions().get::<Export>() {
            data["export"] = json!(e.0);
            data["length"] = json!(e.1);
        }
        self.record("prepared", Some(id), data);
    }
}

#[cfg(all(test, unix))]
#[test]
fn exclusive_output() {
    use std::{
        fs,
        os::unix::fs::{DirBuilderExt, PermissionsExt, symlink},
    };
    let dir = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(uuid::Uuid::new_v4().to_string());
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let path = dir.join("events");
    assert!(Sink::create(Path::new("relative")).is_err());
    let sink = Sink::create(&path).unwrap();
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    sink.record("accept", None, json!({}));
    let bytes = fs::read(&path).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["attempt"],
        1
    );
    let link = dir.join("copy");
    symlink(&path, &link).unwrap();
    for file in [&path, &link] {
        assert!(Sink::create(file).is_err());
        assert_eq!(fs::read(file).unwrap(), bytes);
    }
    let loose = dir.join("shared");
    fs::create_dir(&loose).unwrap();
    fs::set_permissions(&loose, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(Sink::create(&loose.join("file")).is_err());
    drop(sink);
    fs::remove_dir_all(dir).unwrap();
}
