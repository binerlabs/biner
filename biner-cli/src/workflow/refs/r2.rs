use super::model::{
    CATALOG, Catalog, Entry, MAX_IMAGE, MAX_JSON, Storage, Target, decode, exists, json_bytes,
    protect, read_image, save_json, save_thumbnail,
};
use crate::{
    plan::hash,
    workflow::{safe, save},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    env, fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

const REMOTE_CATALOG: &str = "catalog.json";

pub(super) struct Client {
    base: String,
    credentials: Option<String>,
    loopback: bool,
}

pub(super) struct Response {
    pub status: u16,
    pub etag: Option<String>,
    pub body: Vec<u8>,
}

pub(super) enum Request<'a> {
    Get,
    Put {
        body: &'a [u8],
        content_type: &'static str,
        etag: Option<&'a str>,
    },
}

impl Client {
    pub(super) fn from_env(prefix: &str) -> Result<Self, String> {
        let env = |name| {
            env::var(name)
                .map_err(|_| format!("Set {name} outside the project before running R2 sync."))
        };
        let endpoint = env("BINER_R2_ENDPOINT")?;
        let endpoint = endpoint.trim_end_matches('/');
        let (scheme, authority) = endpoint
            .split_once("://")
            .ok_or("Invalid BINER_R2_ENDPOINT; expected an HTTPS origin.")?;
        let loopback = loopback_authority(authority);
        if !(scheme == "https" && valid_authority(authority) || scheme == "http" && loopback) {
            return Err("Invalid BINER_R2_ENDPOINT; use an HTTPS origin (HTTP is allowed only on loopback for isolated tests).".into());
        }
        let bucket = env("BINER_R2_BUCKET")?;
        if !(3..=63).contains(&bucket.len())
            || !bucket.as_bytes()[0].is_ascii_alphanumeric()
            || !bucket.as_bytes()[bucket.len() - 1].is_ascii_alphanumeric()
            || !bucket
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        {
            return Err("Invalid BINER_R2_BUCKET; use a private R2 bucket name.".into());
        }
        let key = env("AWS_ACCESS_KEY_ID")?;
        let secret = env("AWS_SECRET_ACCESS_KEY")?;
        if key.contains(':') || !plain_credential(&key) || !plain_credential(&secret) {
            return Err("Invalid R2 credential environment variables.".into());
        }
        let escape = |value: &str| value.replace('\\', "\\\\").replace('"', "\\\"");
        let mut credentials = format!("user = \"{}:{}\"\n", escape(&key), escape(&secret));
        if let Some(token) = std::env::var_os("AWS_SESSION_TOKEN") {
            let token = token
                .into_string()
                .map_err(|_| "Invalid AWS_SESSION_TOKEN.")?;
            if !plain_credential(&token) {
                return Err("Invalid AWS_SESSION_TOKEN.".into());
            }
            credentials.push_str(&format!(
                "header = \"x-amz-security-token: {}\"\n",
                escape(&token)
            ));
        }
        require_bounded_curl()?;
        Ok(Self {
            base: format!("{endpoint}/{bucket}/{prefix}"),
            credentials: Some(credentials),
            loopback,
        })
    }

    pub(super) fn public_gallery(base: &str) -> Result<Self, String> {
        let base = base.trim_end_matches('/');
        let invalid = || {
            "Invalid BINER_GALLERY_URL; use a public HTTPS URL without credentials, query or fragment (HTTP is allowed only on loopback for isolated tests).".to_owned()
        };
        let (scheme, location) = base.split_once("://").ok_or_else(invalid)?;
        let (authority, prefix) = location
            .split_once('/')
            .map_or((location, None), |(host, prefix)| (host, Some(prefix)));
        let loopback = loopback_authority(authority);
        if !(scheme == "https" && valid_authority(authority) || scheme == "http" && loopback)
            || prefix.is_some_and(|prefix| !super::model::valid_prefix(prefix))
        {
            return Err(invalid());
        }
        require_bounded_curl()?;
        Ok(Self {
            base: base.into(),
            credentials: None,
            loopback,
        })
    }

