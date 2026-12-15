//! Hermetic end-to-end HTTP integration test.
//!
//! Starts a REAL local HTTP/1.1 server on an ephemeral port, points the SDK's
//! public client at it, and drives the public async API so the SDK's REAL
//! reqwest client makes:
//!   1. a GET /context  (via `create_context().await`)
//!   2. a PUT /context  (via `sdk.publish(&params).await` after treatment + track)
//!
//! No live backend, no mocking crate -- a tiny tokio TCP server is used so the
//! whole thing runs in this repo's own PR CI.

use std::sync::{Arc, Mutex};

use absmartly::{Client, ContextOptions};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

struct BodyAllocationCounter;

thread_local! {
    // Only track allocations at least as large as the test's response body.
    static BODY_ALLOCATIONS: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((usize::MAX, 0)) };
}

fn count_body_allocation(size: usize) {
    let _ = BODY_ALLOCATIONS.try_with(|count| {
        let (minimum, total) = count.get();
        if size >= minimum {
            count.set((minimum, total + 1));
        }
    });
}

unsafe impl std::alloc::GlobalAlloc for BodyAllocationCounter {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        count_body_allocation(layout.size());
        std::alloc::System.alloc(layout)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
        std::alloc::System.dealloc(ptr, layout);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: std::alloc::Layout, size: usize) -> *mut u8 {
        count_body_allocation(size);
        std::alloc::System.realloc(ptr, layout, size)
    }
}

#[global_allocator]
static ALLOCATOR: BodyAllocationCounter = BodyAllocationCounter;

/// A single request captured by the mock server.
#[derive(Debug, Default, Clone)]
struct Captured {
    method: String,
    path: String, // full request target, e.g. "/context?application=..."
    headers: Vec<(String, String)>,
    body: String,
}

impl Captured {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Shared record of all requests the server saw.
type Log = Arc<Mutex<Vec<Captured>>>;

/// Parse a raw HTTP/1.1 request (already fully read) into a `Captured`.
fn parse_request(raw: &str) -> Captured {
    let mut cap = Captured::default();
    let header_end = raw.find("\r\n\r\n").unwrap_or(raw.len());
    let (head, body) = raw.split_at(header_end);
    // Drop exactly the header separator so every body byte is kept.
    cap.body = body.strip_prefix("\r\n\r\n").unwrap_or(body).to_string();

    let mut lines = head.split("\r\n");
    if let Some(request_line) = lines.next() {
        let mut parts = request_line.split_whitespace();
        cap.method = parts.next().unwrap_or_default().to_string();
        cap.path = parts.next().unwrap_or_default().to_string();
    }
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            cap.headers
                .push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    cap
}

/// Read a full HTTP request from the socket, honoring Content-Length so the
/// PUT body is captured in full.
async fn read_full_request(stream: &mut tokio::net::TcpStream) -> String {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];

    loop {
        let n = stream.read(&mut tmp).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);

        let text = String::from_utf8_lossy(&buf);
        if let Some(header_end) = text.find("\r\n\r\n") {
            // Determine declared body length (if any) and keep reading until we
            // have all of it.
            let head = &text[..header_end];
            let content_length = head
                .split("\r\n")
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    if k.trim().eq_ignore_ascii_case("content-length") {
                        v.trim().parse::<usize>().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(0);

            let body_so_far = buf.len() - (header_end + 4);
            if body_so_far >= content_length {
                break;
            }
        }
    }

    String::from_utf8_lossy(&buf).to_string()
}

/// Start the mock server. Returns the base URL ("http://127.0.0.1:<port>")
/// and the shared request log.
async fn start_mock_server() -> (String, Log) {
    // A single full-on experiment so a treatment produces a real exposure that
    // ends up in the publish body. unit_type matches the unit we set below.
    let get_body = r#"{"experiments":[{"id":1,"name":"exp_test","unitType":"session_id","iteration":1,"fullOnVariant":1,"trafficSplit":[0.0,1.0],"split":[0.5,0.5],"variants":[{"config":null},{"config":null}],"variables":{}}]}"#;

    start_mock_server_with_body(get_body.to_string()).await
}

