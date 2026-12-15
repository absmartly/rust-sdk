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

    fn encoded(coding: &str) -> Vec<u8> {
        match coding {
            "gzip" => {
                let mut gz = flate2::write::GzEncoder::new(Vec::new(), Default::default());
                gz.write_all(JSON).unwrap();
                gz.finish().unwrap()
            }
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

    /// On: the context GET asks for gzip and br only, and the SDK decodes
    /// them; reqwest's deflate decoding is off for that request.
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
