#[path = "history_tests.rs"]
mod history_tests;
#[path = "intelligence_tests.rs"]
mod intelligence_tests;

use super::*;
use clap::Parser;
use serde_json::Value;
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    thread,
    time::{Duration, Instant},
};

#[derive(Parser)]
struct Command {
    #[command(flatten)]
    args: Args,
}

fn parse(argv: &[&str]) -> Args {
    Command::parse_from(std::iter::once("aso").chain(argv.iter().copied())).args
}
fn deadline() -> Deadline {
    Deadline(Instant::now() + Duration::from_secs(15))
}

#[test]
fn tracking_is_a_separate_action_and_inputs_are_bounded() {
    for flags in [
        &["--execute"][..],
        &["--plan"],
        &["--auth"],
        &["--track", "--approve", "x"],
        &["--track", "--plan", "--execute"],
        &["--track", "--auth", "--execute"],
        &["--track", "--export", "new.json"],
        &["--track", "--rankings"],
        &["--history", "--rankings"],
        &["--history", "--export", "new.json"],
        &["--history", "--track"],
        &["--history", "--track", "--plan"],
        &["--history", "--track", "--auth"],
        &["--history", "--track", "--execute", "--approve", "x"],
        &["--opportunities", "--track"],
        &["--competitors", "123456789", "--track", "--execute"],
        &["--compare-storefronts", "US,GB", "--storefront", "US"],
        &["--history", "--compare-storefronts", "US,GB"],
        &["--history", "--opportunities"],
        &["--metadata-audit", "en-US"],
        &["--metadata-audit", "en-US", "--storefront", "US", "--track"],
        &[
            "--metadata-audit",
            "en-US",
            "--storefront",
            "US",
            "--rankings",
        ],
    ] {
        assert!(
            Command::try_parse_from(std::iter::once("aso").chain(flags.iter().copied())).is_err()
        );
    }
    for code in ["us", "id", "gb", "jp"] {
        assert_eq!(storefront(code).unwrap(), code.to_ascii_uppercase());
    }
    assert!(storefront("zz").is_err());
    assert_eq!(
        terms([" Meal  PLan ", "meal plan", "Groceries"].into_iter()).unwrap(),
        ["groceries", "meal plan"]
    );
    assert!(terms("ab,,cd".split(',')).is_err());
    assert!(terms(std::iter::repeat_n("alpha", 101)).is_err());
    assert!(terms(std::iter::once("𐐀".repeat(51).as_str())).is_err());
    // An explicit placeholder wins over an existing ASC app ID until release.
    assert!(matches!(
        selector(Some("1234567"), Some("tmp_alpha")),
        Ok(Selector::Placeholder {
            name: "tmp_alpha",
            asc: Some("1234567")
        })
    ));
    assert!(matches!(
        selector(None, Some("tmp_alpha")),
        Ok(Selector::Placeholder {
            name: "tmp_alpha",
            asc: None
        })
    ));
    assert!(matches!(
        selector(Some("1234567"), None),
        Ok(Selector::Live("1234567"))
    ));
    for (asc, tracked) in [
        (None, None),
        (Some("12345"), None),
        (None, Some(" ")),
        (Some("1234567"), Some("a\nb")),
    ] {
        assert_eq!(selector(asc, tracked).err().unwrap().code, "openaso_target");
    }
}