async fn start_mock_server_with_body(get_body: String) -> (String, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{}", addr);
    let log: Log = Arc::new(Mutex::new(Vec::new()));

    let log_clone = log.clone();
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = match listener.accept().await {
                Ok(v) => v,
                Err(_) => continue,
            };
            let log = log_clone.clone();
            let get_body = get_body.to_string();
            tokio::spawn(async move {
                let raw = read_full_request(&mut stream).await;
                let cap = parse_request(&raw);
                let method = cap.method.clone();
                log.lock().unwrap().push(cap);

                let response = if method == "PUT" {
                    let body = "{}";
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        get_body.len(),
                        get_body
                    )
                };
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.flush().await;
            });
        }
    });

    (base, log)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_http_get_and_put_against_local_server() {
    let (base, log) = start_mock_server().await;

    let api_key = "test-api-key";
    let application = "www";
    let environment = "production";

    let sdk = Client::builder()
        .endpoint(&base)
        .api_key(api_key)
        .application(application)
        .environment(environment)
        .agent("absmartly-rust-sdk")
        .build()
        .expect("SDK should build");

    // ---- 1. GET /context (real HTTP fetch driving context to ready) ----
    let mut context = sdk
        .create_context(
            [("session_id", "bleh@absmartly.com")],
            Some(ContextOptions::default()),
        )
        .await
        .expect("create_context should fetch and succeed");

    assert!(context.is_ready(), "context should be ready after fetch");

    // ---- Queue an event: treatment (exposure) + track (goal) ----
    let _variant = context.treatment("exp_test").unwrap();
    context
        .track("payment", serde_json::json!({ "value": 42 }))
        .expect("track should succeed");
    assert!(
        context.pending() > 0,
        "there should be a pending event to publish"
    );

    // ---- 2. PUT /context (real HTTP publish, awaitable) ----
    let mut params = context.get_publish_params();
    params.published_at = 0;
    for exposure in params.exposures.iter_mut().flatten() {
        exposure.exposed_at = 0;
    }
    for goal in params.goals.iter_mut().flatten() {
        goal.achieved_at = 0;
    }
    sdk.publish(&params).await.expect("publish should succeed");

    // ---------- Assertions on what the server actually received ----------
    let captured = log.lock().unwrap().clone();

    // GET assertions: path is /context and the query carries application + environment.
    let get = captured
        .iter()
        .find(|c| c.method == "GET")
        .expect("server should have received a GET");
    let (get_path, get_query) = get.path.split_once('?').unwrap_or((get.path.as_str(), ""));
    assert_eq!(get_path, "/context", "GET path should be /context");
    assert!(
        get_query.contains(&format!("application={}", application)),
        "GET query should contain application={}, got: {}",
        application,
        get_query
    );
    assert!(
        get_query.contains(&format!("environment={}", environment)),
        "GET query should contain environment={}, got: {}",
        environment,
        get_query
    );

    // PUT assertions: method/path, headers the SDK actually sends, body fields.
    let put = captured
        .iter()
        .find(|c| c.method == "PUT")
        .expect("server should have received a PUT");
    let (put_path, _) = put.path.split_once('?').unwrap_or((put.path.as_str(), ""));
    assert_eq!(put_path, "/context", "PUT path should be /context");

    // The publish request must carry the full canonical header set, matching the
    // collector contract and the other SDKs.
    assert_eq!(
        put.header("X-API-Key"),
        Some(api_key),
        "PUT must carry the X-API-Key header"
    );
    assert_eq!(
        put.header("X-Application"),
        Some(application),
        "PUT must carry the X-Application header"
    );
    assert_eq!(
        put.header("X-Environment"),
        Some(environment),
        "PUT must carry the X-Environment header"
    );
    assert_eq!(
        put.header("X-Application-Version"),
        Some("0"),
        "PUT must carry X-Application-Version: 0"
    );
    assert_eq!(
        put.header("Content-Type"),
        Some("application/json"),
        "PUT must declare Content-Type: application/json"
    );
    let agent = put.header("X-Agent").expect("PUT must carry an X-Agent");
    assert_eq!(agent, absmartly::SDK_AGENT);

    // Pin the actual request encoder, not just direct PublishParams serialization.
    let uid = params.units[0].uid.as_ref().unwrap();
    let expected = concat!(
        "{\"publishedAt\":0,\"units\":[{\"type\":\"session_id\",\"uid\":",
        "\"UID\"}],\"hashed\":true,\"exposures\":[{\"id\":1,\"name\":\"exp_test\",",
        "\"exposedAt\":0,\"unit\":\"session_id\",\"variant\":1,\"assigned\":true,",
        "\"eligible\":true,\"overridden\":false,\"fullOn\":true,\"custom\":false,",
        "\"audienceMismatch\":false,\"ruleOverride\":false}],\"goals\":[{\"name\":\"payment\",",
        "\"properties\":{\"value\":42},\"achievedAt\":0}]}"
    )
    .replace("UID", uid);
    assert_eq!(put.body.as_bytes(), expected.as_bytes());

    // Body JSON fields required by the wire contract.
    let body: serde_json::Value =
        serde_json::from_str(&put.body).expect("PUT body should be valid JSON");
    assert!(
        body.get("hashed").and_then(|v| v.as_bool()).is_some(),
        "publish body must contain `hashed`"
    );
    assert!(
        body.get("units").and_then(|v| v.as_array()).is_some(),
        "publish body must contain a `units` array"
    );
    let units = body["units"].as_array().unwrap();
    assert!(!units.is_empty(), "`units` should not be empty");
    assert!(
        units[0].get("type").is_some() && units[0].get("uid").is_some(),
        "each unit should have `type` and `uid`"
    );
    assert!(
        body.get("publishedAt").and_then(|v| v.as_i64()).is_some(),
        "publish body must contain `publishedAt` (epoch millis)"
    );

    // We did a treatment + track, so exposures and goals should both be present.
    let exposures = body
        .get("exposures")
        .and_then(|v| v.as_array())
        .expect("publish body should contain an `exposures` array after a treatment");
    assert!(!exposures.is_empty(), "`exposures` should not be empty");
    let goals = body
        .get("goals")
        .and_then(|v| v.as_array())
        .expect("publish body should contain a `goals` array after a track");
    assert!(!goals.is_empty(), "`goals` should not be empty");
    assert_eq!(
        goals[0].get("name").and_then(|v| v.as_str()),
        Some("payment"),
        "tracked goal name should round-trip"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn publish_returns_error_on_final_3xx_response() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                continue;
            };
            tokio::spawn(async move {
                let _ = read_full_request(&mut stream).await;
                let _ = stream
                    .write_all(b"HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n")
                    .await;
                let _ = stream.flush().await;
            });
        }
    });

    let sdk = Client::builder()
        .endpoint(&base)
        .api_key("k")
        .application("www")
        .environment("production")
        .build()
        .expect("SDK should build");
    let params = absmartly::PublishParams {
        published_at: 0,
        units: vec![],
        hashed: true,
        exposures: None,
        goals: None,
        attributes: None,
    };
    let err = sdk
        .publish(&params)
        .await
        .expect_err("a 304 publish response must be an error, not a panic");
    assert!(err.to_string().contains("304"), "unexpected error: {err}");
}

