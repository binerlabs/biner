use image::{Rgb, RgbImage};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::Path,
    process::Command,
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::Duration,
};

const MOUNT: &str = "/gallery-fixture/biner-gallery/v1/";
const PINS: &str = "docs/design/REFERENCES.json";
const PRIVATE: &str = "owner-private-catalog-metadata";
const KEY: &str = "gallery-test-key";
const SECRET: &str = "gallery-test-secret";
const TOKEN: &str = "gallery-test-token";

fn command(root: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_biner"));
    command
        .arg("refs")
        .args(args)
        .arg("--project")
        .arg(root)
        .arg("--json")
        .env("BINER_GALLERY_URL", "");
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

fn invoke(mut command: Command, status: i32) -> Value {
    let output = command.output().unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(status), "{stdout}\n{stderr}");
    for secret in [KEY, SECRET, TOKEN] {
        assert!(!stdout.contains(secret) && !stderr.contains(secret));
    }
    serde_json::from_str(&stdout).unwrap()
}

fn local(root: &Path, args: &[&str], status: i32) -> Value {
    invoke(command(root, args), status)
}

fn blocker(report: &Value) -> &str {
    report["blockers"][0].as_str().unwrap()
}

fn import(root: &Path, input: &Path, rgb: [u8; 3], version_of: Option<&str>) -> String {
    RgbImage::from_pixel(400, 200, Rgb(rgb))
        .save(input)
        .unwrap();
    let mut args = vec![
        "add",
        input.to_str().unwrap(),
        "--category",
        "app-ui",
        "--source",
        PRIVATE,
        "--tag",
        PRIVATE,
    ];
    if let Some(id) = version_of {
        args.extend(["--id", id]);
    }
    let imported = local(root, &args, 0);
    let item = &imported["imported"][0];
    format!("{}@{}", item["id"].as_str().unwrap(), item["version"])
}

#[derive(Clone)]
struct Call {
    method: String,
    path: String,
    signed: bool,
    content_type: Option<String>,
}

#[derive(Default)]
struct Bucket {
    objects: BTreeMap<String, (Vec<u8>, String)>,
    calls: Vec<Call>,
    deny: bool,
    race_index: bool,
    revision: u32,
}

struct Endpoint {
    addr: SocketAddr,
    bucket: Arc<Mutex<Bucket>>,
    server: Option<JoinHandle<()>>,
}

impl Endpoint {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let bucket = Arc::new(Mutex::new(Bucket::default()));
        let shared = Arc::clone(&bucket);
        let server = thread::spawn(move || {
            for stream in listener.incoming() {
                let stream = stream.unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(4)))
                    .unwrap();
                if !serve(stream, &shared) {
                    break;
                }
            }
        });
        Self {
            addr,
            bucket,
            server: Some(server),
        }
    }

    fn cli(&self, root: &Path, args: &[&str]) -> Command {
        let mut cli = command(root, args);
        cli.env("BINER_GALLERY_URL", format!("http://{}{MOUNT}", self.addr))
            .env("BINER_R2_ENDPOINT", format!("http://{}", self.addr))
            .env("BINER_R2_BUCKET", "gallery-fixture")
            .env("AWS_ACCESS_KEY_ID", KEY)
            .env("AWS_SECRET_ACCESS_KEY", SECRET)
            .env("AWS_SESSION_TOKEN", TOKEN);
        cli
    }

    fn run(&self, root: &Path, args: &[&str], status: i32) -> Value {
        invoke(self.cli(root, args), status)
    }

    fn calls(&self) -> Vec<Call> {
        std::mem::take(&mut self.bucket.lock().unwrap().calls)
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        drop(TcpStream::connect(self.addr));
        let result = self.server.take().unwrap().join();
        if !thread::panicking() {
            result.unwrap();
        }
    }
}

fn key(name: &str) -> String {
    format!("{MOUNT}{name}")
}