// Sanitized 0.7.0 tools/list, protocol 2025-06-18. Tool responses follow
// github.com/iam-rohid/openaso/tree/v0.7.0/src/main/mcp; no account data.
fn catalog() -> Value {
    let app = json!({"type":"string","minLength":1});
    let term = json!({"type":"string","minLength":1,"maxLength":100});
    let cc = json!({"type":"string","description":"storefront"});
    let local = json!({"readOnlyHint":true,"openWorldHint":false});
    let research = json!({"readOnlyHint":true,"openWorldHint":true});
    json!({"tools":[
        {"name":"list_apps","annotations":local,"inputSchema":{"type":"object","properties":{}}},
        {"name":"get_app_keywords","annotations":local,"inputSchema":{"type":"object","properties":{
            "app":app,"country":cc,"scope":{"type":"string","enum":["tracked","ranked"],"default":"tracked"},
            "window":{"type":"string","enum":["1d","7d","30d"],"default":"7d"},
            "includeHistory":{"type":"boolean","default":false},"limit":{"type":"integer","minimum":1,"maximum":1000,"default":200}},"required":["app"]}},
        {"name":"explore_keywords","annotations":research,"inputSchema":{"type":"object","$schema":"http://json-schema.org/draft-07/schema#","properties":{
            "terms":{"type":"array","minItems":1,"maxItems":50,"items":term},"app":app,"country":cc,
            "refresh":{"type":"boolean","default":false}},"required":["terms"]}},
        {"name":"get_keyword_ranking","annotations":research,"inputSchema":{"type":"object","properties":{
            "term":term,"country":cc,"limit":{"type":"integer","minimum":1,"maximum":250,"default":25}},"required":["term"]}},
        {"name":"add_keywords","annotations":{"readOnlyHint":false,"destructiveHint":false,"idempotentHint":true,"openWorldHint":true},
         "inputSchema":{"type":"object","properties":{"app":app,"country":cc,"terms":{"type":"array","minItems":1,"maxItems":100,"items":term}},"required":["app","terms"]}},
        {"name":"get_app","annotations":research,"inputSchema":{"type":"object","properties":{"app":app,"country":cc},"required":["app"]}}
    ]})
}

// A real loopback transport, bound only to a kernel-assigned port. The script
// asserts every request, including ordering and the absence of extra calls.
struct Exchange {
    request: Value,
    status: u16,
    result: Value,
}
fn rpc(method: &str, params: Value, result: Value) -> Exchange {
    Exchange {
        request: json!({"method":method,"params":params}),
        status: 200,
        result,
    }
}
fn call(name: &str, args: Value, value: Value) -> Exchange {
    rpc(
        "tools/call",
        json!({"name":name,"arguments":args}),
        json!({"content":[{"type":"text","text":value.to_string()}]}),
    )
}
fn handshake(tools: Value) -> Vec<Exchange> {
    vec![
        rpc(
            "initialize",
            json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"biner-doctor","version":"1"}}),
            json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"openaso","title":"OpenASO","version":"0.7.0"}}),
        ),
        Exchange {
            request: json!({"method":"notifications/initialized"}),
            status: 202,
            result: Value::Null,
        },
        rpc("tools/list", json!({}), tools),
    ]
}

fn serve(script: Vec<Exchange>, test: impl FnOnce(u16)) {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        let mut id = 1;
        for mut x in script {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut input = BufReader::new(&socket);
            let mut headers = String::new();
            loop {
                let n = input.read_line(&mut headers).unwrap();
                assert!(n > 0 && headers.len() < 8192, "missing HTTP request");
                if headers.ends_with("\r\n\r\n") {
                    break;
                }
            }
            assert!(headers.starts_with("POST /mcp HTTP/1.1\r\n"));
            assert!(headers.contains(&format!("Host: 127.0.0.1:{port}\r\n")));
            assert!(!headers.contains("Authorization:"));
            let length: usize = headers
                .lines()
                .find_map(|s| s.strip_prefix("Content-Length: "))
                .unwrap()
                .parse()
                .unwrap();
            let mut data = vec![0; length];
            input.read_exact(&mut data).unwrap();
            if x.request["method"] == "initialize" {
                id = 1;
            }
            x.request["jsonrpc"] = json!("2.0");
            if x.status != 202 {
                x.request["id"] = json!(id);
            }
            assert_eq!(serde_json::from_slice::<Value>(&data).unwrap(), x.request);
            let reply = match x.status {
                200 => json!({"jsonrpc":"2.0","id":id,"result":x.result}).to_string(),
                202 => String::new(),
                _ => x.result.to_string(),
            };
            // A write uses up its RPC ID even on a lost reply. A read retry
            // resends the same request, including the original ID.
            if x.status == 200 || x.request["params"]["name"] == "add_keywords" {
                id += 1;
            }
            write!(socket,"HTTP/1.1 {} Fixture\r\nRetry-After: 0\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",x.status,reply.len(),reply).unwrap();
        }
        listener
    });
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| test(port)));
    // Wake an inadvertently waiting fixture instead of hanging on an omitted call.
    let _ = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port));
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
    let listener = handle.join().unwrap();
    let (mut probe, _) = listener.accept().unwrap();
    probe
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    assert_eq!(
        probe.read(&mut [0]).unwrap(),
        0,
        "unexpected extra MCP request"
    );
}