/// The fetched context keeps the `switchbackClusters` order: the first
/// declared unit (`z_unit`, not alphabetically first) serves.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fetched_switchback_keeps_the_declared_cluster_order() {
    let (base, _log) = start_mock_server_with_body(
        r#"{"experiments":[{"id":7,"name":"sb","unitType":"a_unit","iteration":1,"split":[0.5,0.5],"trafficSplit":[0.0,1.0],"variants":[{"config":null},{"config":null}],"randomizationType":"switchback","switchbackClusters":{"z_unit":"city","a_unit":"city"},"switchbackStartAt":1704067200000,"switchbackPeriodMs":1440000000000}]}"#
            .to_string(),
    )
    .await;
    let sdk = Client::builder()
        .endpoint(&base)
        .api_key("k")
        .application("www")
        .environment("production")
        .build()
        .unwrap();
    let mut context = sdk
        .create_context([("a_unit", "a1"), ("z_unit", "z1")], None)
        .await
        .unwrap();
    context.set_attribute("city", "Lisboa").unwrap();
    context.treatment("sb").unwrap();
    let exposures = context.get_publish_params().exposures.unwrap();
    assert_eq!(exposures.len(), 1);
    assert_eq!(exposures[0].unit.as_deref(), Some("z_unit"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fetched_contexts_and_refresh_preserve_holdouts() {
    let fixture = serde_json::json!({
        "experiments": [{
            "id": 1, "name": "covered", "unitType": "session_id", "iteration": 1,
            "fullOnVariant": 1, "trafficSplit": [0.0, 1.0], "split": [0.5, 0.5],
            "holdoutIds": [11],
            "variants": [{"config": "{\"color\":\"control\"}"},
                         {"config": "{\"color\":\"treatment\"}"}]
        }],
        "holdouts": [{
            "id": 11, "name": "holdout", "unitType": "session_id", "iteration": 1,
            "seedHi": 13, "seedLo": 111, "split": [1.0, 0.0],
            "variants": [{"config": null}, {"config": null}]
        }]
    });
    let (base, log) = start_mock_server_with_body(fixture.to_string()).await;
    let sdk = Client::new(&base, "k", "www", "production").unwrap();
    let units = [("session_id", "fetched-user")];
    let ready = sdk.create_context(units, None).await.unwrap();
    let or_failed = sdk.create_context_or_failed(units, None).await;
    // Start without holdouts so refresh must introduce coverage, rather than
    // merely retain an already-cached suppressed assignment.
    let mut without_holdouts = fixture.clone();
    without_holdouts["holdouts"] = serde_json::json!([]);
    let mut refreshed = sdk.create_context_with(
        units,
        serde_json::from_value(without_holdouts).unwrap(),
        None,
    );
    assert_eq!(refreshed.peek("covered").unwrap(), 1);
    refreshed.refresh().unwrap();

    for mut ctx in [ready, or_failed, refreshed] {
        assert!(ctx.is_ready());
        assert!(!ctx.is_failed());
        assert_eq!(ctx.peek("covered").unwrap(), 0);
        assert_eq!(
            ctx.peek_variable_value("color", "default").unwrap(),
            "control"
        );
        assert_eq!(ctx.pending(), 0);
        assert_eq!(ctx.treatment("covered").unwrap(), 0);
        assert_eq!(ctx.variable_value("color", "default").unwrap(), "control");
        let exposures = ctx.get_publish_params().exposures.unwrap();
        assert_eq!(exposures.len(), 1);
        assert_eq!(exposures[0].id, 11);
        assert_eq!(exposures[0].variant, 0);
    }
    assert_eq!(
        log.lock()
            .unwrap()
            .iter()
            .filter(|r| r.method == "GET")
            .count(),
        3
    );
}

/// A configured application version reaches `X-Application-Version` on the
/// context fetch, the fetch-based refresh, the context's own publish and
/// `Client::publish`; a
/// version the Collector cannot read as a whole number is sent as `0`, as in
/// the Java and JavaScript SDKs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn configured_application_version_is_sent_on_every_request() {
    for (configured, sent) in [
        (Some("1234"), "1234"),
        (Some(" 42 "), "42"),
        (Some("2.4.1"), "0"),
        (Some("1234567890123456789"), "0"),
        (Some(""), "0"),
        (None, "0"),
    ] {
        let (base, log) = start_mock_server().await;
        let mut builder = Client::builder()
            .endpoint(&base)
            .api_key("k")
            .application("www")
            .environment("production");
        if let Some(version) = configured {
            builder = builder.application_version(version);
        }
        let sdk = builder.build().unwrap();
        let mut context = sdk
            .create_context([("session_id", "u1")], None)
            .await
            .unwrap();
        context.treatment("exp_test").unwrap();
        tokio::task::block_in_place(|| {
            context.refresh().unwrap();
            context.publish().unwrap();
        });
        // Client::publish sends through the client's own path.
        let params = context.get_publish_params();
        sdk.publish(&params).await.unwrap();
        let captured = log.lock().unwrap();
        let methods: Vec<&str> = captured.iter().map(|c| c.method.as_str()).collect();
        assert_eq!(methods, ["GET", "GET", "PUT", "PUT"], "{:?}", configured);
        for request in captured.iter() {
            assert_eq!(
                request.header("X-Application-Version"),
                Some(sent),
                "{} for {:?}",
                request.method,
                configured
            );
            // Compression is off by default: no header, as in 0.3.0.
            assert_eq!(request.header("Accept-Encoding"), None);
        }
    }
}

/// With compression enabled, the context fetch and the fetch-based refresh
/// ask for gzip and br; both publish paths are sent as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn accept_compressed_sets_accept_encoding_on_context_fetches_only() {
    let (base, log) = start_mock_server().await;
    let sdk = compressed_sdk(&base, 5);
    let mut context = sdk
        .create_context([("session_id", "u1")], None)
        .await
        .unwrap();
    context.treatment("exp_test").unwrap();
    tokio::task::block_in_place(|| {
        context.refresh().unwrap();
        context.publish().unwrap();
    });
    sdk.publish(&context.get_publish_params()).await.unwrap();
    let captured = log.lock().unwrap();
    let sent: Vec<(&str, Option<&str>)> = captured
        .iter()
        .map(|c| (c.method.as_str(), c.header("Accept-Encoding")))
        .collect();
    assert_eq!(
        sent,
        [
            ("GET", Some("gzip, br")),
            ("GET", Some("gzip, br")),
            ("PUT", None),
            ("PUT", None)
        ]
    );
}

