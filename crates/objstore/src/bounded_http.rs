use std::pin::Pin;
use std::task::{Context, Poll};

use hyper::body::{Body, Frame, SizeHint};
use object_store::ClientOptions;
use object_store::client::{
    HttpClient, HttpConnector, HttpError, HttpErrorKind, HttpRequest, HttpResponse,
    HttpResponseBody, HttpService, ReqwestConnector,
};

/// Restricts ListObjectsV2 bodies while preserving the normal reqwest client,
/// TLS configuration, signing, and all non-list response streams.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ListResponseConnector {
    limit: usize,
}

impl ListResponseConnector {
    pub(crate) fn new(limit: usize) -> Self {
        Self { limit }
    }
}

impl HttpConnector for ListResponseConnector {
    fn connect(&self, options: &ClientOptions) -> object_store::Result<HttpClient> {
        let inner = ReqwestConnector::default().connect(options)?;
        Ok(HttpClient::new(ListResponseService {
            inner,
            limit: self.limit,
        }))
    }
}

#[derive(Debug, Clone)]
struct ListResponseService {
    inner: HttpClient,
    limit: usize,
}

#[async_trait::async_trait]
impl HttpService for ListResponseService {
    async fn call(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let is_list = request.method() == "GET"
            && request
                .uri()
                .query()
                .is_some_and(|query| query.split('&').any(|parameter| parameter == "list-type=2"));
        let response = self.inner.execute(request).await?;
        if !is_list {
            return Ok(response);
        }

        validate_content_length(response.headers(), self.limit)?;
        let (parts, body) = response.into_parts();
        let body = HttpResponseBody::new(LimitedBody::new(body, self.limit));
        Ok(HttpResponse::from_parts(parts, body))
    }
}

fn validate_content_length(headers: &http::HeaderMap, limit: usize) -> Result<(), HttpError> {
    let mut lengths = headers.get_all("content-length").iter();
    let Some(first) = lengths.next() else {
        return Ok(());
    };
    let first = parse_content_length(first, limit)?;
    for value in lengths {
        if parse_content_length(value, limit)? != first {
            return Err(limit_error(ListResponseLimitError::ConflictingLength));
        }
    }
    Ok(())
}

fn parse_content_length(value: &http::HeaderValue, limit: usize) -> Result<usize, HttpError> {
    let value = value
        .to_str()
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| limit_error(ListResponseLimitError::InvalidLength))?;
    if value > limit {
        return Err(limit_error(ListResponseLimitError::TooLarge { limit }));
    }
    Ok(value)
}

#[derive(Debug)]
struct LimitedBody {
    inner: Pin<Box<HttpResponseBody>>,
    remaining: usize,
    limit: usize,
}

impl LimitedBody {
    fn new(inner: HttpResponseBody, limit: usize) -> Self {
        Self {
            inner: Box::pin(inner),
            remaining: limit,
            limit,
        }
    }
}

impl Body for LimitedBody {
    type Data = bytes::Bytes;
    type Error = HttpError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        match self.inner.as_mut().poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    if data.len() > self.remaining {
                        return Poll::Ready(Some(Err(limit_error(
                            ListResponseLimitError::TooLarge { limit: self.limit },
                        ))));
                    }
                    self.remaining -= data.len();
                }
                Poll::Ready(Some(Ok(frame)))
            }
            other => other,
        }
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        let inner = self.inner.size_hint();
        let remaining = self.remaining as u64;
        let mut hint = SizeHint::new();
        hint.set_lower(inner.lower().min(remaining));
        hint.set_upper(inner.upper().unwrap_or(remaining).min(remaining));
        hint
    }
}

#[derive(Debug, thiserror::Error)]
enum ListResponseLimitError {
    #[error("ListObjectsV2 response exceeds the {limit}-byte body limit")]
    TooLarge { limit: usize },
    #[error("ListObjectsV2 response has an invalid Content-Length")]
    InvalidLength,
    #[error("ListObjectsV2 response has conflicting Content-Length values")]
    ConflictingLength,
}

