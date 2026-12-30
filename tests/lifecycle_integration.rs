//! Hermetic HTTP tests for the context lifecycle through the SDK's real
//! `create_context*` and `DefaultContextPublisher` paths:
//!   - `ready` is emitted after a successful fetch, `error` after a failed one
//!   - `Context::publish()` reports a failed PUT and keeps events pending
//!   - a later publish retries the same events

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use absmartly::{Client, ContextOptions};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const CONTEXT_BODY: &str = r#"{"experiments":[{"id":1,"name":"exp_test","unitType":"session_id","iteration":1,"fullOnVariant":1,"trafficSplit":[0.0,1.0],"split":[0.5,0.5],"variants":[{"config":null},{"config":null}],"variables":{}}]}"#;

#[derive(Debug, Clone)]
struct Request {
    method: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Status codes served, in order, for GET and PUT requests. When a queue is
/// empty the server answers 200.
#[derive(Default)]
struct Plan {
    get: VecDeque<u16>,
    put: VecDeque<u16>,
    put_status: Option<PutStatus>,
}

type PutStatus = Box<dyn Fn(&Request) -> u16 + Send>;

struct Server {
    base: String,
    requests: Arc<Mutex<Vec<Request>>>,
}

impl Server {
    fn puts(&self) -> Vec<Request> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.method == "PUT")
            .cloned()
            .collect()
    }
}

async fn read_request(stream: &mut tokio::net::TcpStream) -> Request {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        let n = stream.read(&mut tmp).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        let text = String::from_utf8_lossy(&buf);
        if let Some(end) = text.find("\r\n\r\n") {
            let length = text[..end]
                .split("\r\n")
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            let received = buf.len();
            if received < end + 4 + length {
                buf.resize(end + 4 + length, 0);
                stream.read_exact(&mut buf[received..]).await.unwrap();
            }
            break;
        }
    }

    let text = String::from_utf8_lossy(&buf).to_string();
    let end = text.find("\r\n\r\n").unwrap_or(text.len());
    let (head, body) = text.split_at(end);
    let mut lines = head.split("\r\n");
    let method = lines
        .next()
        .and_then(|l| l.split_whitespace().next())
        .unwrap_or_default()
        .to_string();
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    Request {
        method,
        headers,
        body: body.trim_start_matches("\r\n\r\n").to_string(),
    }
}

async fn start_server(plan: Plan) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let plan = Arc::new(Mutex::new(plan));

    let log = requests.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                continue;
            };
            let log = log.clone();
            let plan = plan.clone();
            tokio::spawn(async move {
                let request = read_request(&mut stream).await;
                let status = {
                    let mut plan = plan.lock().unwrap();
                    if request.method == "PUT" {
                        match &plan.put_status {
                            Some(status) => status(&request),
                            None => plan.put.pop_front().unwrap_or(200),
                        }
                    } else {
                        plan.get.pop_front().unwrap_or(200)
                    }
                };
                let body = if request.method == "GET" && status == 200 {
                    CONTEXT_BODY
                } else {
                    "{}"
                };
                log.lock().unwrap().push(request);
                let response = format!(
                    "HTTP/1.1 {} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    status,
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.flush().await;
            });
        }
    });

    Server { base, requests }
}

fn sdk(base: &str) -> Client {
    Client::builder()
        .endpoint(base)
        .api_key("test-api-key")
        .application("www")
        .environment("production")
        .agent("my-app/1.0")
        .retries(0)
        .build()
        .unwrap()
}

fn retrying_sdk(base: &str, retries: u32, timeout_ms: u64) -> Client {
    Client::builder()
        .endpoint(base)
        .api_key("test-api-key")
        .application("www")
        .environment("production")
        .agent("my-app/1.0")
        .retries(retries)
        .timeout(timeout_ms)
        .build()
        .unwrap()
}

impl Server {
    fn gets(&self) -> Vec<Request> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.method == "GET")
            .cloned()
            .collect()
    }
}

fn assert_js_headers(request: &Request) {
    assert_eq!(request.header("X-API-Key"), Some("test-api-key"));
    assert_eq!(request.header("X-Application"), Some("www"));
    assert_eq!(request.header("X-Environment"), Some("production"));
    assert_eq!(request.header("X-Application-Version"), Some("0"));
    assert_eq!(request.header("X-Agent"), Some(absmartly::SDK_AGENT));
    assert_eq!(request.header("User-Agent"), Some("my-app/1.0"));
    assert_eq!(request.header("Content-Type"), Some("application/json"));
}