/// Start a server that answers each `GET /context` with the next body in
/// `bodies` (the last one repeats), encoded as the request's Accept-Encoding
/// allows, preferring br, then gzip, then identity, as the cross-SDK context
/// server does. Each response's Content-Encoding is logged with its request.
async fn start_negotiating_server(
    bodies: Vec<String>,
) -> (String, Arc<Mutex<Vec<(Captured, String)>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let log = Arc::new(Mutex::new(Vec::new()));
    let log_clone = log.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                continue;
            };
            let raw = read_full_request(&mut stream).await;
            let cap = parse_request(&raw);
            let accepted: Vec<String> = cap
                .header("Accept-Encoding")
                .unwrap_or("")
                .split(',')
                .map(|c| c.split(';').next().unwrap().trim().to_ascii_lowercase())
                .collect();
            let body = {
                let log = log_clone.lock().unwrap();
                bodies[log.len().min(bodies.len() - 1)].clone()
            };
            let (coding, encoded) = if accepted.iter().any(|c| c == "br") {
                ("br", brotli_encode(body.as_bytes()))
            } else if accepted.iter().any(|c| c == "gzip") {
                ("gzip", gzip_encode(body.as_bytes()))
            } else {
                ("identity", body.into_bytes())
            };
            log_clone.lock().unwrap().push((cap, coding.to_string()));
            let mut head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                encoded.len()
            );
            if coding != "identity" {
                head.push_str(&format!("Content-Encoding: {}\r\n", coding));
            }
            head.push_str("\r\n");
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.write_all(&encoded).await;
            let _ = stream.flush().await;
        }
    });
    (base, log)
}