#[test]
fn tools_are_discovered_across_pages_and_changed_schemas_never_called() {
    let temp = tempfile::tempdir().unwrap();
    for n in 0..3 {
        let mut page = catalog();
        match n {
            0 => page["tools"][2]["annotations"]["readOnlyHint"] = json!(false),
            1 => page["tools"][2]["inputSchema"]["properties"]["terms"]["maxItems"] = json!(49),
            _ => page["tools"][2]["name"] = json!("other"),
        }
        let mut script = handshake(json!({"tools":[],"nextCursor":"next"}));
        script.push(rpc("tools/list", json!({"cursor":"next"}), page));
        serve(script, |port| {
            let mut c = Client::connect(port, temp.path(), deadline()).unwrap();
            assert_eq!(
                c.call(Tool::Explore, json!({})).unwrap_err().code,
                "unsupported_capability"
            );
            c.require(Tool::Ranking).unwrap();
        });
    }
    let mut script = handshake(json!({"tools":[],"nextCursor":"again"}));
    script.push(rpc(
        "tools/list",
        json!({"cursor":"again"}),
        json!({"tools":[],"nextCursor":"again"}),
    ));
    serve(script, |port| {
        assert!(Client::connect(port, temp.path(), deadline()).is_err())
    });
}

#[test]
fn transient_reads_retry_but_denials_and_mcp_errors_do_not_leak_or_retry() {
    let temp = tempfile::tempdir().unwrap();
    let mut script = handshake(catalog());
    let mut wait = rpc("tools/list", json!({}), json!("busy"));
    wait.status = 429;
    script.insert(2, wait);
    let mut denied = call("list_apps", json!({}), json!("private"));
    denied.status = 403;
    script.push(denied);
    serve(script, |port| {
        let mut c = Client::connect(port, temp.path(), deadline()).unwrap();
        let e = c.call(Tool::Apps, json!({})).unwrap_err();
        assert_eq!(e.code, "openaso_denied");
        assert!(!e.message.contains("private"));
    });
    let mut script = handshake(catalog());
    let mut bad = call("list_apps", json!({}), json!("private"));
    bad.result["isError"] = json!(true);
    script.push(bad);
    serve(script, |port| {
        let mut c = Client::connect(port, temp.path(), deadline()).unwrap();
        let e = c.call(Tool::Apps, json!({})).unwrap_err();
        assert_eq!(e.code, "openaso_tool");
        assert!(!e.message.contains("private"));
    });
}

struct Fixture {
    _base: tempfile::TempDir,
    host: BuildHost,
    p: AutomationProject,
    dir: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let base = tempfile::tempdir().unwrap();
        let home = base.path().canonicalize().unwrap();
        let root = home.join("app");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("biner.toml"), "[integrations]\nopenaso=true\n").unwrap();
        fs::write(root.join("biner.automation.toml"),"schema_version=1\nscope='app'\n[aso]\ntracked_app='tmp_abc'\nkeywords=['alpha','beta']\n").unwrap();
        let mut host = plan::host().unwrap();
        host.home = home;
        host.cwd = root.clone();
        let p = config::automation(Some(&root), &host).unwrap();
        let dir = plan::dir(&host, &root, "aso").unwrap();
        Self {
            _base: base,
            host,
            p,
            dir,
        }
    }
    fn ctx(&self, port: u16) -> Context<'_> {
        Context {
            host: &self.host,
            p: &self.p,
            dir: &self.dir,
            d: deadline(),
            port,
        }
    }
    fn report(&self) -> AsoReport {
        let mut r = AsoReport::new("aso");
        r.result.storefront = "GB".into();
        r.result.requested = self.p.spec.aso.keywords.clone();
        r
    }
}

