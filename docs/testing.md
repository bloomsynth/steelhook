# Testing

There are three ways to test a SteelHook app, from the closest to the code to
the closest to the wire. None of them opens a socket.

## Call the service

A service is a plain type, and its methods are plain async functions.

```rust
use serde_json::Value;
use steelhook::{Params, Result, Service};

struct Doubler;

impl Service for Doubler {
    type Id = i64;
    type Item = i64;
    type Create = Value;
    type Patch = Value;

    async fn get(&self, id: i64, _params: &Params) -> Result<i64> {
        Ok(id * 2)
    }
}

#[tokio::main]
async fn main() {
    assert_eq!(Doubler.get(21, &Params::internal()).await.unwrap(), 42);
}
```

`Params::with_query(json!({ ... }))` makes params with a query, and
`steelhook::query::parse_query_string("done=false&$limit=5")` turns a URL
query into one, to test `find` with the queries clients send.

This tests the method alone: no hooks run.

## Call through the app

`app.service(path)` runs a call through its hooks, without HTTP. Calls made
with `Params::internal()` count as coming from the server. To test a call as
an outside client would make it, build the params with
`Params::new(Provider::Rest)`.

```rust
use serde_json::{Value, json};
use steelhook::{App, Error, Hooks, Params, Provider, Result, Service, hook_fn};

struct Secrets;

impl Service for Secrets {
    type Id = String;
    type Item = Value;
    type Create = Value;
    type Patch = Value;

    async fn get(&self, id: String, _params: &Params) -> Result<Value> {
        Ok(json!({ "id": id }))
    }
}

#[tokio::main]
async fn main() {
    let internal_only = hook_fn(|ctx| {
        Box::pin(async move {
            if ctx.params.is_external() {
                return Err(Error::forbidden("Internal calls only"));
            }
            Ok(())
        })
    });
    let app = App::builder().service_with("secrets", Secrets, |s| s.hooks(Hooks::new().before(internal_only))).build();
    let secrets = app.service("secrets");

    assert!(secrets.get("a", Params::internal()).await.is_ok());

    let refused = secrets.get("a", Params::new(Provider::Rest)).await.unwrap_err();
    assert_eq!(refused.status(), 403);
}
```

## Send requests

`steelhook::testing::TestClient` sends HTTP requests to a router in the same
process. It tests everything a client can observe: routes, status codes,
headers and bodies.

```rust
use std::sync::Arc;

use serde_json::json;
use steelhook::App;
use steelhook::testing::TestClient;

#[tokio::main]
async fn main() {
    let app = App::builder()
        .endpoint("numbers", vec![1, 2, 3], |e| {
            e.find(|numbers: Arc<Vec<i32>>, _params| async move { Ok(numbers.to_vec()) })
                .create(|_numbers: Arc<Vec<i32>>, number: i32, _params| async move { Ok(number) })
        })
        .build();
    let client = TestClient::new(app.router());

    let found = client.get("/numbers").send().await;
    assert_eq!(found.status, 200);
    assert_eq!(found.body, json!([1, 2, 3]));

    let created = client.post("/numbers").header("x-request-id", "test-1").json(&json!(4)).send().await;
    assert_eq!(created.status, 201);

    let refused = client.post("/numbers").json(&json!("four")).send().await;
    assert_eq!(refused.status, 400);
    assert_eq!(refused.body["name"], "BadRequest");
}
```

| Building a request | |
|---|---|
| `client.get(uri)`, `post`, `patch`, `delete` | A request with that HTTP method |
| `client.request(method, uri)` | Any other HTTP method |
| `.header(name, value)` | A header |
| `.bearer(token)` | An `Authorization: Bearer` header |
| `.json(&value)` | A JSON body with its content type |
| `.raw_body(bytes)` | A body as it is, without a content type |
| `.send().await` | Sends it |

The response has `status`, `headers`, `body` (the body parsed as JSON, or
`Value::Null` when it isn't JSON) and `bytes`.

`TestClient` takes any `axum::Router`, so it also tests the router your app
really serves, with its own routes and middleware. It is part of the `rest`
feature.

In your own crate, tests are ordinary `#[tokio::test]` functions; the examples
here use `main` so that they run as documentation tests.
[`examples/notes`](../examples/notes) has a test of this kind.