fn gzip_encode(bytes: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

fn brotli_encode(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    brotli::BrotliCompress(&mut &bytes[..], &mut out, &Default::default()).unwrap();
    out
}

/// A client with [`absmartly::ClientBuilder::accept_compressed`] enabled.
fn compressed_sdk(base: &str, retries: u32) -> Client {
    Client::builder()
        .endpoint(base)
        .api_key("k")
        .application("www")
        .environment("production")
        .retries(retries)
        .accept_compressed(true)
        .build()
        .unwrap()
}

fn named_experiment_body(name: &str) -> String {
    serde_json::json!({"experiments": [{
        "id": 1, "name": name, "unitType": "session_id", "iteration": 1,
        "fullOnVariant": 1, "trafficSplit": [0.0, 1.0], "split": [0.5, 0.5],
        "variants": [{"config": null}, {"config": null}]
    }]})
    .to_string()
}

/// With compression enabled, the context fetch and its refresh advertise
/// gzip and br, and the SDK decodes the br body the server then sends,
/// including the refreshed data (cross-SDK contextFetchCompression and
/// contextFetchBrotli).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn context_fetch_and_refresh_request_and_decode_gzip_and_br() {
    let (base, log) = start_negotiating_server(vec![
        named_experiment_body("exp_created"),
        named_experiment_body("exp_refreshed"),
    ])
    .await;
    let sdk = compressed_sdk(&base, 5);
    let mut context = sdk
        .create_context([("session_id", "u1")], None)
        .await
        .unwrap();
    assert!(context.is_ready() && !context.is_failed());
    assert_eq!(context.experiments().unwrap(), ["exp_created"]);
    tokio::task::block_in_place(|| context.refresh().unwrap());
    assert_eq!(context.experiments().unwrap(), ["exp_refreshed"]);

    let log = log.lock().unwrap();
    assert_eq!(log.len(), 2);
    for (request, served) in log.iter() {
        assert_eq!(request.method, "GET");
        let accept = request.header("Accept-Encoding").unwrap_or("");
        let codings: Vec<&str> = accept.split(',').map(str::trim).collect();
        assert!(codings.contains(&"gzip"), "Accept-Encoding: {:?}", accept);
        assert!(codings.contains(&"br"), "Accept-Encoding: {:?}", accept);
        assert_eq!(served, "br");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gzip_context_bodies_are_decoded() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        for name in ["exp_created", "exp_refreshed"] {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = read_full_request(&mut stream).await;
            assert_eq!(
                parse_request(&request).header("Accept-Encoding"),
                Some("gzip, br")
            );
            let encoded = gzip_encode(named_experiment_body(name).as_bytes());
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                encoded.len()
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            stream.write_all(&encoded).await.unwrap();
        }
    });
    let sdk = compressed_sdk(&base, 5);
    let mut context = sdk
        .create_context([("session_id", "u1")], None)
        .await
        .unwrap();
    assert_eq!(context.experiments().unwrap(), ["exp_created"]);
    tokio::task::block_in_place(|| context.refresh().unwrap());
    assert_eq!(context.experiments().unwrap(), ["exp_refreshed"]);
}

