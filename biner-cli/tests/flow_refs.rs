use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Command, Output},
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::Duration,
};

const CATALOG_KEY: &str = "/private-library/team/design/catalog.json";
const PIN_PATH: &str = "docs/design/REFERENCES.json";
const KEY: &str = "isolated-access-key";
const SECRET: &str = "isolated-secret";
const TOKEN: &str = "isolated-session-token";

fn cli(root: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_biner"));
    command
        .arg("refs")
        .args(args)
        .arg("--project")
        .arg(root)
        .arg("--json");
    for name in [
        "BINER_R2_ENDPOINT",
        "BINER_R2_BUCKET",
        "AWS_ACCESS_KEY_ID",
        "AWS_SECRET_ACCESS_KEY",
        "AWS_SESSION_TOKEN",
    ] {
        command.env_remove(name);
    }
    command
}

fn invoke(command: &mut Command, code: i32) -> Value {
    let output = command.output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(code),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_no_credentials(&output);
    let report = serde_json::from_slice::<Value>(&output.stdout).unwrap();
    assert_eq!(report["schema"], 1);
    report
}

fn assert_no_credentials(output: &Output) {
    for bytes in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(bytes);
        assert!(
            [KEY, SECRET, TOKEN, "AWS4-HMAC-SHA256", "X-Amz-Signature="]
                .iter()
                .all(|part| !text.contains(part)),
            "R2 credentials leaked in command output"
        );
    }
}

fn refs(root: &Path, args: &[&str], code: i32) -> Value {
    invoke(&mut cli(root, args), code)
}

fn image(path: &Path, format: ImageFormat, rgb: [u8; 3]) {
    DynamicImage::ImageRgb8(RgbImage::from_pixel(8, 12, Rgb(rgb)))
        .save_with_format(path, format)
        .unwrap();
}

fn import(root: &Path, path: &Path, new_version: Option<&str>) -> Value {
    let mut args = vec![
        "add",
        path.to_str().unwrap(),
        "--category",
        "mobile-ui",
        "--collection",
        "Studio",
        "--tag",
        "layout",
        "--captured",
        "2026-02-04",
        "--source",
        "Local studio <reference>",
        "--characteristics",
        "Left-aligned navigation",
        "--adaptation",
        "Adapt the hierarchy only",
    ];
    if let Some(id) = new_version {
        args.extend(["--id", id]);
    }
    refs(root, &args, 0)
}