fn serve(mut stream: TcpStream, bucket: &Mutex<Bucket>) -> bool {
    let mut reader = BufReader::new(&mut stream);
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap() == 0 {
        return false;
    }
    let mut parts = line.split_ascii_whitespace();
    let method = parts.next().unwrap().to_owned();
    let path = parts.next().unwrap().to_owned();
    assert!(path.starts_with(MOUNT), "unrelated key requested: {path}");
    let mut headers = BTreeMap::new();
    loop {
        line.clear();
        reader.read_line(&mut line).unwrap();
        if line.trim().is_empty() {
            break;
        }
        let (name, value) = line.trim_end().split_once(':').unwrap();
        headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
    }
    let mut body = vec![
        0;
        headers
            .get("content-length")
            .map_or(0, |len| len.parse().unwrap())
    ];
    reader.read_exact(&mut body).unwrap();
    let signed = headers
        .get("authorization")
        .is_some_and(|value| value.contains(KEY));
    if signed {
        assert_eq!(headers["x-amz-security-token"], TOKEN);
    } else {
        assert!(
            !headers.contains_key("authorization") && !headers.contains_key("x-amz-security-token")
        );
    }
    let mut bucket = bucket.lock().unwrap();
    bucket.calls.push(Call {
        method: method.clone(),
        path: path.clone(),
        signed,
        content_type: headers.get("content-type").cloned(),
    });
    let (status, data, etag) = if bucket.deny {
        (
            "403 Forbidden",
            format!("{KEY} {SECRET} {TOKEN}").into_bytes(),
            None,
        )
    } else if method == "GET" {
        bucket
            .objects
            .get(&path)
            .map_or(("404 Not Found", vec![], None), |(bytes, etag)| {
                ("200 OK", bytes.clone(), Some(etag.clone()))
            })
    } else {
        assert_eq!(method, "PUT");
        assert!(signed);
        let current = bucket.objects.get(&path).map(|(_, etag)| etag);
        let allowed = if current.is_some() {
            headers.get("if-match") == current
        } else {
            headers.get("if-none-match").map(String::as_str) == Some("*")
        };
        if !allowed || path == key("index.json") && bucket.race_index {
            ("412 Precondition Failed", vec![], None)
        } else {
            bucket.revision += 1;
            let tag = format!("\"fixture-{}\"", bucket.revision);
            bucket.objects.insert(path, (body, tag.clone()));
            ("200 OK", vec![], Some(tag))
        }
    };
    drop(bucket);
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
        data.len()
    )
    .unwrap();
    if let Some(etag) = etag {
        write!(stream, "ETag: {etag}\r\n").unwrap();
    }
    write!(stream, "\r\n").unwrap();
    let _ = stream.write_all(&data);
    true
}

#[test]
fn bundled_gallery_can_export_and_collect_without_an_endpoint() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    let gallery = local(
        root,
        &[
            "gallery",
            "--category",
            "APP-UI",
            "--search",
            "evening tide",
        ],
        0,
    );
    assert_eq!(gallery["source"], "bundled");
    assert_eq!(gallery["entries"].as_array().unwrap().len(), 1);
    assert_eq!(gallery["entries"][0]["id"], "app-ui-2");
    assert!(!root.join("docs").exists());
    let mut export_command = command(
        root,
        &["publish-gallery", "--samples", "--export", "objects"],
    );
    export_command.env("BINER_GALLERY_URL", "invalid-for-offline-export");
    let export = invoke(export_command, 0);
    assert_eq!(export["exported"].as_array().unwrap().len(), 10);
    let object_root = root.join("objects");
    let index: Value =
        serde_json::from_slice(&fs::read(object_root.join("index.json")).unwrap()).unwrap();
    for row in index["entries"].as_array().unwrap() {
        let thumb = row["thumbnail"]["fingerprint"].as_str().unwrap();
        let orig = row["original"]["blob"]["fingerprint"].as_str().unwrap();
        assert!(object_root.join(format!("originals/{orig}.png")).is_file());
        let thumb = image::open(object_root.join(format!("thumbnails/{thumb}.png"))).unwrap();
        assert!(thumb.width() <= 320 && thumb.height() <= 320);
    }
    assert!(
        blocker(&local(
            root,
            &["publish-gallery", "--samples", "--export", "objects"],
            3
        ))
        .contains("must not exist")
    );
    assert!(
        blocker(&local(
            root,
            &[
                "collect",
                "--pick",
                "home=app-ui-2@1",
                "--sprint",
                "inactive"
            ],
            3
        ))
        .contains("active sprint")
    );
    assert!(!root.join(PINS).exists());
    let collected = local(root, &["collect", "--pick", "home=app-ui-2@1"], 0);
    assert_eq!(collected["pins"][0]["role"], "primary");
    assert!(
        root.join(collected["pins"][0]["path"].as_str().unwrap())
            .is_file()
    );
}