type Events = Arc<Mutex<Vec<(String, Option<Value>)>>>;

fn logging_options() -> (ContextOptions, Events) {
    let events: Events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let options = ContextOptions {
        event_logger: Some(Arc::new(move |_ctx, name, data| {
            sink.lock().unwrap().push((name.to_string(), data));
        })),
        ..Default::default()
    };
    (options, events)
}

fn names(events: &Events) -> Vec<String> {
    events
        .lock()
        .unwrap()
        .iter()
        .map(|(n, _)| n.clone())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_context_emits_ready_with_fetched_data() {
    let server = start_server(Plan::default()).await;
    let (options, events) = logging_options();

    let context = sdk(&server.base)
        .create_context([("session_id", "user-1")], Some(options))
        .await
        .unwrap();

    assert!(context.is_ready());
    let events = events.lock().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, "ready");
    let data = events[0]
        .1
        .as_ref()
        .expect("ready carries the fetched data");
    assert_eq!(data["experiments"][0]["name"], "exp_test");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_context_or_failed_returns_failed_context_with_error_event() {
    let server = start_server(Plan {
        get: VecDeque::from([404]),
        ..Default::default()
    })
    .await;
    let (options, events) = logging_options();

    let context = sdk(&server.base)
        .create_context_or_failed([("session_id", "user-1")], Some(options))
        .await;

    assert!(context.is_failed());
    assert!(context.is_ready());
    let ready_error = context.ready_error().expect("ready_error is set");
    assert!(ready_error.contains("404"), "got: {}", ready_error);
    assert_eq!(
        context.get_unit("session_id"),
        Some(&serde_json::json!("user-1"))
    );

    let events = events.lock().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, "error");
    let message = events[0].1.as_ref().unwrap()["message"].as_str().unwrap();
    assert_eq!(message, ready_error);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_context_still_returns_err_on_failed_fetch() {
    let server = start_server(Plan {
        get: VecDeque::from([404]),
        ..Default::default()
    })
    .await;

    let result = sdk(&server.base)
        .create_context([("session_id", "user-1")], None)
        .await;

    assert!(result.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn context_publish_failure_keeps_events_and_retry_delivers_them() {
    let server = start_server(Plan {
        put: VecDeque::from([500]),
        ..Default::default()
    })
    .await;
    let (options, events) = logging_options();
    let mut context = sdk(&server.base)
        .create_context([("session_id", "user-1")], Some(options))
        .await
        .unwrap();
    context.treatment("exp_test").unwrap();
    context
        .track("payment", serde_json::json!({"value": 1}))
        .unwrap();
    assert_eq!(context.pending(), 2);
    events.lock().unwrap().clear();

    let error = context.publish().expect_err("a 500 must fail the publish");
    assert!(error.contains("500"), "got: {}", error);
    assert_eq!(context.pending(), 2);
    assert_eq!(names(&events), vec!["error"]);

    context.publish().expect("the retry succeeds");
    assert_eq!(context.pending(), 0);
    assert_eq!(names(&events), vec!["error", "publish"]);

    let puts = server.puts();
    assert_eq!(puts.len(), 2);
    let failed: Value = serde_json::from_str(&puts[0].body).unwrap();
    let retried: Value = serde_json::from_str(&puts[1].body).unwrap();
    // publishedAt is stamped per attempt; the events themselves must match.
    assert_eq!(failed["exposures"], retried["exposures"]);
    assert_eq!(failed["goals"], retried["goals"]);
    assert_eq!(retried["exposures"].as_array().map(Vec::len), Some(1));
    assert_eq!(retried["goals"].as_array().map(Vec::len), Some(1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn context_publish_sends_canonical_headers() {
    let server = start_server(Plan::default()).await;
    let mut context = sdk(&server.base)
        .create_context([("session_id", "user-1")], None)
        .await
        .unwrap();
    context.treatment("exp_test").unwrap();

    context.publish().unwrap();

    let puts = server.puts();
    assert_eq!(puts.len(), 1, "publish completes before returning");
    let put = &puts[0];
    assert_eq!(put.header("X-API-Key"), Some("test-api-key"));
    assert_eq!(put.header("X-Application"), Some("www"));
    assert_eq!(put.header("X-Environment"), Some("production"));
    assert_eq!(put.header("X-Application-Version"), Some("0"));
    assert_eq!(put.header("X-Agent"), Some(absmartly::SDK_AGENT));
    assert_eq!(put.header("Content-Type"), Some("application/json"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn finalize_publish_failure_leaves_context_open() {
    let server = start_server(Plan {
        put: VecDeque::from([503]),
        ..Default::default()
    })
    .await;
    let mut context = sdk(&server.base)
        .create_context([("session_id", "user-1")], None)
        .await
        .unwrap();
    context.treatment("exp_test").unwrap();

    assert!(context.finalize().is_err());
    assert!(!context.is_finalized());
    assert_eq!(context.pending(), 1);

    context.finalize().unwrap();
    assert!(context.is_finalized());
    assert_eq!(context.pending(), 0);
    assert_eq!(server.puts().len(), 2);
}

#[tokio::test(flavor = "current_thread")]
async fn current_thread_runtime_publish_reports_result_and_never_panics() {
    let server = start_server(Plan {
        put: [500].into(),
        ..Plan::default()
    })
    .await;
    let mut context = sdk(&server.base)
        .create_context([("session_id", "user-1")], None)
        .await
        .unwrap();
    context.treatment("exp_test").unwrap();

    // The test server shares this single-threaded runtime, so run the
    // synchronous calls on a blocking thread to let it answer.
    let (context, failed, retried, refreshed) = tokio::task::spawn_blocking(move || {
        let failed = context.publish();
        let retried = context.publish();
        let refreshed = context.refresh();
        (context, failed, retried, refreshed)
    })
    .await
    .unwrap();

    // A failed delivery is reported and the events stay pending for a retry.
    assert!(failed.is_err());
    assert!(retried.is_ok());
    assert_eq!(context.pending(), 0);
    assert!(refreshed.is_ok());
    assert_eq!(server.puts().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_unit_never_yields_a_ready_context() {
    let server = start_server(Plan::default()).await;
    let sdk = sdk(&server.base);

    let failed = sdk
        .create_context_or_failed([("session_id", "")], None)
        .await;
    assert!(failed.is_failed());
    assert!(failed.ready_error().is_some());
    // The unit is rejected before any context fetch.
    assert!(server.gets().is_empty());

    assert!(sdk
        .create_context([("session_id", "")], None)
        .await
        .is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refresh_rejects_non_success_response_and_keeps_data() {
    // First GET (create_context) succeeds, the refresh GET returns 500.
    let server = start_server(Plan {
        get: [200, 500].into(),
        ..Plan::default()
    })
    .await;
    let mut context = sdk(&server.base)
        .create_context([("session_id", "user-1")], None)
        .await
        .unwrap();
    let before = context.experiments().unwrap().len();
    assert!(before > 0);
    let result = tokio::task::spawn_blocking(move || {
        let r = context.refresh();
        (context, r)
    })
    .await
    .unwrap();
    assert!(result.1.is_err());
    assert_eq!(result.0.experiments().unwrap().len(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn context_fetch_and_refresh_send_js_headers() {
    let server = start_server(Plan::default()).await;
    let mut context = sdk(&server.base)
        .create_context([("session_id", "user-1")], None)
        .await
        .unwrap();
    let context = tokio::task::spawn_blocking(move || {
        context.refresh().unwrap();
        context
    })
    .await
    .unwrap();
    assert!(context.is_ready());

    let gets = server.gets();
    assert_eq!(gets.len(), 2, "create + refresh");
    for get in &gets {
        assert_js_headers(get);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn publish_retries_server_errors() {
    let server = start_server(Plan {
        put: [500, 503].into(),
        ..Plan::default()
    })
    .await;
    let mut context = retrying_sdk(&server.base, 2, 3000)
        .create_context([("session_id", "user-1")], None)
        .await
        .unwrap();
    context.treatment("exp_test").unwrap();

    let context = tokio::task::spawn_blocking(move || {
        context.publish().expect("the third attempt succeeds");
        context
    })
    .await
    .unwrap();

    assert_eq!(context.pending(), 0);
    let puts = server.puts();
    assert_eq!(puts.len(), 3);
    for put in &puts {
        assert_js_headers(put);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refresh_retries_server_errors() {
    let server = start_server(Plan {
        get: [200, 500].into(),
        ..Plan::default()
    })
    .await;
    let mut context = retrying_sdk(&server.base, 1, 3000)
        .create_context([("session_id", "user-1")], None)
        .await
        .unwrap();

    let result = tokio::task::spawn_blocking(move || context.refresh())
        .await
        .unwrap();

    assert!(result.is_ok(), "got: {:?}", result);
    assert_eq!(server.gets().len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_errors_are_not_retried() {
    let server = start_server(Plan {
        put: [400].into(),
        ..Plan::default()
    })
    .await;
    let mut context = retrying_sdk(&server.base, 5, 3000)
        .create_context([("session_id", "user-1")], None)
        .await
        .unwrap();
    context.treatment("exp_test").unwrap();

    let (context, result) = tokio::task::spawn_blocking(move || {
        let r = context.publish();
        (context, r)
    })
    .await
    .unwrap();

    assert!(result.is_err());
    assert_eq!(context.pending(), 1);
    assert_eq!(server.puts().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retries_stop_at_the_timeout_budget() {
    // Every GET fails. With 10 retries the backoff alone would wait 51s; the
    // 300ms timeout bounds the whole exchange instead.
    let server = start_server(Plan {
        get: [500; 20].into(),
        ..Plan::default()
    })
    .await;
    let started = std::time::Instant::now();
    let result = retrying_sdk(&server.base, 10, 300)
        .create_context([("session_id", "user-1")], None)
        .await;
    let elapsed = started.elapsed();

    assert!(result.is_err());
    assert!(
        elapsed < std::time::Duration::from_millis(1500),
        "took {:?}",
        elapsed
    );
    let attempts = server.gets().len();
    assert!((2..=6).contains(&attempts), "attempts: {}", attempts);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn zero_timeout_disables_deadline_for_publish_and_refresh() {
    let server = start_server(Plan::default()).await;
    let sdk = retrying_sdk(&server.base, 0, 0);
    let data = serde_json::from_str(CONTEXT_BODY).unwrap();
    let mut context = sdk.create_context_with([("session_id", "user-1")], data, None);
    context.track("goal", serde_json::json!({})).unwrap();
    assert!(context.pending() > 0);
    context
        .publish()
        .expect("zero timeout disables the deadline");
    assert_eq!(context.pending(), 0);
    assert_eq!(server.puts().len(), 1);
    context.refresh().expect("refresh has no deadline either");
    assert!(!context.is_failed());
    sdk.create_context([("session_id", "user-2")], None)
        .await
        .expect("async client also supports a disabled deadline");
}

async fn batch_context(statuses: &[u16]) -> (Server, absmartly::Context) {
    let server = start_server(Plan {
        put: statuses.iter().copied().collect(),
        ..Default::default()
    })
    .await;
    let context = retrying_sdk(&server.base, 0, 30_000)
        .create_context([("session_id", "user-1")], None)
        .await
        .unwrap();
    (server, context)
}

fn sent_names(server: &Server) -> Vec<Vec<String>> {
    server
        .puts()
        .iter()
        .map(|request| {
            let body: Value = serde_json::from_str(&request.body).unwrap();
            ["exposures", "goals"]
                .iter()
                .filter_map(|key| body[key].as_array())
                .flatten()
                .map(|event| event["name"].as_str().unwrap().to_string())
                .collect()
        })
        .collect()
}

const MIB: usize = 1024 * 1024;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batches_drain_after_authorization_recovers() {
    let (server, mut context) = batch_context(&[401, 401]).await;
    context.set_attribute("region", "東京").unwrap();
    for name in ["a", "b", "c"] {
        context
            .track(name, serde_json::json!({"value": "é".repeat(1_850_000)}))
            .unwrap();
        if name != "c" {
            assert!(context.publish().unwrap_err().contains("401"));
        }
    }
    assert_eq!(context.pending(), 3);
    context.publish().unwrap();
    let sizes: Vec<_> = server.puts().iter().map(|r| r.body.len()).collect();
    assert!(sizes.iter().all(|n| *n <= 9 * MIB), "{sizes:?}");
    assert_eq!(
        sent_names(&server),
        [vec!["a"], vec!["a", "b"], vec!["a", "b"], vec!["c"]]
    );
    assert_eq!(context.pending(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batches_account_for_units_and_restore_only_the_failed_suffix() {
    let (server, mut context) = batch_context(&[200, 401]).await;
    context.set_unit("user", "second").unwrap();
    context.treatment("exp_test").unwrap();
    for i in 0..4500 {
        context.track(&i.to_string(), Value::Null).unwrap();
    }
    assert!(context.publish().unwrap_err().contains("401"));
    assert_eq!(context.pending(), 1);
    context.track("new", Value::Null).unwrap();
    context.publish().unwrap();
    let sent = sent_names(&server);
    assert_eq!(sent[0].len(), 4500);
    assert_eq!(sent[0][0], "exp_test");
    assert_eq!(sent[1], ["4499"]);
    assert_eq!(sent[2], ["4499", "new"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batches_skip_a_rejected_singleton_and_retry_it_on_finalize() {
    let (server, mut context) = batch_context(&[413, 413, 200, 413, 200]).await;
    for name in ["a", "b", "c"] {
        context.track(name, Value::Null).unwrap();
    }
    assert!(context.finalize().unwrap_err().contains("413"));
    assert_eq!(context.pending(), 1);
    context.finalize().unwrap();
    assert_eq!(
        sent_names(&server),
        [
            vec!["a", "b", "c"],
            vec!["a", "b"],
            vec!["a"],
            vec!["b"],
            vec!["c"],
            vec!["b"]
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batches_stop_after_two_consecutive_remote_singleton_rejections() {
    let (server, mut context) = batch_context(&[413, 413, 413, 413, 200, 413, 413, 413]).await;
    for name in ["a", "b", "c", "d"] {
        context.track(name, Value::Null).unwrap();
    }
    assert!(context.publish().is_err());
    assert_eq!(server.puts().len(), 4);
    assert_eq!(context.pending(), 4);
    context.track("new", Value::Null).unwrap();
    assert!(context.publish().is_err());
    assert_eq!(sent_names(&server)[4], ["c", "d", "new"]);
    assert_eq!(context.pending(), 2);
    context.finalize().unwrap();
    assert_eq!(sent_names(&server)[8], ["a", "b"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batches_keep_oversized_events_and_send_a_large_singleton() {
    let (server, mut context) = batch_context(&[]).await;
    for (name, size) in [("too-large", 10 * MIB), ("large", 9 * MIB), ("small", 1)] {
        context
            .track(name, serde_json::json!({"value": "x".repeat(size)}))
            .unwrap();
    }
    assert!(context.publish().is_err());
    assert_eq!(sent_names(&server), [vec!["large"], vec!["small"]]);
    assert!((9 * MIB + 1..=10 * MIB).contains(&server.puts()[0].body.len()));
    assert_eq!(context.pending(), 1);
    assert!(context.publish().is_err());
    assert_eq!(server.puts().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batches_include_exact_wire_boundaries_and_shared_attributes() {
    let (server, mut context) = batch_context(&[]).await;
    context.set_attribute("region", "東京").unwrap();
    context.treatment("exp_test").unwrap();
    context.track("g", serde_json::json!({"p": ""})).unwrap();
    let mut sample = context.get_publish_params();
    let overhead = serde_json::to_vec(&sample).unwrap().len();
    sample.exposures = None;
    let single = serde_json::to_vec(&sample).unwrap().len();
    context.track("g", serde_json::json!({"p": ""})).unwrap();
    let pair = serde_json::to_vec(&context.get_publish_params())
        .unwrap()
        .len();
    let goal_size = pair - overhead;
    for size in [
        9 * MIB - pair - goal_size,
        10 * MIB - single,
        10 * MIB - single + 1,
    ] {
        context
            .track("g", serde_json::json!({"p": "x".repeat(size)}))
            .unwrap();
    }
    assert!(context.publish().is_err());
    let sizes: Vec<_> = server
        .puts()
        .iter()
        .map(|request| request.body.len())
        .collect();
    assert_eq!(sizes, [9 * MIB, 10 * MIB]);
    assert_eq!(context.pending(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batches_keep_custom_publishers_on_the_single_call_contract() {
    struct Custom(Arc<Mutex<Vec<usize>>>);
    impl absmartly::ContextPublisher for Custom {
        fn publish(&self, params: &absmartly::PublishParams) -> Result<(), String> {
            let mut counts = self.0.lock().unwrap();
            counts.push(params.goals.as_ref().unwrap().len());
            if counts.len() == 1 {
                return Err("HTTP error: 413".to_string());
            }
            Ok(())
        }
    }
    let (server, mut context) = batch_context(&[]).await;
    let counts = Arc::new(Mutex::new(Vec::new()));
    context.set_publisher(Box::new(Custom(counts.clone())));
    for _ in 0..9001 {
        context.track("g", Value::Null).unwrap();
    }
    assert!(context.publish().is_err());
    assert_eq!(context.pending(), 9001);
    context.publish().unwrap();
    assert_eq!(*counts.lock().unwrap(), [9001, 9001]);
    assert!(server.puts().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batches_report_when_metadata_alone_fills_the_request() {
    let (server, mut context) = batch_context(&[]).await;
    let mut envelope = context.get_publish_params();
    envelope.attributes = Some(vec![absmartly::Attribute {
        name: "shared".into(),
        value: Value::String(String::new()),
        set_at: envelope.published_at,
    }]);
    let padding = 10 * MIB - serde_json::to_vec(&envelope).unwrap().len();
    context
        .set_attribute("shared", "x".repeat(padding))
        .unwrap();
    context.track("g", Value::Null).unwrap();
    assert!(context.publish().unwrap_err().contains("metadata"));
    assert_eq!(context.pending(), 1);
    assert!(server.puts().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batches_bound_413_recovery_even_with_intermittent_success() {
    let mut cycle = vec![413; 11];
    cycle.push(200);
    let mut plan = cycle.repeat(2);
    plan.extend([413; 9]);
    let (server, mut context) = batch_context(&plan).await;
    for i in 0..1000 {
        context.track(&i.to_string(), Value::Null).unwrap();
    }
    assert!(context.publish().unwrap_err().contains("413"));
    assert_eq!(server.puts().len(), 33);
    assert_eq!(context.pending(), 998);
    context.publish().unwrap();
    let sent = sent_names(&server);
    assert_eq!(sent[33].len(), 996);
    assert_eq!(sent[33][0], "4");
    assert_eq!(sent[34], ["0", "2"]);
    assert_eq!(context.pending(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batches_allow_unlimited_success_without_413() {
    let (server, mut context) = batch_context(&[]).await;
    for i in 1..300 {
        context.set_unit(&i.to_string(), "user").unwrap();
    }
    for _ in 0..1000 {
        context.track("g", Value::Null).unwrap();
    }
    context.publish().unwrap();
    assert_eq!(server.puts().len(), 34);
    assert_eq!(context.pending(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batches_report_accepted_events_between_rejections() {
    let (server, mut context) = batch_context(&[413, 413, 413, 200, 413, 413, 200]).await;
    let (options, log) = logging_options();
    let logger = options.event_logger.unwrap();
    context.set_event_logger(Box::new(move |ctx, name, data| logger(ctx, name, data)));
    for name in ["bad1", "good1", "bad2", "good2"] {
        context.track(name, Value::Null).unwrap();
    }
    log.lock().unwrap().clear();
    assert!(context.publish().is_err());
    assert_eq!(context.pending(), 2);
    assert_eq!(sent_names(&server)[4], ["bad2", "good2"]);
    assert_eq!(names(&log), ["publish", "error"]);
    let events = log.lock().unwrap();
    let delivery = events[0].1.as_ref().unwrap();
    assert_eq!(delivery["goals"][0]["name"], "good1");
    assert_eq!(delivery["goals"][1]["name"], "good2");
    assert_eq!(delivery["goals"].as_array().unwrap().len(), 2);
    drop(events);
    context.publish().unwrap();
    assert_eq!(names(&log), ["publish", "error", "publish"]);
    let events = log.lock().unwrap();
    let retry = events[2].1.as_ref().unwrap();
    assert_eq!(retry["goals"][0]["name"], "bad1");
    assert_eq!(retry["goals"][1]["name"], "bad2");
    assert_eq!(retry["goals"].as_array().unwrap().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batches_preserve_deferred_events_on_interrupted_retry() {
    let mut plan = Vec::new();
    for count in [4, 4, 3, 2] {
        plan.extend(vec![413; count]);
        plan.push(200);
    }
    plan.extend([413, 413, 413, 413, 200, 200, 413, 413, 413]);
    let (server, mut context) = batch_context(&plan).await;
    for i in 1..=4 {
        context.track(&i.to_string(), Value::Null).unwrap();
        context.track("good", Value::Null).unwrap();
    }
    assert!(context.publish().is_err());
    assert_eq!(context.pending(), 4);
    assert!(context.publish().is_err());
    assert_eq!(context.pending(), 4);
    context.track("fresh", Value::Null).unwrap();
    assert!(context.publish().is_err());
    assert_eq!(sent_names(&server)[21], ["fresh"]);
    assert_eq!(sent_names(&server)[22], ["3", "4"]);
    assert_eq!(context.pending(), 2);
    context.publish().unwrap();
    assert_eq!(context.pending(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batches_resume_rejected_exposures_and_goals_independently() {
    let (server, mut context) = batch_context(&[413, 413, 413, 413, 200, 200, 401]).await;
    context.treatment("exp_test").unwrap();
    for name in ["bad", "one", "two"] {
        context.track(name, Value::Null).unwrap();
    }
    assert!(context.publish().is_err());
    assert_eq!(context.pending(), 4);
    assert!(context.publish().unwrap_err().contains("401"));
    assert_eq!(context.pending(), 1);
    context.publish().unwrap();
    let sent = sent_names(&server);
    assert_eq!(sent[4], ["one", "two"]);
    assert_eq!(sent[5], ["exp_test"]);
    assert_eq!(sent[6], ["bad"]);
    assert_eq!(sent[7], ["bad"]);
    assert_eq!(context.pending(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batches_include_the_exposure_array_when_just_over_target() {
    let (server, mut context) = batch_context(&[]).await;
    context.treatment("exp_test").unwrap();
    context.track("g", serde_json::json!({"p": ""})).unwrap();
    let mut sample = context.get_publish_params();
    let first = serde_json::to_vec(&sample).unwrap().len();
    let goals = sample.goals.as_mut().unwrap();
    goals.push(goals[0].clone());
    let overhead = serde_json::to_vec(&sample).unwrap().len();
    context
        .track(
            "g",
            serde_json::json!({"p": "x".repeat(9 * MIB + 1 - overhead)}),
        )
        .unwrap();
    context.publish().unwrap();
    let puts = server.puts();
    assert_eq!(puts.len(), 2);
    assert_eq!(puts[0].body.len(), first);
    assert!(puts[1].body.len() < 9 * MIB);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batches_resume_a_recovered_goal_past_rejected_exposures() {
    let (server, mut context) = batch_context(&[413, 413, 413, 413, 200, 413, 413, 413]).await;
    context.track("goal", Value::Null).unwrap();
    assert!(context.publish().is_err());
    context.treatment("first").unwrap();
    context.treatment("second").unwrap();
    assert!(context.publish().is_err());
    assert_eq!(context.pending(), 3);
    assert!(context.publish().is_err());
    assert_eq!(sent_names(&server)[4], ["goal"]);
    assert_eq!(context.pending(), 2);
    context.publish().unwrap();
    assert_eq!(context.pending(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batches_fresh_rejections_cannot_consume_every_retry() {
    let (server, mut context) = batch_context(&[
        413, 413, 413, 200, 413, 413, 200, 413, 413, 413, 413, 413, 413, 200, 413, 413,
    ])
    .await;
    context.track("recovered", Value::Null).unwrap();
    assert!(context.publish().is_err());
    for name in ["fresh1", "fresh2", "fresh3"] {
        context.track(name, Value::Null).unwrap();
        context.track("bad", Value::Null).unwrap();
        context.track("bad", Value::Null).unwrap();
        assert!(context.publish().is_err());
    }
    let sent = sent_names(&server);
    assert_eq!(sent[3], ["fresh1"]);
    assert_eq!(sent[6], ["recovered"]);
    assert_eq!(sent[13], ["fresh2"]);
    assert_eq!(context.pending(), 7);
    context.publish().unwrap();
    let sent = sent_names(&server);
    assert_eq!(sent[16], ["bad", "bad"]);
    assert_eq!(sent[17], ["bad", "bad"]);
    assert_eq!(sent[18], ["fresh3", "bad", "bad"]);
    assert_eq!(context.pending(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batches_growing_queue_cannot_starve_a_goal_that_recovers_later() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let mut pending = Vec::new();
    for exposures in [false, true] {
        for delay in 0..=3 {
            let recovered = Arc::new(AtomicBool::new(false));
            let ready = recovered.clone();
            let accepted = Arc::new(AtomicUsize::new(0));
            let deliveries = accepted.clone();
            let server = start_server(Plan {
                put_status: Some(Box::new(move |request| {
                    let body: Value = serde_json::from_str(&request.body).unwrap();
                    if ready.load(Ordering::SeqCst)
                        && body["goals"][0]["name"] == "old"
                        && body["goals"].as_array().unwrap().len() == 1
                        && body["exposures"].is_null()
                    {
                        deliveries.fetch_add(1, Ordering::SeqCst);
                        200
                    } else {
                        413
                    }
                })),
                ..Plan::default()
            })
            .await;
            let mut context = sdk(&server.base)
                .create_context([("session_id", "user-1")], None)
                .await
                .unwrap();
            context.track("old", Value::Null).unwrap();
            if delay > 0 {
                assert!(context.publish().is_err());
            }
            for round in 1..=10 {
                recovered.store(round > delay, Ordering::SeqCst);
                for i in 0..2 {
                    let name = format!("bad{}", 2 * round + i);
                    if exposures {
                        context.treatment(&name).unwrap();
                    } else {
                        context.track(&name, Value::Null).unwrap();
                    }
                }
                assert!(context.publish().is_err());
            }
            pending.push((context.pending(), accepted.load(Ordering::SeqCst)));
        }
    }
    assert_eq!(pending, [(20, 1); 8]);
}

async fn capped_collector(initial_rejections: usize) -> (Server, absmartly::Context) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let attempts = AtomicUsize::new(0);
    let server = start_server(Plan {
        put_status: Some(Box::new(move |request| {
            if attempts.fetch_add(1, Ordering::Relaxed) < initial_rejections
                || request.body.len() > 1000
            {
                413
            } else {
                200
            }
        })),
        ..Plan::default()
    })
    .await;
    let context = sdk(&server.base)
        .create_context([("session_id", "user-1")], None)
        .await
        .unwrap();
    (server, context)
}

fn accepted_names(server: &Server, initial_rejections: usize) -> Vec<String> {
    server
        .puts()
        .into_iter()
        .zip(sent_names(server))
        .skip(initial_rejections)
        .filter(|(request, _)| request.body.len() <= 1000)
        .flat_map(|(_, names)| names)
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batches_budget_preserves_the_older_retry_after_a_final_fresh_success() {
    let (server, mut context) = capped_collector(1).await;
    context.track("old", Value::Null).unwrap();
    assert!(context.publish().unwrap_err().contains("413"));
    let mut expected = Vec::new();
    for round in 0..4 {
        let start = server.puts().len();
        if round == 1 {
            expected.push("old".to_string());
        }
        for i in 0..28 {
            let name = (round * 28 + i).to_string();
            context
                .track(&name, serde_json::json!({"p": "x".repeat(500)}))
                .unwrap();
            expected.push(name);
        }
        assert!(context.publish().unwrap_err().contains("413"));
        assert_eq!(server.puts().len() - start, 33);
    }
    assert_eq!(sent_names(&server)[34], ["old"]);
    context.publish().unwrap();
    assert_eq!(accepted_names(&server, 1), expected);
    assert_eq!(context.pending(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batches_budget_rotates_fresh_queues_after_exposure_splits() {
    for initial_rejections in [0, 3] {
        let (server, mut context) = capped_collector(initial_rejections).await;
        let mut expected = Vec::new();
        if initial_rejections > 0 {
            context.treatment("old exposure").unwrap();
            context.track("old goal", Value::Null).unwrap();
            assert!(context.publish().unwrap_err().contains("413"));
            expected.extend(["old exposure".to_string(), "old goal".to_string()]);
        }
        context.track("goal", Value::Null).unwrap();
        expected.push("goal".to_string());
        for round in 0..4 {
            let start = server.puts().len();
            for i in 0..28 {
                let name = format!("{}{}", round * 28 + i, "x".repeat(600));
                context.treatment(&name).unwrap();
                expected.push(name);
            }
            assert!(context.publish().unwrap_err().contains("413"));
            assert!(server.puts().len() - start <= 33);
        }
        let delivered = accepted_names(&server, initial_rejections);
        assert!(delivered.iter().any(|name| name == "goal"));
        if initial_rejections > 0 {
            assert!(delivered.iter().any(|name| name == "old goal"));
            assert!(delivered.iter().any(|name| name == "old exposure"));
        }
        context.publish().unwrap();
        let mut accepted = accepted_names(&server, initial_rejections);
        accepted.sort();
        expected.sort();
        assert_eq!(accepted, expected);
        assert_eq!(context.pending(), 0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batches_budget_rotates_when_the_first_rejection_uses_the_last_attempt() {
    let server = start_server(Plan {
        put_status: Some(Box::new(|request| {
            let body: Value = serde_json::from_str(&request.body).unwrap();
            if body["exposures"].is_array() && body["goals"].is_array() {
                413
            } else {
                200
            }
        })),
        ..Plan::default()
    })
    .await;
    let mut context = sdk(&server.base)
        .create_context([("session_id", "user-1")], None)
        .await
        .unwrap();
    for i in 1..300 {
        context.set_unit(&i.to_string(), "user").unwrap();
    }
    context.track("goal", Value::Null).unwrap();
    for i in 0..961 {
        context.treatment(&i.to_string()).unwrap();
    }
    assert!(context.publish().unwrap_err().contains("413"));
    assert_eq!(server.puts().len(), 33);
    assert_eq!(context.pending(), 2);
    for i in 961..1921 {
        context.treatment(&i.to_string()).unwrap();
    }
    context.publish().unwrap();
    assert_eq!(sent_names(&server)[33], ["goal"]);
    assert_eq!(context.pending(), 0);
}
