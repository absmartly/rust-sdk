//! The SDK as a dependency of an application that enables reqwest's own
//! gzip, Brotli and deflate decoding. Cargo unifies those features into the
//! SDK's reqwest, so this crate checks what such an application sees: with
//! compression off (the default) everything is reqwest's, exactly as in
//! 0.3.0; with `accept_compressed(true)` the SDK negotiates and decodes the
//! context itself, and the publish is left to reqwest.

#[cfg(test)]
mod tests {
    use absmartly::{Client, ContextData, PublishParams};
    use std::io::Write;
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
    };

    const JSON: &[u8] = b"{\"experiments\":[]}";

    async fn serve(
        coding: &'static str,
        body: Vec<u8>,
    ) -> (String, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut request = String::new();
            loop {
                let before = request.len();
                assert_ne!(reader.read_line(&mut request).await.unwrap(), 0);
                if &request[before..] == "\r\n" {
                    break;
                }
            }
            let head = format!("HTTP/1.1 200 OK\r\nContent-Encoding: {coding}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            stream.write_all(head.as_bytes()).await.unwrap();
            stream.write_all(&body).await.unwrap();
            request
        });
        (url, task)
    }

    fn sdk(url: &str, compressed: bool) -> Client {
        Client::builder()
            .endpoint(url)
            .api_key("key")
            .application("app")
            .environment("env")
            .retries(0)
            .accept_compressed(compressed)
            .build()
            .unwrap()
    }

    /// The Accept-Encoding codings of a captured request, sorted.
    fn offered(request: &str) -> Vec<String> {
        let mut codings: Vec<String> = request
            .to_ascii_lowercase()
            .lines()
            .find_map(|line| line.strip_prefix("accept-encoding:").map(str::to_owned))
            .map(|value| value.split(',').map(|c| c.trim().to_owned()).collect())
            .unwrap_or_default();
        codings.sort_unstable();
        codings
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(bytes).unwrap();
        gz.finish().unwrap()
    }

    fn encoded(coding: &str) -> Vec<u8> {
        match coding {
            "gzip" => gzip(JSON),
            "deflate" => {
                let mut z = flate2::write::ZlibEncoder::new(Vec::new(), Default::default());
                z.write_all(JSON).unwrap();
                z.finish().unwrap()
            }
            "br" => {
                let mut out = Vec::new();
                brotli::BrotliCompress(&mut &JSON[..], &mut out, &Default::default()).unwrap();
                out
            }
            _ => unreachable!(),
        }
    }

    /// Off: reqwest negotiates and decodes every enabled coding, as in 0.3.0.
    #[tokio::test]
    async fn off_leaves_negotiation_and_decoding_to_reqwest() {
        for coding in ["gzip", "deflate", "br"] {
            let (url, request) = serve(coding, encoded(coding)).await;
            let context = sdk(&url, false)
                .create_context([("user", "1")], None)
                .await
                .unwrap();
            assert!(context.is_ready(), "{coding}");
            assert_eq!(offered(&request.await.unwrap()), ["br", "deflate", "gzip"]);
        }
    }

    /// Off: the refresh fetch is also left to reqwest, as in 0.3.0.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn off_refresh_leaves_negotiation_and_decoding_to_reqwest() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut request = String::new();
                loop {
                    let before = request.len();
                    assert_ne!(reader.read_line(&mut request).await.unwrap(), 0);
                    if &request[before..] == "\r\n" {
                        break;
                    }
                }
                let body = gzip(JSON);
                let head = format!("HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                stream.write_all(head.as_bytes()).await.unwrap();
                stream.write_all(&body).await.unwrap();
                requests.push(request);
            }
            requests
        });
        let mut context = sdk(&url, false)
            .create_context([("user", "1")], None)
            .await
            .unwrap();
        tokio::task::block_in_place(|| context.refresh()).unwrap();
        for request in server.await.unwrap() {
            assert_eq!(offered(&request), ["br", "deflate", "gzip"]);
        }
    }

    /// Off: a malformed gzip body fails with reqwest's own error and cause.
    #[tokio::test]
    async fn off_keeps_reqwests_gzip_error() {
        let (url, request) = serve("gzip", b"not gzip".to_vec()).await;
        let expected = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(3))
            .build()
            .unwrap()
            .get(&url)
            .send()
            .await
            .unwrap()
            .json::<ContextData>()
            .await
            .unwrap_err();
        request.await.unwrap();
        let (url, request) = serve("gzip", b"not gzip".to_vec()).await;
        let error = sdk(&url, false)
            .create_context([("user", "1")], None)
            .await
            .err()
            .unwrap();
        let absmartly::Error::HttpError(actual) = error else {
            panic!("{error:?}")
        };
        assert_eq!(actual.to_string(), expected.to_string());
        assert_eq!(
            std::error::Error::source(&actual).unwrap().to_string(),
            std::error::Error::source(&expected).unwrap().to_string()
        );
        request.await.unwrap();
    }

    #[tokio::test]
    async fn on_owns_the_context_fetch() {
        for coding in ["gzip", "br"] {
            let (url, request) = serve(coding, encoded(coding)).await;
            let context = sdk(&url, true)
                .create_context([("user", "1")], None)
                .await
                .unwrap();
            assert!(context.is_ready(), "{coding}");
            assert_eq!(offered(&request.await.unwrap()), ["br", "gzip"]);
        }
        let (url, request) = serve("deflate", encoded("deflate")).await;
        let error = sdk(&url, true)
            .create_context([("user", "1")], None)
            .await
            .err()
            .expect("deflate is not decoded with the flag");
        assert!(
            matches!(error, absmartly::Error::HttpError(ref e) if e.is_decode()),
            "{error:?}"
        );
        request.await.unwrap();
    }

    /// On: reqwest's own gzip and Brotli decoding stays off for the context
    /// fetch, so a body labelled with either but not compressed reaches the
    /// SDK's strict decoder and is rejected there (reqwest would otherwise
    /// decode it first, skipping the SDK's validation and 64 MiB cap).
    #[tokio::test]
    async fn on_turns_off_reqwests_gzip_and_brotli() {
        for coding in ["gzip", "br"] {
            let (url, request) = serve(coding, b"not compressed".to_vec()).await;
            let error = sdk(&url, true)
                .create_context([("user", "1")], None)
                .await
                .err()
                .expect("a mislabelled body is rejected");
            let mut chain = String::new();
            let mut source: Option<&dyn std::error::Error> = Some(&error);
            while let Some(err) = source {
                chain.push_str(&err.to_string());
                chain.push('\n');
                source = err.source();
            }
            assert!(chain.contains("Content-Encoding"), "{coding}: {chain}");
            request.await.unwrap();
        }
    }

    /// On: the refresh fetch also decodes in the SDK, with reqwest's gzip
    /// decoding off, so a refreshed context over 64 MiB fails the refresh
    /// (reqwest would decode it without a cap) and the context keeps its data.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn on_refresh_applies_the_64_mib_cap() {
        let mut large = br#"{"experiments":[{"id":1,"name":"large","unitType":"user","iteration":1,"split":[0.5,0.5],"trafficSplit":[0,1],"variants":[{},{}]}]}"#.to_vec();
        large.resize(64 * 1024 * 1024 + 1, b' ');
        let bodies = [gzip(JSON), gzip(&large)];
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for body in bodies {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut line = String::new();
                loop {
                    line.clear();
                    assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                }
                let head = format!("HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                stream.write_all(head.as_bytes()).await.unwrap();
                stream.write_all(&body).await.unwrap();
            }
        });
        let client = Client::builder()
            .endpoint(&url)
            .api_key("key")
            .application("app")
            .environment("env")
            .retries(0)
            .timeout(60_000)
            .accept_compressed(true)
            .build()
            .unwrap();
        let mut context = client.create_context([("user", "1")], None).await.unwrap();
        assert!(context.experiments().unwrap().is_empty());
        let refreshed = tokio::task::block_in_place(|| context.refresh());
        assert!(
            refreshed.is_err(),
            "a refreshed context over 64 MiB must fail"
        );
        assert!(context.experiments().unwrap().is_empty());
        server.await.unwrap();
    }

    /// Records every log line with its level, for the decode-failure test.
    struct Captured;
    static LINES: std::sync::Mutex<Vec<(log::Level, String)>> = std::sync::Mutex::new(Vec::new());

    impl log::Log for Captured {
        fn enabled(&self, _: &log::Metadata) -> bool {
            true
        }
        fn log(&self, record: &log::Record) {
            // Poison-safe, so one failed assertion does not fail every test
            // that logs afterwards.
            LINES
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((record.level(), record.args().to_string()));
        }
        fn flush(&self) {}
    }

    #[tokio::test]
    async fn on_logs_a_rejected_coding() {
        static LOGGER: Captured = Captured;
        let _ = log::set_logger(&LOGGER);
        log::set_max_level(log::LevelFilter::Trace);
        let (url, request) = serve("zstd", b"not zstd".to_vec()).await;
        assert!(sdk(&url, true)
            .create_context([("user", "1")], None)
            .await
            .is_err());
        request.await.unwrap();
        let lines = LINES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let rejected: Vec<_> = lines
            .iter()
            .filter(|(_, line)| {
                line.contains("Content-Encoding \"zstd\"")
                    && line.contains("unsupported Content-Encoding")
            })
            .collect();
        assert_eq!(rejected.len(), 1, "{lines:?}");
        assert_eq!(rejected[0].0, log::Level::Warn, "{lines:?}");
    }

    /// Both states: the publish PUT keeps reqwest's own negotiation.
    #[tokio::test]
    async fn publish_keeps_reqwests_negotiation() {
        for compressed in [false, true] {
            let (url, request) = serve("identity", Vec::new()).await;
            sdk(&url, compressed)
                .publish(&PublishParams {
                    published_at: 0,
                    units: Vec::new(),
                    hashed: false,
                    exposures: None,
                    goals: None,
                    attributes: None,
                })
                .await
                .unwrap();
            assert_eq!(
                offered(&request.await.unwrap()),
                ["br", "deflate", "gzip"],
                "compressed {compressed}"
            );
        }
    }
}