#[test]
fn sprint_attribution_requires_an_active_sprint_and_its_declared_surface() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    for args in [
        &[
            "init",
            "--name",
            "Gallery fixture",
            "--platform",
            "web",
            "--execute",
        ][..],
        &[
            "sprint",
            "new",
            "gallery-sprint",
            "--goal",
            "Collect in scope",
            "--task",
            "Prepare views",
            "--surface",
            "app-ui",
        ],
        &["sprint", "start", "gallery-sprint"],
    ] {
        let mut cli = Command::new(env!("CARGO_BIN_EXE_biner"));
        cli.current_dir(root).args(args).arg("--json");
        invoke(cli, 0);
    }
    let wrong = local(
        root,
        &[
            "collect",
            "--sprint",
            "gallery-sprint",
            "--pick",
            "onboarding=onboarding-1@1",
        ],
        3,
    );
    assert!(blocker(&wrong).contains("not declared"));
    assert!(!root.join(PINS).exists());
    let scoped = local(
        root,
        &[
            "collect",
            "--sprint",
            "gallery-sprint",
            "--pick",
            "app-ui=app-ui-1@1",
        ],
        0,
    );
    assert_eq!(scoped["sprint"], "gallery-sprint");
    let saved: Value = serde_json::from_slice(&fs::read(root.join(PINS)).unwrap()).unwrap();
    assert_eq!(saved["pins"][0]["surface"], "app-ui");
    assert!(
        saved["pins"][0]["use"]
            .as_str()
            .unwrap()
            .contains("gallery-sprint")
    );
}