fn list(terms: &[&str]) -> Vec<Exchange> {
    vec![
        call(
            "list_apps",
            json!({}),
            json!({"apps":[{"id":"tmp_abc","name":"Example","unreleased":true,"country":"GB","keywords":terms.len()}],"folders":["private"]}),
        ),
        call(
            "get_app_keywords",
            json!({"app":"tmp_abc","country":"GB","scope":"tracked","limit":1000}),
            json!({"app":{"id":"tmp_abc"},"country":"GB","scope":"tracked","total":terms.len(),"keywords":terms.iter().map(|t|json!({"term":t,"notes":"private"})).collect::<Vec<_>>()}),
        ),
    ]
}

fn read(terms: &[&str]) -> Vec<Exchange> {
    let mut script = handshake(catalog());
    script.extend(list(terms));
    script
}

#[test]
fn tracking_binds_complete_state_and_recovers_accepted_write_without_replay() {
    let f = Fixture::new();
    let mut script = read(&["alpha"]);
    script.extend(read(&["alpha", "other"]));
    script.extend(read(&["alpha"]));
    let mut add = call(
        "add_keywords",
        json!({"app":"tmp_abc","country":"GB","terms":["beta"]}),
        json!("uncertain"),
    );
    add.status = 503;
    script.push(add);
    script.extend(list(&["alpha"]));
    script.extend(read(&["alpha"]));
    script.extend(read(&["beta", "alpha"]));
    serve(script, |port| {
        let ctx = f.ctx(port);
        let mut r = f.report();
        tracking(&ctx, &parse(&["--track", "--plan", "--auth"]), &mut r).unwrap();
        assert_eq!(r.result.additions, ["beta"]);
        assert!(
            !serde_json::to_string(&r.result)
                .unwrap()
                .contains("private")
        );
        let execute = parse(&[
            "--track",
            "--execute",
            "--approve",
            r.result.approval_digest.as_ref().unwrap(),
        ]);
        for code in ["stale_plan", "mutation_unresolved", "mutation_unresolved"] {
            assert_eq!(
                tracking(&ctx, &execute, &mut f.report()).unwrap_err().code,
                code
            );
        }
        let mut done = f.report();
        tracking(&ctx, &execute, &mut done).unwrap();
        assert!(done.result.additions.is_empty() && done.result.verified_at.is_some());
    });
}

#[test]
fn tracking_checks_identity_limit_and_completeness_before_approval() {
    let f = Fixture::new();
    let plan = parse(&["--track", "--plan", "--auth"]);
    let mut local = f.report();
    assert_eq!(
        perform(&f.host, &f.p, &parse(&["--track"]), deadline(), &mut local)
            .unwrap_err()
            .code,
        "openaso_discovery"
    );
    for total in [0, 1001] {
        let mut script = read(&["alpha"]);
        let page = script.last_mut().unwrap();
        let text = &mut page.result["content"][0]["text"];
        let mut body: Value = serde_json::from_str(text.as_str().unwrap()).unwrap();
        body["total"] = json!(total);
        *text = json!(body.to_string());
        serve(script, |port| {
            let mut report = f.report();
            assert!(tracking(&f.ctx(port), &plan, &mut report).is_err());
            assert!(report.result.approval_digest.is_none());
        });
    }
    let example = Selector::Placeholder {
        name: "Example",
        asc: None,
    };
    for (target, apps, diagnostic) in [
        (
            example,
            json!([{"id":"tmp_abc","name":"Example","country":"US","unreleased":true}]),
            "Expected one unreleased app in GB; found 1 candidate(s); candidate unreleased=true, country=US.",
        ),
        (
            example,
            json!([{"id":"tmp_abc","name":"Example","country":"GB","unreleased":true},{"id":"tmp_def","name":"Example","country":"GB","unreleased":true}]),
            "found 2 candidate(s).",
        ),
        (
            example,
            json!([{"id":"abc","name":"Example","country":"GB","unreleased":true}]),
            "candidate unreleased=true, country=GB, ID is not a tmp_ placeholder.",
        ),
        // The ASC record exists, but OpenASO only knows the prelaunch placeholder.
        (
            Selector::Live("123456789"),
            json!([{"id":"tmp_abc","name":"Example","country":"GB","unreleased":true}]),
            "Expected one released app in GB; found 0 candidate(s); 1 unreleased app(s) exist, so set [aso].tracked_app",
        ),
        (
            Selector::Live("123456789"),
            json!([{"id":"123456789","name":"Example","country":"GB","unreleased":true}]),
            "found 1 candidate(s); candidate unreleased=true, country=GB.",
        ),
    ] {
        let mut script = handshake(catalog());
        script.push(call("list_apps", json!({}), json!({"apps":apps})));
        serve(script, |port| {
            let mut client = Client::connect(port, &f.dir, deadline()).unwrap();
            let err = read_state(&mut client, target, "GB").err().unwrap();
            assert_eq!(err.code, "openaso_target");
            assert!(err.message.contains(diagnostic), "{}", err.message);
        });
    }
}

