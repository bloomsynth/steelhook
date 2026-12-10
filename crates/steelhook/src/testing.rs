//! An in-process HTTP client for tests.

use axum::Router;
use axum::body::{Body, to_bytes};
use http::header::CONTENT_TYPE;
use http::{HeaderName, HeaderValue, Request, StatusCode};
use serde_json::Value;
use tower::ServiceExt;

/// Sends requests to a router without a network.
///
/// ```
/// use std::sync::Arc;
///
/// use steelhook::App;
/// use steelhook::testing::TestClient;
///
/// # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
/// let app = App::builder()
///     .endpoint("numbers", vec![1, 2, 3], |e| e.find(|n: Arc<Vec<i32>>, _params| async move { Ok(n.to_vec()) }))
///     .build();
/// let client = TestClient::new(app.router());
/// let res = client.get("/numbers").send().await;
/// assert_eq!(res.status, 200);
/// assert_eq!(res.body, serde_json::json!([1, 2, 3]));
/// # });
/// ```
#[derive(Clone, Debug)]
pub struct TestClient {
    router: Router,
}

impl TestClient {
    pub fn new(router: Router) -> Self {
        Self { router }
    }

    pub fn request(&self, method: http::Method, uri: &str) -> TestRequest {
        TestRequest { router: self.router.clone(), builder: Request::builder().method(method).uri(uri), body: None }
    }

    pub fn get(&self, uri: &str) -> TestRequest {
        self.request(http::Method::GET, uri)
    }

    pub fn post(&self, uri: &str) -> TestRequest {
        self.request(http::Method::POST, uri)
    }

    pub fn patch(&self, uri: &str) -> TestRequest {
        self.request(http::Method::PATCH, uri)
    }

    pub fn delete(&self, uri: &str) -> TestRequest {
        self.request(http::Method::DELETE, uri)
    }
}

/// A request being built. Finish it with [`TestRequest::send`].
#[derive(Debug)]
pub struct TestRequest {
    router: Router,
    builder: http::request::Builder,
    body: Option<Vec<u8>>,
}

impl TestRequest {
    pub fn header(mut self, name: impl TryInto<HeaderName>, value: impl TryInto<HeaderValue>) -> Self {
        let name = name.try_into().ok().expect("valid header name");
        let value = value.try_into().ok().expect("valid header value");
        self.builder = self.builder.header(name, value);
        self
    }

    pub fn bearer(self, token: &str) -> Self {
        self.header(http::header::AUTHORIZATION, format!("Bearer {token}"))
    }

    pub fn json(mut self, body: &Value) -> Self {
        self.builder = self.builder.header(CONTENT_TYPE, "application/json");
        self.body = Some(serde_json::to_vec(body).expect("serializable body"));
        self
    }

    pub fn raw_body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = Some(body.into());
        self
    }

    pub async fn send(self) -> TestResponse {
        let request = self.builder.body(self.body.map(Body::from).unwrap_or_else(Body::empty)).expect("valid request");
        let response = self.router.oneshot(request).await.expect("infallible");
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.expect("readable body");
        let body = if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap_or(Value::Null) };
        TestResponse { status, headers, body, bytes: bytes.to_vec() }
    }
}

/// A response with its body parsed as JSON (`Value::Null` when it isn't JSON).
#[derive(Debug)]
pub struct TestResponse {
    pub status: StatusCode,
    pub headers: http::HeaderMap,
    pub body: Value,
    pub bytes: Vec<u8>,
}