/// Without the flag nothing is negotiated or decoded, as in 0.3.0: the
/// negotiating server sends identity, and a gzip body it sends anyway fails
/// the context exactly as in 0.3.0.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_accept_compressed_nothing_is_negotiated_or_decoded() {
    let (base, log) = start_negotiating_server(vec![named_experiment_body("exp_plain")]).await;
    let sdk = Client::new(&base, "k", "www", "production").unwrap();
    let mut context = sdk
        .create_context([("session_id", "u1")], None)
        .await
        .unwrap();
    tokio::task::block_in_place(|| context.refresh().unwrap());
    assert_eq!(context.experiments().unwrap(), ["exp_plain"]);
    for (request, served) in log.lock().unwrap().iter() {
        assert_eq!(request.header("Accept-Encoding"), None);
        assert_eq!(served, "identity");
    }

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        read_full_request(&mut stream).await;
        let encoded = gzip_encode(named_experiment_body("exp_gzip").as_bytes());
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            encoded.len()
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(&encoded).await.unwrap();
    });
    let sdk = Client::builder()
        .endpoint(&base)
        .api_key("k")
        .application("www")
        .environment("production")
        .retries(0)
        .build()
        .unwrap();
    let error = sdk
        .create_context([("session_id", "u1")], None)
        .await
        .err()
        .expect("an unrequested gzip body is not decoded");
    assert!(
        matches!(error, absmartly::Error::HttpError(ref e) if e.is_decode()),
        "{:?}",
        error
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn context_bodies_without_content_encoding_still_load() {
    for compressed in [false, true] {
        let (base, log) = start_mock_server_with_body(named_experiment_body("exp_plain")).await;
        let sdk = Client::builder()
            .endpoint(&base)
            .api_key("k")
            .application("www")
            .environment("production")
            .accept_compressed(compressed)
            .build()
            .unwrap();
        let mut context = sdk
            .create_context([("session_id", "u1")], None)
            .await
            .unwrap();
        assert_eq!(context.experiments().unwrap(), ["exp_plain"]);
        tokio::task::block_in_place(|| context.refresh().unwrap());
        assert_eq!(context.experiments().unwrap(), ["exp_plain"]);
        assert_eq!(log.lock().unwrap().len(), 2);
    }
}

/// A body that cannot be decoded as its Content-Encoding says fails the
/// context with the same `HttpError` an undecodable body gave in 0.3.0.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn undecodable_context_body_fails_with_http_error() {
    for (compressed, coding, body) in [
        (false, "gzip", b"not gzip".to_vec()),
        (true, "gzip", b"not gzip".to_vec()),
        (true, "deflate", b"not deflate".to_vec()),
        (true, "zstd", b"not zstd".to_vec()),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            read_full_request(&mut stream).await;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Encoding: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                coding,
                body.len()
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            stream.write_all(&body).await.unwrap();
        });
        let sdk = Client::builder()
            .endpoint(&base)
            .api_key("k")
            .application("www")
            .environment("production")
            .retries(0)
            .accept_compressed(compressed)
            .build()
            .unwrap();
        let error = sdk
            .create_context([("session_id", "u1")], None)
            .await
            .err()
            .expect("an undecodable body fails the context");
        assert!(
            matches!(error, absmartly::Error::HttpError(ref e) if e.is_decode()),
            "{}: {:?}",
            coding,
            error
        );
        assert!(
            error
                .to_string()
                .starts_with("HTTP request failed: error decoding response body"),
            "{}: {}",
            coding,
            error
        );
    }
}