#[test]
fn offline_import_preserves_exact_versions_and_unavailable_pins() {
    let root = tempfile::tempdir().unwrap();
    let input = tempfile::tempdir().unwrap();
    let root = root.path();
    let original = input.path().join("one.png");
    let revision = input.path().join("two.png");
    image(&original, ImageFormat::Png, [16, 32, 48]);
    image(&revision, ImageFormat::Png, [52, 24, 18]);

    assert_eq!(refs(root, &["list"], 0)["references"], json!([]));
    assert_eq!(
        refs(root, &["storage", "r2", "--prefix", "team/design"], 0)["storage"],
        "local"
    );
    assert!(!root.join("docs").exists());
    let first = import(root, &original, None);
    let first = &first["imported"][0];
    let id = first["id"].as_str().unwrap();
    let prior_path = first["path"].as_str().unwrap();
    let duplicate = import(root, &original, None);
    assert_eq!(duplicate["imported"], json!([]));
    assert_eq!(duplicate["deduplicated"][0]["id"], id);
    assert_eq!(duplicate["deduplicated"][0]["version"], 1);

    refs(
        root,
        &[
            "select",
            "app-ui",
            id,
            "--use",
            "Borrow the navigation hierarchy",
        ],
        0,
    );
    let pin = refs(root, &["pin", "app-ui"], 0);
    assert_eq!(pin["pins"][0]["version"], 1);
    assert_eq!(pin["pins"][0]["path"], prior_path);
    assert_eq!(pin["pins"][0]["fingerprint"], first["fingerprint"]);
    assert_eq!(pin["pins"][0]["captured"], "2026-02-04");
    assert_eq!(pin["pins"][0]["use"], "Borrow the navigation hierarchy");
    assert_eq!(pin["pins"][0]["object_key"], Value::Null);

    let update = import(root, &revision, Some(id));
    assert_eq!(update["imported"][0]["id"], id);
    assert_eq!(update["imported"][0]["version"], 2);
    assert_eq!(
        fs::read(root.join(prior_path)).unwrap(),
        fs::read(&original).unwrap()
    );
    assert_eq!(
        refs(root, &["preview", "--surface", "app-ui"], 0)["images"][0]["version"],
        1
    );
    refs(root, &["select", "app-ui", id], 0);
    let conflict = refs(root, &["pin", "app-ui"], 3);
    assert!(
        conflict["blockers"][0]
            .as_str()
            .unwrap()
            .contains("--replace")
    );
    let untouched: Value = serde_json::from_slice(&fs::read(root.join(PIN_PATH)).unwrap()).unwrap();
    assert_eq!(untouched["pins"][0]["version"], 1);
    assert_eq!(
        refs(root, &["pin", "app-ui", "--replace"], 0)["pins"][0]["version"],
        2
    );

    let old = format!("{id}@1");
    fs::remove_file(root.join(prior_path)).unwrap();
    let missing = refs(root, &["preview", &old], 1);
    assert!(
        missing["unavailable"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("Missing image")
    );
    import(root, &original, None);
    assert_eq!(
        refs(root, &["preview", &old], 0)["images"][0]["path"],
        prior_path
    );
    let new_path = update["imported"][0]["path"].as_str().unwrap();
    fs::write(root.join(new_path), b"corrupt original").unwrap();
    import_error(root, &revision, "different fingerprint");
    assert_eq!(fs::read(root.join(new_path)).unwrap(), b"corrupt original");
    let marked = refs(
        root,
        &[
            "pin",
            "app-ui",
            "--unavailable",
            id,
            "--reason",
            "Original was lost",
        ],
        0,
    );
    assert_eq!(marked["pins"][0]["version"], 2);
    assert_eq!(marked["pins"][0]["unavailable"], "Original was lost");
    assert_eq!(
        refs(
            root,
            &[
                "list",
                "--collection",
                "studio",
                "--category",
                "mobile-ui",
                "--tag",
                "layout",
                "--search",
                "hierarchy"
            ],
            0
        )["references"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        refs(root, &["list", "--surface", "email"], 0)["references"],
        json!([])
    );
}

fn import_error(root: &Path, source: &Path, message: &str) {
    let value = refs(
        root,
        &["add", source.to_str().unwrap(), "--category", "mobile-ui"],
        1,
    );
    assert!(
        value["errors"][0]["error"]
            .as_str()
            .unwrap()
            .contains(message)
    );
}

#[test]
fn directory_import_keeps_good_images_and_bounded_failures() {
    let root = tempfile::tempdir().unwrap();
    let input = tempfile::tempdir().unwrap();
    let nested = input.path().join("nested");
    fs::create_dir(&nested).unwrap();
    image(
        &input.path().join("one.jpg"),
        ImageFormat::Jpeg,
        [16, 32, 48],
    );
    image(&nested.join("two.webp"), ImageFormat::WebP, [52, 24, 18]);
    fs::write(input.path().join("corrupt.png"), b"\x89PNG\r\n\x1a\n").unwrap();
    fs::write(input.path().join("plain.txt"), b"unsupported").unwrap();
    fs::File::create(input.path().join("large.png"))
        .unwrap()
        .set_len(20 * 1024 * 1024 + 1)
        .unwrap();
    let value = refs(
        root.path(),
        &[
            "add",
            input.path().to_str().unwrap(),
            "--category",
            "custom-studies",
        ],
        1,
    );
    let formats = value["imported"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["format"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(formats, ["webp", "jpeg"]);
    let failures = value["errors"].as_array().unwrap();
    for expected in ["Invalid image header", "Unsupported image format", "20 MiB"] {
        assert!(
            failures
                .iter()
                .any(|row| row["error"].as_str().unwrap().contains(expected))
        );
    }
    assert_eq!(
        refs(root.path(), &["list", "--category", "custom-studies"], 0)["references"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[cfg(unix)]
#[test]
fn gallery_launches_local_contact_sheet_with_escaped_metadata() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::Builder::new()
        .prefix("refs space #")
        .tempdir()
        .unwrap();
    let inputs = tempfile::tempdir().unwrap();
    let source = inputs.path().join("example.png");
    image(&source, ImageFormat::Png, [44, 70, 10]);
    let reference = refs(
        root.path(),
        &[
            "add",
            source.to_str().unwrap(),
            "--category",
            "email",
            "--source",
            "<script>alert('a')</script>",
        ],
        0,
    );
    let id = reference["imported"][0]["id"].as_str().unwrap();
    refs(root.path(), &["select", "email", id], 0);
    let viewer = inputs.path().join(if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    });
    fs::write(&viewer, "#!/bin/sh\n[ -f \"$1\" ]\n").unwrap();
    fs::set_permissions(&viewer, fs::Permissions::from_mode(0o700)).unwrap();
    let view = invoke(
        cli(root.path(), &["preview", "--surface", "email", "--open"]).env("PATH", inputs.path()),
        0,
    );
    assert_eq!(view["opened"], true);
    let gallery = Path::new(view["gallery"].as_str().unwrap());
    let contents = fs::read_to_string(gallery).unwrap();
    fs::remove_dir_all(gallery.parent().unwrap()).unwrap();
    assert!(contents.contains("<img loading=\"lazy\" src=\"file://"));
    assert!(contents.contains("%20space%20%23"));
    assert!(contents.contains("&lt;script&gt;alert(&#39;a&#39;)&lt;/script&gt;"));
    assert!(!contents.contains("<script>"));
    let thumbnail = view["images"][0]["thumbnail"].as_str().unwrap();
    assert_eq!(image::open(root.path().join(thumbnail)).unwrap().width(), 8);
}

struct RequestRecord {
    method: String,
    key: String,
    if_match: Option<String>,
    if_none_match: Option<String>,
}

#[derive(Default)]
struct Bucket {
    objects: BTreeMap<String, (Vec<u8>, String)>,
    requests: Vec<RequestRecord>,
    deny: bool,
    conflict: bool,
}

struct Endpoint {
    address: std::net::SocketAddr,
    state: Arc<Mutex<Bucket>>,
    server: Option<JoinHandle<()>>,
}

impl Endpoint {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(Bucket::default()));
        let shared = Arc::clone(&state);
        let server = thread::spawn(move || {
            for stream in listener.incoming() {
                let stream = stream.unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(4)))
                    .unwrap();
                if !serve(stream, &shared) {
                    return;
                }
            }
        });
        Self {
            address,
            state,
            server: Some(server),
        }
    }

    fn run(&self, root: &Path, args: &[&str], code: i32) -> Value {
        invoke(
            cli(root, args)
                .env("BINER_R2_ENDPOINT", format!("http://{}", self.address))
                .env("BINER_R2_BUCKET", "private-library")
                .env("AWS_ACCESS_KEY_ID", KEY)
                .env("AWS_SECRET_ACCESS_KEY", SECRET)
                .env("AWS_SESSION_TOKEN", TOKEN),
            code,
        )
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        drop(TcpStream::connect(self.address));
        let result = self.server.take().unwrap().join();
        if !thread::panicking() {
            result.unwrap();
        }
    }
}

fn serve(mut stream: TcpStream, state: &Mutex<Bucket>) -> bool {
    let mut read = BufReader::new(&mut stream);
    let mut line = String::new();
    if read.read_line(&mut line).unwrap() == 0 {
        return false;
    }
    let mut request = line.split_ascii_whitespace();
    let method = request.next().unwrap().to_owned();
    let key = request.next().unwrap().to_owned();
    let mut headers = BTreeMap::new();
    loop {
        line.clear();
        read.read_line(&mut line).unwrap();
        if line.trim().is_empty() {
            break;
        }
        let (name, value) = line.trim_end().split_once(':').unwrap();
        headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
    }
    let auth = &headers["authorization"];
    assert!(auth.starts_with("AWS4-HMAC-SHA256 "));
    assert!(auth.contains(&format!("Credential={KEY}/")) && auth.contains("/auto/s3/aws4_request"));
    assert_eq!(auth.split("Signature=").nth(1).unwrap().len(), 64);
    assert_eq!(headers["x-amz-security-token"], TOKEN);
    assert!(key.starts_with("/private-library/team/design/"));
    let length = headers
        .get("content-length")
        .map_or(0, |v| v.parse().unwrap());
    let mut payload = vec![0; length];
    read.read_exact(&mut payload).unwrap();
    let (status, body, tag) = {
        let mut state = state.lock().unwrap();
        let if_match = headers.get("if-match");
        let if_none = headers.get("if-none-match");
        state.requests.push(RequestRecord {
            method: method.clone(),
            key: key.clone(),
            if_match: if_match.cloned(),
            if_none_match: if_none.cloned(),
        });
        if state.deny {
            (
                "403 Forbidden",
                format!("{KEY} {TOKEN} {SECRET} X-Amz-Signature=not-for-logs").into_bytes(),
                None,
            )
        } else if method == "GET" {
            match state.objects.get(&key) {
                Some((bytes, etag)) => ("200 OK", bytes.clone(), Some(etag.clone())),
                None => (
                    "404 Not Found",
                    b"<Error><Code>NoSuchKey</Code></Error>".to_vec(),
                    None,
                ),
            }
        } else {
            assert_eq!(method, "PUT");
            if key != CATALOG_KEY {
                assert_eq!(if_none.map(String::as_str), Some("*"));
            }
            let conflict = key == CATALOG_KEY && std::mem::take(&mut state.conflict);
            let current = state.objects.get(&key).map(|record| &record.1);
            if conflict
                || if_none.is_some_and(|value| value == "*") && current.is_some()
                || if_match.is_some() && if_match != current
            {
                ("412 Precondition Failed", Vec::new(), None)
            } else {
                assert!(if_match.is_some() || if_none.is_some());
                let tag = format!("\"{}\"", state.requests.len());
                state.objects.insert(key, (payload, tag.clone()));
                ("200 OK", Vec::new(), Some(tag))
            }
        }
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    )
    .unwrap();
    if let Some(tag) = tag {
        write!(stream, "ETag: {tag}\r\n").unwrap();
    }
    stream.write_all(b"\r\n").unwrap();
    stream.write_all(&body).unwrap();
    true
}

#[test]
fn r2_signed_requests_verify_cache_recover_original_and_reject_conflicts() {
    let publisher = tempfile::tempdir().unwrap();
    let consumer = tempfile::tempdir().unwrap();
    let input = tempfile::tempdir().unwrap();
    let source = input.path().join("source.png");
    image(&source, ImageFormat::Png, [1, 80, 150]);
    let endpoint = Endpoint::start();
    let first = import(publisher.path(), &source, None);
    let id = first["imported"][0]["id"].as_str().unwrap();
    let exact = format!("{id}@1");
    for root in [publisher.path(), consumer.path()] {
        endpoint.run(
            root,
            &["storage", "r2", "--prefix", "team/design", "--execute"],
            0,
        );
    }
    assert!(endpoint.state.lock().unwrap().requests.is_empty());
    let upload = endpoint.run(publisher.path(), &["sync", &exact, "--upload"], 0);
    assert_eq!(upload["uploaded"], json!([exact]));
    let pushed = {
        let state = endpoint.state.lock().unwrap();
        assert_eq!(state.requests.len(), 3);
        assert_eq!(state.requests[0].key, CATALOG_KEY);
        assert_eq!(state.requests[1].method, "PUT");
        assert_eq!(state.requests[2].if_none_match.as_deref(), Some("*"));
        state.requests[1].key.clone()
    };
    endpoint.run(consumer.path(), &["sync"], 0);
    assert_eq!(endpoint.state.lock().unwrap().requests.len(), 4);
    assert_eq!(
        refs(consumer.path(), &["list"], 0)["references"][0]["path"],
        Value::Null
    );
    refs(consumer.path(), &["select", "app-ui", &exact], 0);
    assert_eq!(
        endpoint.run(consumer.path(), &["sync"], 0)["cached"],
        json!([exact])
    );
    let pin = refs(consumer.path(), &["pin", "app-ui"], 0);
    let cached = consumer
        .path()
        .join(pin["pins"][0]["path"].as_str().unwrap());
    assert!(
        pin["pins"][0]["object_key"]
            .as_str()
            .unwrap()
            .starts_with("objects/")
    );
    let verified = fs::read(&cached).unwrap();
    assert_eq!(verified, fs::read(&source).unwrap());
    let before = endpoint.state.lock().unwrap().requests.len();
    assert_eq!(
        refs(consumer.path(), &["sync", "--offline", &exact], 0)["reused"],
        json!([exact])
    );
    assert_eq!(
        refs(consumer.path(), &["preview", &exact], 0)["images"][0]["version"],
        1
    );
    assert_eq!(endpoint.state.lock().unwrap().requests.len(), before);
    assert_eq!(
        endpoint.run(consumer.path(), &["sync", &exact], 0)["reused"],
        json!([exact])
    );
    assert_eq!(endpoint.state.lock().unwrap().requests.len(), before + 1);

    fs::write(&cached, b"bad cache").unwrap();
    let remote_entry = endpoint
        .state
        .lock()
        .unwrap()
        .objects
        .remove(&pushed)
        .unwrap();
    let missing = endpoint.run(consumer.path(), &["sync", &exact], 1);
    assert!(
        missing["errors"][0]["error"]
            .as_str()
            .unwrap()
            .contains("HTTP 404")
    );
    assert_eq!(fs::read(&cached).unwrap(), b"bad cache");
    endpoint
        .state
        .lock()
        .unwrap()
        .objects
        .insert(pushed.clone(), (vec![b'x'; verified.len()], remote_entry.1));
    let mismatch = endpoint.run(consumer.path(), &["sync", &exact], 1);
    assert!(
        mismatch["errors"][0]["error"]
            .as_str()
            .unwrap()
            .contains("fingerprint")
    );
    assert_eq!(fs::read(&cached).unwrap(), b"bad cache");
    endpoint.state.lock().unwrap().objects.remove(&pushed);
    assert_eq!(
        endpoint.run(publisher.path(), &["sync", &exact, "--upload"], 0)["uploaded"],
        json!([exact])
    );
    assert_eq!(
        endpoint.run(consumer.path(), &["sync", &exact], 0)["cached"],
        json!([exact])
    );
    assert_eq!(fs::read(&cached).unwrap(), verified);

    endpoint.state.lock().unwrap().deny = true;
    let denied = endpoint.run(consumer.path(), &["sync", &exact], 3);
    assert!(denied["blockers"][0].as_str().unwrap().contains("HTTP 403"));
    assert_eq!(
        refs(consumer.path(), &["preview", &exact], 0)["images"][0]["version"],
        1
    );
    endpoint.state.lock().unwrap().deny = false;

    image(&source, ImageFormat::Png, [90, 7, 204]);
    import(publisher.path(), &source, Some(id));
    let prior_catalog = endpoint.state.lock().unwrap().objects[CATALOG_KEY].clone();
    endpoint.state.lock().unwrap().conflict = true;
    let latest = format!("{id}@2");
    let conflict = endpoint.run(publisher.path(), &["sync", &latest, "--upload"], 3);
    assert!(
        conflict["blockers"][0]
            .as_str()
            .unwrap()
            .contains("Nothing was overwritten")
    );
    let state = endpoint.state.lock().unwrap();
    assert_eq!(state.objects[CATALOG_KEY], prior_catalog);
    assert_eq!(
        state.requests.last().unwrap().if_match.as_deref(),
        Some(prior_catalog.1.as_str())
    );
    drop(state);
    assert_eq!(
        endpoint.run(publisher.path(), &["sync", &latest, "--upload"], 0)["reused"],
        json!([latest])
    );
    assert_eq!(
        endpoint.run(consumer.path(), &["sync", &latest], 0)["cached"],
        json!([latest])
    );
    let pins: Value =
        serde_json::from_slice(&fs::read(consumer.path().join(PIN_PATH)).unwrap()).unwrap();
    assert_eq!(pins["pins"][0]["version"], 1);
    assert_eq!(fs::read(cached).unwrap(), verified);
}
