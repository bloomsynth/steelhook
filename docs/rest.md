# REST

`app.router()` turns an app into an [axum](https://github.com/tokio-rs/axum)
router with every service mounted.

## Routes

| Request | Method |
|---|---|
| `GET /todos` | `find` |
| `GET /todos/:id` | `get` |
| `POST /todos` | `create` |
| `POST /todos/<name>` | The custom method `name` |
| `PATCH /todos/:id` | `patch` |
| `DELETE /todos` | `remove` without an id, when the service has it ([Services](services.md#removing-without-an-id)) |
| `DELETE /todos/:id` | `remove` |

What the answers look like:

- A successful call answers `200` with the result as JSON, and `create`
  answers `201`. A hook can set another status in `ctx.status` and add headers
  in `ctx.response_headers`.
- A service's list is `{ "total"?, "limit", "skip", "data" }`.
- A failed call answers with the error's status and
  `{ "name", "message", "status", "data"?, "errors"? }`. See
  [Errors](errors.md).
- A method the service doesn't have is a `405`, and so is any other HTTP
  method on a service's paths, with an `Allow` header.

Only `POST` and `PATCH` read a body. A body that isn't empty must be sent as
`application/json` (or `application/<something>+json`); any other content type
is a `415`. This keeps browsers from sending JSON across origins as a "simple"
request, without a CORS preflight. Bodies larger than the limit, 2 MiB by
default, are a `413`.

## Serving

```rust,no_run
use std::sync::Arc;

use steelhook::App;

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let app = App::builder()
        .endpoint("numbers", vec![1, 2, 3], |e| e.find(|numbers: Arc<Vec<i32>>, _params| async move { Ok(numbers.to_vec()) }))
        .build();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:3030").await?;
    axum::serve(listener, app.router()).await
}
```

## Inside a larger router

The router is an ordinary `axum::Router`: add routes of your own, nest it
under a prefix and add tower middleware with `Router::layer`.

`Rest` builds the router with settings other than the defaults.
`app.router()` is short for `Rest::new(app).router()`.

```rust
use std::sync::Arc;

use axum::Router;
use axum::routing::get;
use steelhook::App;
use steelhook::rest::Rest;
use steelhook::testing::TestClient;

#[tokio::main]
async fn main() {
    let app = App::builder()
        .endpoint("numbers", vec![1, 2, 3], |e| e.find(|numbers: Arc<Vec<i32>>, _params| async move { Ok(numbers.to_vec()) }))
        .build();
    let rest = Rest::new(app).body_limit(64 * 1024);

    let router = Router::new()
        .route("/health", get(|| async { "ok" }))
        .nest("/api", rest.router())
        .fallback(rest.not_found_handler());

    let client = TestClient::new(router);
    assert_eq!(client.get("/api/numbers").send().await.body, serde_json::json!([1, 2, 3]));
    assert_eq!(client.get("/health").send().await.status, 200);

    let missing = client.get("/nowhere").send().await;
    assert_eq!(missing.status, 404);
    assert_eq!(missing.body["name"], "NotFound");
}
```

The router has no fallback of its own, so it can be merged into a router that
has one. `rest.not_found_handler()` is a fallback that answers unknown paths
with a `404` in the same format as every other error; without it, axum answers
them with an empty `404`.

Values that middleware puts in the request's extensions arrive in the params,
where hooks and services read them with `params.get::<T>()`. The request's
headers are in `params.headers`.

## Changing the format

A `Format` decides how the query string is read and how results and errors are
written. Every method has a default, so a format overrides only what differs.

```rust
use std::sync::Arc;

use axum::http::StatusCode;
use axum::response::Response;
use serde_json::json;
use steelhook::rest::{Format, Rest, json_response};
use steelhook::testing::TestClient;
use steelhook::{App, Error, HookContext};

/// Wraps every answer in an envelope.
struct Envelope;

impl Format for Envelope {
    fn success(&self, ctx: &mut HookContext) -> Response {
        let data = ctx.result.take().unwrap_or_default();
        json_response(ctx.status.unwrap_or(StatusCode::OK), &json!({ "ok": true, "data": data }))
    }

    fn error(&self, error: &Error) -> Response {
        json_response(error.status(), &json!({ "ok": false, "error": error.message() }))
    }
}

#[tokio::main]
async fn main() {
    let app = App::builder()
        .endpoint("numbers", vec![1, 2, 3], |e| e.find(|numbers: Arc<Vec<i32>>, _params| async move { Ok(numbers.to_vec()) }))
        .build();
    let client = TestClient::new(Rest::new(app).format(Envelope).router());

    let found = client.get("/numbers").send().await;
    assert_eq!(found.body, json!({ "ok": true, "data": [1, 2, 3] }));

    let refused = client.post("/numbers").json(&json!(4)).send().await;
    assert_eq!(refused.status, 405);
    assert_eq!(refused.body["ok"], false);
}
```

`json_response` always sets `Content-Type: application/json`. A format that
answers with another type, such as `application/problem+json` for errors,
builds its own `Response`, for example
`(status, [(CONTENT_TYPE, "application/problem+json")], bytes).into_response()`.

A format can also:

- read the query string its own way, in `parse_query`;
- name a header, in `method_header`, whose value turns `POST /<path>` into a
  call of that custom method.

This is where the wire format of another framework or of an existing client
belongs: in your app, as a `Format`, not in SteelHook.

## Logging

The REST transport logs failed calls through
[`tracing`](https://github.com/tokio-rs/tracing): server errors at `error`
level with their source, client errors at `debug`.

## Without REST

REST sits behind the `rest` cargo feature, which is on by default. With
`default-features = false`, `steelhook` has no axum dependency, and calls run
through `app.service(...)` or `App::execute`.