/// A plain JSON body under an unsupported or wrong label loads without the
/// flag, as in 0.3.0 (reqwest ignores the label), and is rejected with it:
/// the SDK decodes only what the label says.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plain_body_under_a_wrong_label_loads_only_without_the_flag() {
    for compressed in [false, true] {
        for coding in ["unknown", "br", "gzip"] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                read_full_request(&mut stream).await;
                let body = named_experiment_body("exp_plain");
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Encoding: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    coding,
                    body.len(),
                    body
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            });
            let sdk = Client::builder()
                .endpoint(&base)
                .api_key("k")
                .application("www")
                .environment("production")
                .retries(0)
                .accept_compressed(compressed)
                .build()
                .unwrap();
            let result = sdk.create_context([("session_id", "u1")], None).await;
            if compressed {
                let error = result.err().expect("a wrong label is rejected");
                assert!(
                    matches!(error, absmartly::Error::HttpError(ref e) if e.is_decode()),
                    "{}: {:?}",
                    coding,
                    error
                );
                let source = std::error::Error::source(&error)
                    .and_then(std::error::Error::source)
                    .map(ToString::to_string)
                    .unwrap_or_default();
                assert!(
                    source.contains("Content-Encoding"),
                    "{}: {}",
                    coding,
                    source
                );
            } else {
                let context = result.unwrap();
                assert_eq!(context.experiments().unwrap(), ["exp_plain"], "{}", coding);
            }
        }
    }
}

/// With the flag, a compressed context may decode to 64 MiB; one byte more
/// fails, on create and on refresh.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compressed_context_over_64_mib_fails() {
    const LIMIT: usize = 64 * 1024 * 1024;
    let mut exact = named_experiment_body("exp_large").into_bytes();
    exact.resize(LIMIT, b' ');
    let mut over = exact.clone();
    over.push(b' ');
    let (exact, over) = (gzip_encode(&exact), gzip_encode(&over));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        for body in [&exact, &over, &over] {
            let (mut stream, _) = listener.accept().await.unwrap();
            read_full_request(&mut stream).await;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            stream.write_all(body).await.unwrap();
        }
    });
    let sdk = Client::builder()
        .endpoint(&base)
        .api_key("k")
        .application("www")
        .environment("production")
        .retries(0)
        .timeout(60_000)
        .accept_compressed(true)
        .build()
        .unwrap();
    let mut context = sdk
        .create_context([("session_id", "u1")], None)
        .await
        .unwrap();
    assert_eq!(context.experiments().unwrap(), ["exp_large"]);
    let refreshed = tokio::task::block_in_place(|| context.refresh()).unwrap_err();
    assert!(
        refreshed
            .starts_with("Refresh fetch failed: HTTP request failed: error decoding response body"),
        "{}",
        refreshed
    );
    // The context keeps its data.
    assert_eq!(context.experiments().unwrap(), ["exp_large"]);
    let error = sdk
        .create_context([("session_id", "u1")], None)
        .await
        .err()
        .expect("over 64 MiB fails");
    assert!(
        matches!(error, absmartly::Error::HttpError(ref e) if e.is_decode()),
        "{:?}",
        error
    );
}