fn limit_error(error: ListResponseLimitError) -> HttpError {
    HttpError::new(HttpErrorKind::Decode, error)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use bytes::Bytes;
    use hyper::body::Body;
    use object_store::client::HttpResponseBody;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::LimitedBody;
    use crate::{PageStore, s3_client_with_list_policy};

    enum TestResponse {
        Fixed {
            declared: usize,
            body: Vec<u8>,
            encoding: Option<&'static str>,
        },
        Chunked(Vec<Vec<u8>>),
        Eof(Vec<u8>),
        Slow {
            declared: usize,
            first: Vec<u8>,
            rest: Vec<u8>,
            delay: Duration,
        },
    }

    async fn serve_once(response: TestResponse) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::with_capacity(1_024);
            loop {
                let mut chunk = [0_u8; 1_024];
                let read = socket.read(&mut chunk).await.unwrap();
                if read == 0 {
                    return;
                }
                request.extend_from_slice(&chunk[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
                assert!(request.len() < 64 * 1_024);
            }

            match response {
                TestResponse::Fixed {
                    declared,
                    body,
                    encoding,
                } => {
                    let encoding = encoding
                        .map(|value| format!("Content-Encoding: {value}\r\n"))
                        .unwrap_or_default();
                    let headers = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/xml\r\n\
                         Content-Length: {declared}\r\n{encoding}Connection: close\r\n\r\n"
                    );
                    socket.write_all(headers.as_bytes()).await.unwrap();
                    let _ = socket.write_all(&body).await;
                }
                TestResponse::Chunked(chunks) => {
                    socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: application/xml\r\n\
                              Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                        )
                        .await
                        .unwrap();
                    for chunk in chunks {
                        socket
                            .write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
                            .await
                            .unwrap();
                        socket.write_all(&chunk).await.unwrap();
                        socket.write_all(b"\r\n").await.unwrap();
                    }
                    let _ = socket.write_all(b"0\r\n\r\n").await;
                }
                TestResponse::Eof(body) => {
                    socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: application/xml\r\n\
                              Connection: close\r\n\r\n",
                        )
                        .await
                        .unwrap();
                    socket.write_all(&body).await.unwrap();
                }
                TestResponse::Slow {
                    declared,
                    first,
                    rest,
                    delay,
                } => {
                    let headers = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/xml\r\n\
                         Content-Length: {declared}\r\nConnection: close\r\n\r\n"
                    );
                    socket.write_all(headers.as_bytes()).await.unwrap();
                    socket.write_all(&first).await.unwrap();
                    tokio::time::sleep(delay).await;
                    let _ = socket.write_all(&rest).await;
                }
            }
        });
        format!("http://{addr}")
    }

    fn page_store(endpoint: &str, limit: usize, timeout: Duration) -> PageStore {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let store = s3_client_with_list_policy(
            endpoint,
            "us-east-1",
            "bucket",
            true,
            "key",
            "secret",
            None,
            limit,
            timeout,
        )
        .unwrap();
        PageStore::new(store, "")
    }

    fn error_text(error: anyhow::Error) -> String {
        format!("{error:#}")
    }

    #[tokio::test]
    async fn rejects_oversized_fixed_length_before_reading_the_body() {
        let endpoint = serve_once(TestResponse::Fixed {
            declared: 33,
            body: Vec::new(),
            encoding: None,
        })
        .await;
        let error = page_store(&endpoint, 32, Duration::from_secs(1))
            .list_page("o/", None, 1)
            .await
            .unwrap_err();
        assert!(error_text(error).contains("32-byte body limit"));
    }

    #[tokio::test]
    async fn deceptive_short_content_length_cannot_force_full_buffering() {
        let endpoint = serve_once(TestResponse::Fixed {
            declared: 1,
            body: vec![b'x'; 4 * 1_024 * 1_024],
            encoding: None,
        })
        .await;
        let error = page_store(&endpoint, 32, Duration::from_secs(1))
            .list_page("o/", None, 1)
            .await
            .unwrap_err();
        assert!(error_text(error).contains("invalid list response"));
    }

    #[tokio::test]
    async fn rejects_oversized_chunked_body_while_streaming() {
        let endpoint =
            serve_once(TestResponse::Chunked(vec![vec![b'x'; 16], vec![b'y'; 17]])).await;
        let error = page_store(&endpoint, 32, Duration::from_secs(1))
            .list_page("o/", None, 1)
            .await
            .unwrap_err();
        assert!(error_text(error).contains("32-byte body limit"));
    }

    #[tokio::test]
    async fn rejects_oversized_eof_delimited_body_while_streaming() {
        let endpoint = serve_once(TestResponse::Eof(vec![b'x'; 33])).await;
        let error = page_store(&endpoint, 32, Duration::from_secs(1))
            .list_page("o/", None, 1)
            .await
            .unwrap_err();
        assert!(error_text(error).contains("32-byte body limit"));
    }

    #[tokio::test]
    async fn compressed_body_is_bounded_and_not_decoded_by_this_build() {
        // reqwest's compression features are deliberately disabled for this
        // crate. The transport still caps encoded bytes, and quick-xml rejects
        // a compressed page instead of accepting an expansion bomb.
        let endpoint = serve_once(TestResponse::Fixed {
            declared: 25,
            body: vec![
                0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0xcb, 0x48, 0xcd, 0xc9,
                0xc9, 0x07, 0x00, 0x86, 0xa6, 0x10, 0x36, 0x05, 0x00, 0x00, 0x00,
            ],
            encoding: Some("gzip"),
        })
        .await;
        let error = page_store(&endpoint, 32, Duration::from_secs(1))
            .list_page("o/", None, 1)
            .await
            .unwrap_err();
        assert!(error_text(error).contains("invalid list response"));
    }

    #[tokio::test]
    async fn slow_body_hits_the_request_deadline() {
        let body = b"<ListBucketResult></ListBucketResult>";
        let endpoint = serve_once(TestResponse::Slow {
            declared: body.len(),
            first: body[..1].to_vec(),
            rest: body[1..].to_vec(),
            delay: Duration::from_millis(150),
        })
        .await;
        let error = page_store(&endpoint, 1_024, Duration::from_millis(50))
            .list_page("o/", None, 1)
            .await
            .unwrap_err();
        let error = error_text(error);
        assert!(
            error.contains("timed out") || error.contains("Timeout"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn accepts_a_full_thousand_entry_page() {
        let mut xml = String::from("<ListBucketResult>");
        for index in 0..1_000 {
            xml.push_str(&format!(
                "<Contents><Key>o/{index:04}</Key><Size>1</Size>\
                 <LastModified>2026-01-01T00:00:00Z</LastModified>\
                 <ETag>\"etag-{index:04}\"</ETag></Contents>"
            ));
        }
        xml.push_str("</ListBucketResult>");
        let endpoint = serve_once(TestResponse::Fixed {
            declared: xml.len(),
            body: xml.into_bytes(),
            encoding: None,
        })
        .await;
        let page = page_store(&endpoint, 8 * 1024 * 1024, Duration::from_secs(1))
            .list_page("o/", None, 1_000)
            .await
            .unwrap();
        assert_eq!(page.objects.len(), 1_000);
        assert_eq!(page.objects[0].location.as_ref(), "o/0000");
        assert_eq!(page.objects[999].location.as_ref(), "o/0999");
    }

    #[tokio::test]
    async fn collector_size_hint_and_stream_are_both_capped() {
        let inner = HttpResponseBody::from(Bytes::from(vec![0_u8; 64]));
        let limited = LimitedBody::new(inner, 32);
        assert_eq!(limited.size_hint().lower(), 32);
        assert_eq!(limited.size_hint().upper(), Some(32));
        let error = HttpResponseBody::new(limited).bytes().await.unwrap_err();
        assert!(error.to_string().contains("32-byte body limit"));
    }
}