#[test]
fn explicit_placeholder_wins_over_asc_id_and_warns_after_release() {
    let mut f = Fixture::new();
    f.p.app.asc_app_id = Some(config::Scalar::Text("123456789".into()));
    for released in [false, true] {
        let mut apps = vec![
            json!({"id":"tmp_abc","name":"Example","unreleased":true,"country":"GB","keywords":2}),
        ];
        if released {
            apps.push(json!({"id":"123456789","name":"Example","unreleased":false,"country":"GB","keywords":0}));
        }
        let mut script = handshake(catalog());
        script.push(call("list_apps", json!({}), json!({ "apps": apps })));
        script.push(call(
            "get_app_keywords",
            json!({"app":"tmp_abc","country":"GB","scope":"tracked","limit":1000}),
            json!({"app":{"id":"tmp_abc"},"country":"GB","scope":"tracked","total":2,"keywords":[{"term":"alpha"},{"term":"beta"}]}),
        ));
        serve(script, |port| {
            let mut r = f.report();
            tracking(
                &f.ctx(port),
                &parse(&["--track", "--plan", "--auth"]),
                &mut r,
            )
            .unwrap();
            assert_eq!(r.result.tracked_app_id.as_deref(), Some("tmp_abc"));
            assert!(r.result.additions.is_empty());
            let data = serde_json::to_value(&r.result).unwrap();
            if released {
                assert_eq!(r.result.warnings.len(), 1);
                assert!(r.result.warnings[0].contains("Remove [aso].tracked_app after release"));
            } else {
                assert!(data.get("warnings").is_none());
            }
        });
    }
}

#[test]
fn research_batches_are_scoped_and_failures_never_disclose_raw_error_text() {
    let f = Fixture::new();
    for (code, count) in [("US", 50), ("ID", 51), ("GB", 100)] {
        let mut r = f.report();
        r.result.storefront = code.into();
        r.result.requested = (0..count).map(|n| format!("word{n:02}")).collect();
        let mut script = handshake(catalog());
        for chunk in r.result.requested.chunks(50) {
            let mut found = Vec::new();
            let mut failed = Vec::new();
            for term in chunk {
                if term == "word00" {
                    failed.push(json!({"term":term,"error":"private"}));
                } else {
                    found.push(json!({"term":term,"updated":"2020-05-20T12:00:01.123Z","topApps":[],"results":0,"popularity":null,"difficulty":0}));
                }
            }
            script.push(call(
                "explore_keywords",
                json!({"country":code,"terms":chunk,"refresh":false}),
                json!({"country":code,"keywords":found,"failed":failed}),
            ));
        }
        serve(script, |port| {
            let err = research::collect(&f.ctx(port), &parse(&[]), &mut r).unwrap_err();
            assert_eq!(err.code, "openaso_partial");
            let data = serde_json::to_value(&r.result).unwrap();
            assert!(!data.to_string().contains("private"));
            assert_eq!(data["research"]["failed"], json!(["word00"]));
            let first = &data["research"]["keywords"][0];
            assert_eq!(first["fresh_at_observation"], false);
            assert_eq!(first["difficulty"], 0);
            assert!(first["popularity"].is_null());
            assert_eq!(first["results"], 0);
        });
    }
}