/// Content-Encoding split over two header lines is one list, undone from
/// the last coding back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn content_encoding_over_several_header_lines_is_decoded() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        read_full_request(&mut stream).await;
        let encoded = gzip_encode(&brotli_encode(
            named_experiment_body("exp_stacked").as_bytes(),
        ));
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Encoding: br\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            encoded.len()
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(&encoded).await.unwrap();
    });
    let sdk = compressed_sdk(&base, 5);
    let context = sdk
        .create_context([("session_id", "u1")], None)
        .await
        .unwrap();
    assert_eq!(context.experiments().unwrap(), ["exp_stacked"]);
}

/// The SDK decoder accepts both members of a gzip response.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_member_gzip_context_body_is_decoded() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        read_full_request(&mut stream).await;
        let body = named_experiment_body("exp_members");
        let (first, second) = body.as_bytes().split_at(body.len() / 2);
        let (first, second) = (gzip_encode(first), gzip_encode(second));
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            first.len() + second.len()
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(&first).await.unwrap();
        stream.write_all(&second).await.unwrap();
    });
    let sdk = compressed_sdk(&base, 5);
    let context = sdk
        .create_context([("session_id", "u1")], None)
        .await
        .unwrap();
    assert_eq!(context.experiments().unwrap(), ["exp_members"]);
}

/// A br stream followed by extra bytes is not a valid body: the SDK does not
/// use the decoded prefix, and parses the raw bytes, which are not JSON.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn br_context_body_with_trailing_bytes_fails_with_http_error() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        read_full_request(&mut stream).await;
        let mut body = brotli_encode(br#"{"experiments":[]}"#);
        body.extend_from_slice(b"extra");
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Encoding: br\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(&body).await.unwrap();
    });
    let sdk = compressed_sdk(&base, 0);
    let error = sdk
        .create_context([("session_id", "u1")], None)
        .await
        .err()
        .expect("a br body with trailing bytes fails the context");
    assert!(
        matches!(error, absmartly::Error::HttpError(ref e) if e.is_decode()),
        "{:?}",
        error
    );
}

#[tokio::test]
async fn create_context_or_failed_uses_negotiated_brotli() {
    let (base, log) = start_negotiating_server(vec![named_experiment_body("exp_br")]).await;
    let sdk = compressed_sdk(&base, 5);
    let context = sdk
        .create_context_or_failed([("session_id", "u1")], None)
        .await;
    assert!(context.is_ready() && !context.is_failed());
    assert_eq!(context.experiments().unwrap(), ["exp_br"]);
    assert_eq!(log.lock().unwrap()[0].1, "br");
}

#[tokio::test]
async fn plain_context_fetch_does_not_copy_the_body() {
    for (compressed, encoding) in [
        (false, ""),
        (false, "Content-Encoding: identity\r\n"),
        (true, ""),
        (true, "Content-Encoding: identity\r\n"),
    ] {
        // Prebuild the fixture. The server task does not allocate a body-sized buffer.
        let size = 1024 * 1024;
        let mut body = named_experiment_body("exp_plain").into_bytes();
        body.resize(size, b' ');
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            read_full_request(&mut stream).await;
            let head = format!(
                "HTTP/1.1 200 OK\r\n{encoding}Content-Length: {size}\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            stream.write_all(&body).await.unwrap();
        });
        let sdk = Client::builder()
            .endpoint(&base)
            .api_key("k")
            .application("www")
            .environment("production")
            .accept_compressed(compressed)
            .build()
            .unwrap();
        BODY_ALLOCATIONS.with(|count| count.set((size, 0)));
        let result = sdk.create_context([("session_id", "u1")], None).await;
        let (_, allocations) = BODY_ALLOCATIONS.with(|count| count.replace((usize::MAX, 0)));
        server.abort();
        let _ = server.await;
        assert_eq!(result.unwrap().experiments().unwrap(), ["exp_plain"]);
        assert_eq!(
            allocations, 1,
            "extra body allocation with {encoding:?}, compressed {compressed}"
        );
    }
}