#[test]
fn publishing_and_collecting_touch_only_reviewed_versions_and_surfaces() {
    let endpoint = Endpoint::new();
    let private = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let input = private.path().join("source.png");
    let first = import(private.path(), &input, [1, 2, 3], None);
    let second = import(
        private.path(),
        &input,
        [3, 2, 1],
        Some(first.split_once('@').unwrap().0),
    );
    let unrelated = import(private.path(), &input, [1, 3, 2], None);
    let published = endpoint.run(private.path(), &["publish-gallery", &first, &second], 0);
    assert_eq!(published["published"].as_array().unwrap().len(), 2);
    let calls = endpoint.calls();
    assert!(calls.iter().all(|call| call.signed));
    assert_eq!(calls.iter().filter(|call| call.method == "PUT" && call.content_type.as_deref() == Some("image/png")).count(), 4);
    assert_eq!(calls.last().unwrap().path, key("index.json"));
    let index_bytes = endpoint.bucket.lock().unwrap().objects[&key("index.json")]
        .0
        .clone();
    let index_text = String::from_utf8(index_bytes).unwrap();
    assert!(
        !index_text.contains(PRIVATE) && !index_text.contains(unrelated.split_once('@').unwrap().0)
    );
    assert_eq!(
        endpoint.run(private.path(), &["publish-gallery", &first], 0)["index_changed"],
        false
    );
    assert_eq!(
        endpoint
            .calls()
            .iter()
            .filter(|call| call.path == key("index.json") && call.method == "PUT")
            .count(),
        0
    );

    let root = project.path();
    let listed = endpoint.run(root, &["gallery", "--category", "app-ui"], 0);
    assert_eq!(listed["source"], "r2");
    assert_eq!(listed["entries"].as_array().unwrap().len(), 2);
    assert_eq!(endpoint.calls().len(), 1);
    let mut thumbnail = endpoint.cli(root, &["gallery", "--thumbnail", &first]);
    thumbnail.env("TMPDIR", cache.path());
    let thumb = invoke(thumbnail, 0);
    let path = Path::new(thumb["path"].as_str().unwrap());
    assert!(path.starts_with(cache.path().canonicalize().unwrap()));
    assert!(!path.starts_with(root.canonicalize().unwrap()));
    assert_eq!(image::open(path).unwrap().width(), 320);
    let calls = endpoint.calls();
    assert_eq!(calls.len(), 2);
    assert!(calls[1].path.starts_with(&key("thumbnails/")));
    assert!(calls.iter().all(|call| !call.signed));
    let preview = || {
        let mut original = endpoint.cli(root, &["gallery", "--original", &first]);
        original.env("TMPDIR", cache.path());
        invoke(original, 0)
    };
    let original = preview();
    let path = Path::new(original["path"].as_str().unwrap());
    assert!(path.starts_with(cache.path().canonicalize().unwrap()));
    let image = image::open(path).unwrap().into_rgb8();
    assert_eq!(image.dimensions(), (400, 200));
    assert_eq!(image.get_pixel(0, 0).0, [1, 2, 3]);
    let calls = endpoint.calls();
    assert_eq!(calls.len(), 2);
    assert!(calls[1].path.starts_with(&key("originals/")));
    assert!(calls.iter().all(|call| !call.signed));
    assert_eq!(preview()["path"], original["path"]);
    assert_eq!(endpoint.calls().len(), 1);
    assert!(!root.join("docs").exists());

    let batch = endpoint.run(
        root,
        &[
            "collect",
            "--pick",
            &format!("home={first}"),
            "--pick",
            &format!("billing={second}"),
            "--pick",
            &format!("billing={first}"),
        ],
        3,
    );
    assert!(blocker(&batch).contains("more than one pick"));
    assert!(endpoint.calls().is_empty());
    // A different ID in the second slot becomes an optional reference.
    endpoint.run(private.path(), &["publish-gallery", &unrelated], 0);
    endpoint.calls();
    let batch = endpoint.run(
        root,
        &[
            "collect",
            "--pick",
            &format!("home={first}"),
            "--pick",
            &format!("billing={second}"),
            "--pick",
            &format!("billing={unrelated}"),
        ],
        0,
    );
    assert_eq!(batch["pins"][0]["role"], "primary");
    assert_eq!(batch["pins"][1]["role"], "optional");
    for pin in batch["pins"].as_array().unwrap() {
        assert_eq!(
            image::open(root.join(pin["path"].as_str().unwrap()))
                .unwrap()
                .width(),
            400
        );
    }
    let calls = endpoint.calls();
    assert_eq!(calls.len(), 4);
    assert!(calls[1..].iter().all(|call| call.method == "GET"
        && !call.signed
        && call.path.starts_with(&key("originals/"))));
    let before = fs::read(root.join(PINS)).unwrap();
    let old: Value = serde_json::from_slice(&before).unwrap();
    let refused = endpoint.run(root, &["collect", "--pick", &format!("home={second}")], 3);
    assert!(blocker(&refused).contains("--replace"));
    assert_eq!(fs::read(root.join(PINS)).unwrap(), before);
    assert_eq!(endpoint.calls().len(), 1);
    endpoint.run(
        root,
        &["collect", "--pick", &format!("home={second}"), "--replace"],
        0,
    );
    let after: Value = serde_json::from_slice(&fs::read(root.join(PINS)).unwrap()).unwrap();
    assert_eq!(after["pins"][0], old["pins"][0]);
    assert_eq!(after["pins"][1], old["pins"][1]);
    assert_eq!(after["pins"][2]["version"], 2);
}