#[test]
fn expanded_rankings_match_app_id_storefront_and_timestamp() {
    let mut f = Fixture::new();
    f.p.app.asc_app_id = Some(config::Scalar::Text("123456789".into()));
    let mut r = f.report();
    r.result.requested.truncate(1);
    let mut script = handshake(catalog());
    let updated = "2024-03-01T12:34:56.000Z";
    script.push(call("explore_keywords",json!({"app":"123456789","country":"GB","terms":["alpha"],"refresh":false}),json!({"country":"GB","app":{"id":"123456789"},"keywords":[{
        "term":"alpha","updated":updated,"topApps":["Another","Example"],"position":2,"results":2,"popularity":20,"difficulty":40}]})));
    script.push(call("get_keyword_ranking",json!({"term":"alpha","country":"GB","limit":25}),json!({
        "term":"alpha","country":"GB","results":2,"popularity":20,"difficulty":40,"updated":updated,"stale":true,
        "apps":[{"id":"123456788","name":"Another","position":1},{"id":"123456789","name":"Example","position":2}]})));
    serve(script, |port| {
        let err = research::collect(
            &f.ctx(port),
            &parse(&["--rankings", "--export", "results.json"]),
            &mut r,
        )
        .unwrap_err();
        assert_eq!(err.code, "openaso_partial");
        let data: Value =
            serde_json::from_slice(&fs::read(f.host.cwd.join("results.json")).unwrap()).unwrap();
        assert_eq!(data["keywords"][0]["snapshot_position"], 2);
        assert_eq!(data["keywords"][0]["rankings"][0]["id"], "123456788");
        assert_eq!(data["keywords"][0]["fresh_at_observation"], false);
        assert!(!f.dir.join("history").exists());
    });
}

#[test]
fn mismatched_country_or_missing_rows_do_not_create_snapshots() {
    let f = Fixture::new();
    for country in ["ID", "GB"] {
        let mut script = handshake(catalog());
        script.push(call(
            "explore_keywords",
            json!({"country":"GB","terms":["alpha","beta"],"refresh":false}),
            json!({"country":country,"keywords":[]}),
        ));
        serve(script, |port| {
            let err = research::collect(&f.ctx(port), &parse(&[]), &mut f.report()).unwrap_err();
            assert_eq!(err.code, "openaso_response");
            assert_eq!(fs::read_dir(&f.dir).unwrap().count(), 0);
        });
    }
}

#[test]
fn verified_addition_reads_back_exact_set_and_noop_needs_no_approval() {
    let f = Fixture::new();
    let mut script = read(&["alpha"]);
    script.extend(read(&["alpha"]));
    script.push(call(
        "add_keywords",
        json!({"app":"tmp_abc","country":"GB","terms":["beta"]}),
        json!({"app":{"id":"tmp_abc"},"country":"GB","added":1,"keywords":[{"term":"beta"}]}),
    ));
    script.extend(list(&["beta", "alpha"]));
    script.extend(read(&["alpha", "beta"]));
    serve(script, |port| {
        let ctx = f.ctx(port);
        let mut r = f.report();
        tracking(&ctx, &parse(&["--track", "--auth"]), &mut r).unwrap();
        let mut applied = f.report();
        tracking(
            &ctx,
            &parse(&[
                "--track",
                "--execute",
                "--approve",
                r.result.approval_digest.as_ref().unwrap(),
            ]),
            &mut applied,
        )
        .unwrap();
        assert_eq!(applied.stage, "tracking_readback");
        assert!(applied.result.verified_at.is_some());
        let mut noop = f.report();
        tracking(&ctx, &parse(&["--track", "--execute"]), &mut noop).unwrap();
        assert!(noop.result.additions.is_empty());
    });
}