    pub(super) fn request(
        &self,
        key: &str,
        request: Request<'_>,
        limit: usize,
    ) -> Result<Response, String> {
        // curl owns TLS and SigV4. The signing configuration goes through stdin, never argv.
        let work =
            tempfile::tempdir().map_err(|_| "Cannot create private R2 transfer directory.")?;
        let response_path = work.path().join("response");
        fs::File::create(&response_path).map_err(|_| "Cannot create private R2 response file.")?;
        let mut curl = Command::new("curl");
        curl.args([
            "--disable",
            "--silent",
            "--globoff",
            "--path-as-is",
            "--connect-timeout",
            "5",
            "--max-time",
            "45",
            "--write-out",
            "%{http_code}\n%header{etag}",
        ])
        .arg("--proto")
        .arg(if self.loopback {
            "=https,http"
        } else {
            "=https"
        })
        .arg("--max-filesize")
        .arg(limit.to_string())
        .arg("--output")
        .arg(&response_path)
        .arg("--url")
        .arg(format!("{}/{key}", self.base));
        let signed = self.credentials.is_some();
        if signed {
            curl.args(["--config", "-", "--aws-sigv4", "aws:amz:auto:s3"]);
        }
        if self.loopback {
            curl.args(["--noproxy", "*"]);
        }
        if let Request::Put {
            body,
            content_type,
            etag,
        } = request
        {
            let put_path = work.path().join("upload");
            fs::write(&put_path, body).map_err(|_| "Cannot prepare private R2 upload.")?;
            curl.arg("--upload-file")
                .arg(put_path)
                .args(["--header", "Expect:"])
                .arg("--header")
                .arg(format!("Content-Type: {content_type}"))
                .arg("--header")
                .arg(match etag {
                    Some(etag) => format!("If-Match: {etag}"),
                    None => "If-None-Match: *".into(),
                });
        }
        let mut child = clean_environment(&mut curl)
            .stdin(if signed {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(
                |_| "Cannot start curl; R2 sync requires curl 8.4 or newer with AWS SigV4 support.",
            )?;
        let written = if let Some(credentials) = &self.credentials {
            child
                .stdin
                .take()
                .ok_or("Cannot open curl input.")?
                .write_all(credentials.as_bytes())
        } else {
            Ok(())
        };
        let output = child
            .wait_with_output()
            .map_err(|_| "Could not receive the R2 response.")?;
        if !output.status.success() {
            return Err(match output.status.code() {
                Some(2) => "R2 sync requires curl 8.4 or newer with AWS SigV4 support.".into(),
                Some(63) => "R2 response exceeded the transfer size limit.".into(),
                Some(6 | 7 | 28) if signed => "Cannot reach the private R2 endpoint; verified local files remain usable offline.".into(),
                Some(6 | 7 | 28) => "Cannot reach the configured public gallery endpoint.".into(),
                Some(code) => format!("R2 transfer failed (curl exit {code}). Check endpoint, TLS and access locally."),
                None => "R2 transfer was interrupted.".into(),
            });
        }
        written.map_err(|_| "Cannot pass credentials to curl.")?;
        let header = std::str::from_utf8(&output.stdout)
            .map_err(|_| "Invalid R2 HTTP response metadata.")?;
        let (status, etag) = header
            .split_once('\n')
            .ok_or("Invalid R2 HTTP response metadata.")?;
        let status = status
            .parse::<u16>()
            .map_err(|_| "Invalid R2 HTTP status.")?;
        let etag = stable_etag(etag.trim()).map(str::to_owned);
        let data = fs::metadata(&response_path).map_err(|_| "Missing R2 response body.")?;
        if data.len() > limit as u64 {
            return Err("R2 response exceeded the transfer size limit.".into());
        }
        let body = fs::read(response_path).map_err(|_| "Cannot read private R2 response.")?;
        Ok(Response { status, etag, body })
    }

    fn catalog(&self) -> Result<(Catalog, Option<String>), String> {
        let response = self.request(REMOTE_CATALOG, Request::Get, MAX_JSON)?;
        match response.status {
            200 => {
                let catalog = serde_json::from_slice::<Catalog>(&response.body)
                    .map_err(|_| "Invalid JSON in the remote reference catalog.")?;
                catalog.validate().map_err(
                    |_| "Invalid or conflicting reference entries in the remote catalog.",
                )?;
                let etag = response.etag.ok_or(
                    "The remote reference catalog has no usable ETag; cannot check its version.",
                )?;
                Ok((catalog, Some(etag)))
            }
            404 if !no_bucket(&response) => Ok((Catalog::default(), None)),
            _ => Err(http_failure(&response, "read the remote reference catalog")),
        }
    }

    fn put_catalog(&self, body: &[u8], etag: Option<&str>) -> Result<(), String> {
        let response = self.request(
            REMOTE_CATALOG,
            Request::Put {
                body,
                content_type: "application/json",
                etag,
            },
            MAX_JSON,
        )?;
        match response.status {
            200 | 201 | 204 => Ok(()),
            409 | 412 => Err("The remote reference catalog changed during sync. Nothing was overwritten; rerun sync to merge the current catalog.".into()),
            _ => Err(http_failure(&response, "publish the remote reference catalog")),
        }
    }

    fn get_object(&self, entry: &Entry) -> Result<Option<Vec<u8>>, String> {
        let response = self.request(&entry.object_key(), Request::Get, MAX_IMAGE)?;
        if response.status == 404 && !no_bucket(&response) {
            return Ok(None);
        }
        if response.status != 200 {
            return Err(http_failure(&response, "read the pinned R2 object"));
        }
        if response.body.len() != entry.bytes || hash(&response.body) != entry.fingerprint {
            return Err("R2 object did not match its catalog fingerprint or length; local files were not changed.".into());
        }
        Ok(Some(response.body))
    }

    fn upload(&self, entry: &Entry, bytes: &[u8]) -> Result<bool, String> {
        if bytes.len() != entry.bytes || hash(bytes) != entry.fingerprint {
            return Err("Local image changed or does not match its catalog fingerprint; no object was uploaded.".into());
        }
        let response = self.request(
            &entry.object_key(),
            Request::Put {
                body: bytes,
                content_type: "application/octet-stream",
                etag: None,
            },
            MAX_JSON,
        )?;
        match response.status {
            200 | 201 | 204 => Ok(true),
            409 | 412 => {
                self.get_object(entry)?.ok_or("The R2 object changed during upload. Retry without overwriting existing objects.")?;
                Ok(false)
            }
            _ => Err(http_failure(&response, "write a new immutable R2 object")),
        }
    }
}

fn clean_environment(curl: &mut Command) -> &mut Command {
    curl.env_remove("AWS_ACCESS_KEY_ID")
        .env_remove("AWS_SECRET_ACCESS_KEY")
        .env_remove("AWS_SESSION_TOKEN")
        .env_remove("SSLKEYLOGFILE")
}

fn require_bounded_curl() -> Result<(), String> {
    let unsupported =
        || "R2 sync requires curl 8.4 or newer for signed, size-bounded transfers.".to_owned();
    let output = clean_environment(&mut Command::new("curl"))
        .args(["--disable", "--version"])
        .stderr(Stdio::null())
        .output()
        .map_err(|_| unsupported())?;
    let text = std::str::from_utf8(&output.stdout).map_err(|_| unsupported())?;
    let mut words = text.split_whitespace();
    let version = match (words.next(), words.next()) {
        (Some("curl"), Some(version)) if output.status.success() => version,
        _ => return Err(unsupported()),
    };
    let mut segments = version.split('.');
    let major = segments
        .next()
        .and_then(|n| n.parse::<u32>().ok())
        .ok_or_else(unsupported)?;
    let minor = segments
        .next()
        .and_then(|n| n.parse::<u32>().ok())
        .ok_or_else(unsupported)?;
    if (major, minor) < (8, 4) {
        return Err(unsupported());
    }
    Ok(())
}

fn loopback_authority(authority: &str) -> bool {
    ["localhost", "127.0.0.1", "[::1]"].iter().any(|host| {
        authority
            .strip_prefix(host)
            .is_some_and(|tail| tail.is_empty() || tail.strip_prefix(':').is_some_and(valid_port))
    })
}

fn valid_authority(authority: &str) -> bool {
    if loopback_authority(authority) {
        return true;
    }
    let (name, port) = authority
        .split_once(':')
        .map_or((authority, None), |(name, port)| (name, Some(port)));
    port.is_none_or(valid_port)
        && !name.is_empty()
        && name.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn valid_port(port: &str) -> bool {
    !port.is_empty()
        && port.bytes().all(|byte| byte.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|port| port > 0)
}

fn plain_credential(value: &str) -> bool {
    !value.is_empty() && value.len() <= 4096 && value.bytes().all(|byte| byte.is_ascii_graphic())
}

fn stable_etag(etag: &str) -> Option<&str> {
    let quoted = etag.strip_prefix('"')?.strip_suffix('"')?;
    (!quoted.is_empty()
        && quoted.len() <= 128
        && quoted
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'))
    .then_some(etag)
}

pub(super) fn no_bucket(response: &Response) -> bool {
    response
        .body
        .windows(b"<Code>NoSuchBucket</Code>".len())
        .any(|bytes| bytes == b"<Code>NoSuchBucket</Code>")
}

fn http_failure(response: &Response, action: &str) -> String {
    let explanation = match response.status {
        401 | 403 => " Private R2 access was denied; check the bucket and token permissions.",
        404 if no_bucket(response) => " The configured bucket does not exist or is not accessible.",
        404 => {
            " The exact object is missing; restore its original or explicitly replace or mark the pin unavailable."
        }
        301..=399 => " Redirects are not followed for signed requests.",
        _ => "",
    };
    format!(
        "Could not {action} (HTTP {}).{explanation}",
        response.status
    )
}

pub(super) fn sync(
    root: &Path,
    targets: &[Target],
    upload: bool,
    offline: bool,
) -> Result<Value, String> {
    let state = super::model::state(root)?;
    let mut catalog = Catalog::load(root)?;
    let mut remote = None;
    if !offline {
        if state.storage != Storage::R2 {
            return Err("The project uses local-only references. Preview `biner refs storage r2`, then explicitly apply it before R2 sync.".into());
        }
        super::gallery::validate_private_prefix(&state.prefix)?;
        let client = Client::from_env(&state.prefix)?;
        let (remote_catalog, etag) = client.catalog()?;
        if catalog.merge(&remote_catalog)? {
            protect(root)?;
            save_json(root, CATALOG, &catalog)?;
        }
        remote = Some((client, remote_catalog, etag));
    }
    let mut errors = Vec::new();
    let mut uploaded = Vec::new();
    let mut cached = Vec::new();
    let mut reused = Vec::new();
    let mut seen = BTreeSet::new();
    let mut new_remote_entries = Vec::new();
    for target in targets {
        let Some(entry) = catalog.find(target) else {
            errors.push(json!({"reference":target.spec(), "error":"Unknown reference; refresh the remote catalog or check the reference ID and version."}));
            continue;
        };
        if !seen.insert((&entry.id, entry.version)) {
            continue;
        }
        let result = match &remote {
            Some((client, remote_catalog, _)) if upload => {
                let known = remote_catalog
                    .entries
                    .iter()
                    .any(|remote| remote.fingerprint == entry.fingerprint);
                upload_entry(root, client, entry, known).map(|written| {
                    new_remote_entries.push(entry.clone());
                    if written {
                        uploaded.push(entry.spec());
                    } else {
                        reused.push(entry.spec());
                    }
                })
            }
            Some((client, _, _)) => cache_entry(root, client, entry).map(|written| {
                if written {
                    cached.push(entry.spec());
                } else {
                    reused.push(entry.spec());
                }
            }),
            None => entry.available(root).map(|_| reused.push(entry.spec())),
        };
        if let Err(error) = result {
            errors.push(json!({"reference":entry.spec(), "error":error}));
        }
    }
    if let Some((client, mut remote_catalog, etag)) = remote
        && upload
        && remote_catalog.merge(&Catalog {
            schema: 1,
            entries: new_remote_entries,
        })?
    {
        client.put_catalog(&json_bytes(&remote_catalog)?, etag.as_deref())?;
    }
    let mut text = format!(
        "References: {} cached, {} verified and reused, {} uploaded.",
        cached.len(),
        reused.len(),
        uploaded.len()
    );
    for error in &errors {
        use std::fmt::Write;
        let _ = write!(
            text,
            "\n{}: {}",
            error["reference"].as_str().unwrap_or_default(),
            error["error"].as_str().unwrap_or_default()
        );
    }
    Ok(
        json!({"cached":cached,"reused":reused,"uploaded":uploaded,"errors":errors,"failed":!errors.is_empty(),"text":text}),
    )
}

fn cache_entry(root: &Path, client: &Client, entry: &Entry) -> Result<bool, String> {
    if entry.available(root).is_ok() {
        return Ok(false);
    }
    let bytes = client.get_object(entry)?.ok_or("The exact R2 object is missing (HTTP 404). Restore its original or explicitly replace or mark the pin unavailable.")?;
    let (format, image) = decode(&bytes)?;
    if format != entry.format || image.width() != entry.width || image.height() != entry.height {
        return Err(
            "R2 image format or dimensions do not match the catalog; local files were not changed."
                .into(),
        );
    }
    protect(root)?;
    let cache = entry.cache();
    save_thumbnail(root, entry, &image)?;
    save(root, &cache, &bytes, exists(root, &cache)?)?;
    Ok(true)
}

fn upload_entry(root: &Path, client: &Client, entry: &Entry, known: bool) -> Result<bool, String> {
    let path = entry.available(root)?;
    if known && client.get_object(entry)?.is_some() {
        return Ok(false);
    }
    let bytes = read_image(&safe(root, &path)?)?;
    client.upload(entry, &bytes)
}