#[test]
fn gallery_errors_never_fall_back_or_commit_unverified_picks() {
    let endpoint = Endpoint::new();
    let private = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let input = private.path().join("source.png");
    let first = import(private.path(), &input, [8, 5, 3], None);
    let second = import(private.path(), &input, [3, 5, 8], None);
    let root = project.path();
    let denied = {
        endpoint.bucket.lock().unwrap().deny = true;
        endpoint.run(root, &["gallery"], 3)
    };
    assert!(blocker(&denied).contains("HTTP 403"));
    endpoint.bucket.lock().unwrap().deny = false;
    endpoint.run(private.path(), &["publish-gallery", &first], 0);
    let original_index = {
        let mut bucket = endpoint.bucket.lock().unwrap();
        bucket.race_index = true;
        bucket.objects[&key("index.json")].0.clone()
    };
    let race = endpoint.run(private.path(), &["publish-gallery", &second], 3);
    assert!(blocker(&race).contains("index changed"));
    {
        let mut bucket = endpoint.bucket.lock().unwrap();
        assert_eq!(bucket.objects[&key("index.json")].0, original_index);
        bucket.race_index = false;
    }
    endpoint.run(private.path(), &["publish-gallery", &second], 0);
    {
        let mut bucket = endpoint.bucket.lock().unwrap();
        let index: Value = serde_json::from_slice(&bucket.objects[&key("index.json")].0).unwrap();
        let id = second.split_once('@').unwrap().0;
        let row = index["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap();
        let image = row["original"]["blob"]["fingerprint"].as_str().unwrap();
        let thumb = row["thumbnail"]["fingerprint"].as_str().unwrap();
        bucket
            .objects
            .get_mut(&key(&format!("originals/{image}.png")))
            .unwrap()
            .0[0] ^= 1;
        bucket
            .objects
            .get_mut(&key(&format!("thumbnails/{thumb}.png")))
            .unwrap()
            .0[0] ^= 1;
    }
    let mut thumbnail = endpoint.cli(root, &["gallery", "--thumbnail", &second]);
    thumbnail.env("TMPDIR", cache.path());
    assert!(blocker(&invoke(thumbnail, 3)).contains("fingerprint"));
    let mut original = endpoint.cli(root, &["gallery", "--original", &second]);
    original.env("TMPDIR", cache.path());
    assert!(blocker(&invoke(original, 3)).contains("fingerprint"));
    let corrupt = endpoint.run(
        root,
        &[
            "collect",
            "--pick",
            &format!("a={first}"),
            "--pick",
            &format!("b={second}"),
        ],
        3,
    );
    assert!(blocker(&corrupt).contains("fingerprint"));
    assert!(!root.join("docs").exists());
    let unsafe_url = {
        let mut cli = command(root, &["gallery"]);
        cli.env(
            "BINER_GALLERY_URL",
            "https://user:pass@example.com/?signed=secret",
        );
        invoke(cli, 3)
    };
    assert!(blocker(&unsafe_url).contains("Invalid BINER_GALLERY_URL"));
    assert!(!unsafe_url.to_string().contains("user:pass"));

    {
        let mut bucket = endpoint.bucket.lock().unwrap();
        let (bytes, _) = bucket.objects.get_mut(&key("index.json")).unwrap();
        let mut index: Value = serde_json::from_slice(bytes).unwrap();
        let id = first.split_once('@').unwrap().0;
        let row = index["entries"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|row| row["id"] == id)
            .unwrap();
        row["title"] = Value::String("Different immutable row".into());
        *bytes = serde_json::to_vec(&index).unwrap();
    }
    endpoint.calls();
    let conflict = endpoint.run(private.path(), &["publish-gallery", &first], 3);
    assert!(blocker(&conflict).contains("immutable gallery version"));
    let calls = endpoint.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, "GET");
}
