//! Opt-in anonymous JSON read slice. BDP f9dc15d2 Protocol §§4.1–4.3, 4.8.
//! Deliberately independent of legacy capability discovery and Call dispatch.
use serde_json::Value;
use url::Url;

pub mod create;
pub mod transfer;

pub const VERSION: &str = "0.2.3-rc.8.1.1";
const PAGE: &str = "application/json;bdp=page";
const JSON: &str = "application/json";

pub enum Read {
    Scope,
    Types,
    Operations,
    Show {
        id: String,
        revision: Option<String>,
    },
    List {
        include_system: bool,
        limit: Option<u64>,
        page_size: Option<std::num::NonZeroU32>,
    },
    /// A continuation of an intrinsic List only. Other walks may have empty intermediate pages.
    ListPage(String),
}

fn id_path(id: &str) -> Result<String, String> {
    id.split('/')
        .map(|part| {
            if crate::route::rc8::name_segment(part) {
                Ok(crate::http::pct_encode(part))
            } else {
                Err("invalid ID segment".to_owned())
            }
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|parts| parts.join("/"))
}

fn continuation(base: &Url, next: &str) -> Result<Url, String> {
    let url = Url::parse(next).map_err(|e| e.to_string())?;
    let prefix = format!("{}-/pages/", base.path());
    let token = url.path().strip_prefix(&prefix).unwrap_or("");
    if url.origin() != base.origin()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || token.is_empty()
        || token.contains('/')
        || next
            .split_once("://")
            .and_then(|(_, rest)| rest.split_once('/'))
            .is_none_or(|(host, path)| {
                host.contains('@') || path != &url[url::Position::BeforePath..][1..]
            })
    {
        return Err("invalid or off-mount continuation".into());
    }
    Ok(url)
}

pub struct Answer {
    pub status: u16,
    pub bytes: Vec<u8>,
}

async fn get(http: &reqwest::Client, url: Url, page: bool) -> Result<Answer, String> {
    let response = http
        .get(url)
        .header("BDP-Version", VERSION)
        .header("Accept", if page { PAGE } else { JSON })
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = response.status().as_u16();
    let headers = response.headers();
    let versions = headers.get_all("BDP-Version").iter().collect::<Vec<_>>();
    // A refusal before selection need not name a selected version.
    if (status == 200 || !versions.is_empty()) && (versions.len() != 1 || versions[0] != VERSION) {
        return Err("missing, repeated or incompatible BDP-Version".into());
    }
    if headers.get_all("content-type").iter().count() != 1 {
        return Err("missing or ambiguous media".into());
    }
    let media = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut parts = media.split(';').map(str::trim);
    if status == 200 && (parts.next() != Some(JSON) || parts.any(|x| x == "bdp=page") != page) {
        return Err("unexpected read media".into());
    }
    let bytes = response.bytes().await.map_err(|e| e.to_string())?.to_vec();
    if status != 200
        && (!(400..600).contains(&status)
            || media.split(';').next().map(str::trim) != Some("application/problem+json"))
    {
        return Err(format!("unexpected HTTP {status}"));
    }
    if status != 200 {
        let problem: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        let code = problem["code"].as_str().ok_or("missing Problem code")?;
        if problem["status"] != status
            || !problem["title"].is_string()
            || problem["type"] != format!("tag:bdp.dev,2026:problem/{code}")
            || !matches!(
                problem["retry"].as_str(),
                Some("never" | "after-state-change" | "after-delay")
            )
        {
            return Err("invalid Problem".into());
        }
    }
    Ok(Answer { status, bytes })
}

impl Answer {
    fn json(&self) -> Result<Value, String> {
        serde_json::from_slice(&self.bytes).map_err(|e| e.to_string())
    }
}

pub async fn read(scope: &str, read: Read) -> Result<Answer, String> {
    let base = Url::parse(scope).map_err(|e| e.to_string())?;
    if !matches!(base.scheme(), "http" | "https")
        || base.query().is_some()
        || base.fragment().is_some()
        || !base.username().is_empty()
        || base.password().is_some()
    {
        return Err("expected anonymous HTTP scope".into());
    }
    let base = if base.path().ends_with('/') {
        base
    } else {
        Url::parse(&format!("{base}/")).unwrap()
    };
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .no_proxy()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;
    let root = get(&http, base.clone(), false).await?;
    if root.status != 200 {
        return Ok(root);
    }
    if root.json()?["version"] != VERSION {
        return Err("incompatible service descriptor".into());
    }
    let caps = get(&http, base.join("-/capabilities").unwrap(), false).await?;
    if caps.status != 200 {
        return Ok(caps);
    }
    let doc = caps.json()?;
    if !doc["scope"]["provenance"].is_boolean()
        || !doc["scope"]["storageClasses"].is_array()
        || !matches!(
            doc["scope"]["revisionModel"].as_str(),
            Some("versioned" | "unversioned")
        )
        || !matches!(
            doc["scope"]["idModel"].as_str(),
            Some("permanent" | "reusable")
        )
        || (doc["scope"]["revisionModel"] == "versioned"
            && (doc["scope"]["idModel"] != "permanent" || doc["scope"]["provenance"] != true))
        || !doc["intrinsics"]["types"].is_object()
        || !doc["intrinsics"]["operations"].is_object()
        || !doc["intrinsics"]["list"].is_object()
        || !doc["intrinsics"]["show"].is_object()
    {
        return Err("invalid RC8.1.1 capabilities".into());
    }
    let (url, page) = match &read {
        Read::Scope => {
            // CLI §7: both documents, after both checks. Keep the original
            // numeric tokens in metadata instead of serializing through f64.
            #[derive(serde::Serialize)]
            struct Discovery<'a> {
                service: &'a serde_json::value::RawValue,
                capabilities: &'a serde_json::value::RawValue,
            }
            let pair = Discovery {
                service: serde_json::from_slice(&root.bytes).map_err(|e| e.to_string())?,
                capabilities: serde_json::from_slice(&caps.bytes).map_err(|e| e.to_string())?,
            };
            return Ok(Answer {
                status: 200,
                bytes: serde_json::to_vec(&pair).map_err(|e| e.to_string())?,
            });
        }
        Read::Types => (base.join("-/types").unwrap(), false),
        Read::Operations => (base.join("-/operations").unwrap(), false),
        Read::Show { id, revision } => {
            let mut url = base.join(&id_path(id)?).map_err(|e| e.to_string())?;
            if let Some(pin) = revision {
                url.set_query(Some(&format!("revision={}", crate::http::pct_encode(pin))));
            }
            (url, false)
        }
        Read::List {
            include_system,
            limit,
            page_size,
        } => {
            let mut u = base.join("-/list").unwrap();
            if *include_system {
                u.query_pairs_mut().append_pair("includeSystem", "true");
            }
            if let Some(n) = limit {
                u.query_pairs_mut().append_pair("limit", &n.to_string());
            }
            if let Some(n) = page_size {
                u.query_pairs_mut()
                    .append_pair("bdp-page-size", &n.to_string());
            }
            (u, page_size.is_some())
        }
        Read::ListPage(next) => (continuation(&base, next)?, true),
    };
    let answer = get(&http, url, page).await?;
    if answer.status == 200 {
        let value = answer.json()?;
        let valid = |v: &Value| {
            v["id"]["id"].as_str().is_some_and(|s| id_path(s).is_ok())
                && v["type"].is_string()
                && v["id"].get("rev").is_none_or(Value::is_string)
                && v.get("body")
                    .is_some_and(|body| body.is_null() == (v["retired"] == true))
        };
        if let Read::Show { id, revision } = read {
            if !valid(&value)
                || value["id"]["id"] != id
                || revision
                    .as_ref()
                    .is_some_and(|pin| value["id"]["rev"] != pin.as_str())
                || (revision.is_none() && value["retired"] == true)
            {
                return Err("wrong Show resource".into());
            }
        } else {
            let items = if page {
                if let Some(link) = value.get("next") {
                    continuation(&base, link.as_str().ok_or("invalid next")?)?;
                }
                &value["items"]
            } else {
                &value
            };
            let rows = items.as_array().ok_or("expected a resource array")?;
            if !rows.iter().all(|v| valid(v) && v["retired"] != true) {
                return Err("invalid resource in read result".into());
            }
            let count = rows.len() as u64;
            let more = page && value.get("next").is_some();
            if matches!(read, Read::List { .. } | Read::ListPage(_)) && more && count == 0 {
                return Err("empty List page has a successor".into());
            }
            // The opaque continuation does not reveal the original request
            // bounds. Only enforce bounds actually known on this request.
            if let Read::List {
                limit, page_size, ..
            } = read
            {
                if limit.is_some_and(|n| n > 0 && (count > n || (count == n && more))) {
                    return Err("List exceeded logical limit".into());
                }
                if page_size.is_some_and(|n| count > u64::from(n.get())) {
                    return Err("List exceeded requested page size".into());
                }
            }
            if page
                && doc["pages"]["maxPageSize"]
                    .as_u64()
                    .is_some_and(|n| count > n)
            {
                return Err("page exceeded advertised maximum".into());
            }
        }
    }
    // Return original bytes, including integers wider than a machine word.
    Ok(answer)
}
