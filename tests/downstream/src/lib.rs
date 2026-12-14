#[cfg(test)]
mod tests {
    use absmartly::{Client, ContextData, PublishParams};
    use std::io::Write;
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
    };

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

    #[tokio::test]
    async fn downstream_codecs_still_decode() {
        let json = b"{\"experiments\":[]}";
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), Default::default());
        gz.write_all(json).unwrap();
        let mut deflate = flate2::write::ZlibEncoder::new(Vec::new(), Default::default());
        deflate.write_all(json).unwrap();
        let mut br = Vec::new();
        brotli::BrotliCompress(&mut &json[..], &mut br, &Default::default()).unwrap();
        for (coding, bytes) in [
            ("gzip", gz.finish().unwrap()),
            ("deflate", deflate.finish().unwrap()),
            ("br", br),
        ] {
            let (url, request) = serve(coding, bytes).await;
            let client = Client::new(&url, "key", "app", "env").unwrap();
            assert!(client
                .create_context([("user", "1")], None)
                .await
                .unwrap()
                .is_ready());
            assert!(request
                .await
                .unwrap()
                .to_ascii_lowercase()
                .contains("accept-encoding: gzip, br\r\n"));
        }
    }

    #[tokio::test]
    async fn downstream_gzip_retains_reqwest_error() {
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
        let error = Client::new(&url, "key", "app", "env")
            .unwrap()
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
    async fn downstream_publish_keeps_reqwest_negotiation() {
        let (url, request) = serve("identity", Vec::new()).await;
        Client::new(&url, "key", "app", "env")
            .unwrap()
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
        let request = request.await.unwrap().to_ascii_lowercase();
        let mut codings: Vec<_> = request
            .lines()
            .find_map(|line| line.strip_prefix("accept-encoding:"))
            .unwrap()
            .split(',')
            .map(str::trim)
            .collect();
        codings.sort_unstable();
        assert_eq!(codings, ["br", "deflate", "gzip"]);
    }
}
