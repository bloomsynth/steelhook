# Getting started

This guide starts from the [quick start](../README.md#quick-start) and turns
it into a small app: notes with search and paging, a method of their own, a
hook around every call, API keys for writes and a test.

The finished app is [`examples/notes`](../examples/notes). Every Rust block
below is taken from it, and a test there fails if this guide and the code
drift apart.

## Before you start

You need Rust 1.88 or later and the project from the quick start. Add the
authentication crate to it:

```sh
cargo add steelhook-auth --git https://github.com/bloomsynth/steelhook
```

## 1. Search and paging

A service decides what clients may ask of its list in a `QuerySpec`. The quick
start allowed paging only. This one also takes a `search` parameter:

```rust
/// What clients may ask of the list: a `search` parameter and pages of at
/// most 50.
static SPEC: LazyLock<QuerySpec> = LazyLock::new(|| QuerySpec::new().extra("search").max_limit(50));
```

`find` reads the query through the spec, so it only ever sees what the spec
allows:

```rust
async fn find(&self, params: &Params) -> Result<Page<Note>> {
    let query = params.list_query(&SPEC)?; // 400 for anything the spec doesn't allow
    let search = query.extra.get("search").and_then(Value::as_str).unwrap_or_default().to_lowercase();
    let items = self.items.lock().unwrap();
    let matching: Vec<&Note> = items.iter().filter(|note| note.text.to_lowercase().contains(&search)).collect();
    let total = matching.len() as u64;
    let data = matching.into_iter().skip(query.skip as usize).take(query.limit as usize).cloned().collect();
    Ok(Page::new(&query, data, Some(total)))
}
```

Clients page with `$limit` and `$skip`. A page has 10 items unless the client
asks for another size, and a `$limit` above the maximum is lowered to it:

```console
$ curl 'localhost:3030/notes?search=milk'
{"total":1,"limit":10,"skip":0,"data":[{"id":1,"text":"Buy milk","by":"demo"}]}

$ curl 'localhost:3030/notes?$limit=500'
{"total":2,"limit":50,"skip":0,"data":[{"id":1,"text":"Buy milk","by":"demo"},{"id":2,"text":"Call Ada","by":"demo"}]}

$ curl 'localhost:3030/notes?color=red'
{"name":"BadRequest","message":"Field `color` can't be used in a query","status":400}
```

`extra` passes a plain parameter through for the service to read. Filters and
sorting on fields work differently: you declare each field with its type,
clients send queries such as `?done=false&$sort[createdAt]=-1`, and the spec
checks and converts them. [Queries](queries.md) covers that, and with MongoDB
[`steelhook-mongodb`](mongodb.md) runs the checked query for you.

## 2. Change a note

Each method has its own body type. `patch` takes a `NotePatch`:

```rust
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NotePatch {
    text: String,
}
```

Set it as the service's `Patch` type (`type Patch = NotePatch;`) and add the
method:

```rust
async fn patch(&self, id: u64, data: NotePatch, _params: &Params) -> Result<Note> {
    let mut items = self.items.lock().unwrap();
    let note = items.iter_mut().find(|note| note.id == id).ok_or_else(|| Error::not_found("No such note"))?;
    note.text = data.text;
    Ok(note.clone())
}
```

The body is deserialized before the method runs, and a body that doesn't fit
is a `400`. With `deny_unknown_fields`, that includes fields the type doesn't
have:

```console
$ curl -X PATCH localhost:3030/notes/2 -H 'x-api-key: demo-key' -H 'content-type: application/json' -d '{"text":"x","id":9}'
{"name":"BadRequest","message":"Invalid data: unknown field `id`, expected `text`","status":400}
```

The service still has no `remove`, so `DELETE /notes/2` keeps answering `405`.

## 3. API keys for writes

Reading notes stays open; writing them will need an API key. `steelhook-auth`
builds an `Authentication` from token settings and a list of strategies, here
only API keys:

```rust
let auth = Authentication::builder(Jwt::new(JwtConfig::hs256(secret))?).strategy(keys).build();
```

`auth.hook(&["apiKey"])` is a hook that lets a call through only when it
carries a valid key in the `x-api-key` header. Registered with `before_on`, it
runs before the methods listed and no others:

```rust
.hooks(Hooks::new().before_on(["create", "patch", "clear"], auth.hook(&["apiKey"])))
```

The names are checked when the app is built: a method name that doesn't exist
panics at startup, so a typo can't leave a method unguarded.

Hooks pass what they learn to the service through the params. The API-key
strategy stores which key was used, and `create` records it on the note:

```rust
#[derive(Clone, Serialize)]
struct Note {
    id: u64,
    text: String,
    /// The name of the API key that wrote the note.
    by: Option<String>,
}
```

```rust
async fn create(&self, data: NewNote, params: &Params) -> Result<Note> {
    // The authentication hook stored the key in the params.
    let by = params.get::<ApiKey>().map(|key| key.name.clone());
    let mut items = self.items.lock().unwrap();
    let note = Note { id: items.len() as u64 + 1, text: data.text, by };
    items.push(note.clone());
    Ok(note)
}
```

[Authentication](authentication.md) covers tokens, logging in and the other
strategies.

## 4. A method of its own

Not everything is one of the five standard methods. A custom method is a
closure that gets the service, the request body and the params, and returns
anything that serializes. Over REST it is `POST /notes/clear`:

```rust
s.method("clear", |notes: Arc<Notes>, _: Value, _params| async move {
    let mut items = notes.items.lock().unwrap();
    let removed = items.len();
    items.clear();
    Ok(json!({ "removed": removed }))
})
```

Hooks treat it like any other method, which is why `"clear"` could be listed
next to `"create"` and `"patch"` above.

## 5. Put the app together

The app is built in a function of its own, so that a test can build it too.
The timing hook from the quick start is an app hook: it runs around every call
of every service. The authentication hook belongs to the `notes` service.

```rust
/// Builds the app. `secret` signs tokens and `keys` are the API keys that may
/// write.
fn app(secret: &str, keys: ApiKeyStrategy) -> Result<App> {
    let auth = Authentication::builder(Jwt::new(JwtConfig::hs256(secret))?).strategy(keys).build();

    // A hook around every call of every service.
    let timing = around_fn(|ctx, next| {
        Box::pin(async move {
            let started = Instant::now();
            let outcome = next.run(ctx).await;
            println!("{} {} took {:?}", ctx.path(), ctx.method(), started.elapsed());
            outcome
        })
    });

    let app = App::builder()
        .hooks(Hooks::new().around(timing))
        .service_with("notes", Notes::default(), |s| {
            s.method("clear", |notes: Arc<Notes>, _: Value, _params| async move {
                let mut items = notes.items.lock().unwrap();
                let removed = items.len();
                items.clear();
                Ok(json!({ "removed": removed }))
            })
            .hooks(Hooks::new().before_on(["create", "patch", "clear"], auth.hook(&["apiKey"])))
        })
        .build();
    Ok(app)
}
```

`main` reads the secret and the keys from the environment and serves the app's
router with axum:

```rust
#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    // Every `Authentication` has token settings, even when only API keys are
    // checked, as here. The secret needs at least 32 bytes.
    let secret = std::env::var("JWT_SECRET").map_err(|_| "set JWT_SECRET to at least 32 random bytes")?;
    // `name=key` pairs separated by commas.
    let keys = std::env::var("API_KEYS").map_err(|_| "set API_KEYS, for example to `demo=demo-key`")?;
    let app = app(&secret, ApiKeyStrategy::from_list(&keys)?)?;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:3030").await?;
    println!("listening on http://{}", listener.local_addr()?);
    axum::serve(listener, app.router()).await?;
    Ok(())
}
```

The file's imports are now:

```rust
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use steelhook::{App, Error, Hooks, Page, Params, QuerySpec, Result, Service, around_fn};
use steelhook_auth::{ApiKey, ApiKeyStrategy, Authentication, Jwt, JwtConfig};
```

## 6. Run it

```console
$ JWT_SECRET=$(openssl rand -hex 32) API_KEYS=demo=demo-key cargo run
listening on http://127.0.0.1:3030
```

Writes need the key, and reads don't:

```console
$ curl -X POST localhost:3030/notes -H 'content-type: application/json' -d '{"text":"Buy milk"}'
{"name":"NotAuthenticated","message":"Not authenticated","status":401}

$ curl -X POST localhost:3030/notes -H 'x-api-key: demo-key' -H 'content-type: application/json' -d '{"text":"Buy milk"}'
{"id":1,"text":"Buy milk","by":"demo"}

$ curl localhost:3030/notes/1
{"id":1,"text":"Buy milk","by":"demo"}

$ curl -X POST localhost:3030/notes/clear -H 'x-api-key: demo-key'
{"removed":1}
```

The server's output shows the timing hook at work, also for the call that was
refused:

```text
notes create took 10.776µs
notes create took 39.023µs
notes get took 17.488µs
notes clear took 81.741µs
```

## 7. Test it

`TestClient` sends requests to the router in the same process, without a
network. Add `#[cfg(test)] mod tests` with `use super::*;` and
`use steelhook::testing::TestClient;`, and this test in it:

```rust
#[tokio::test]
async fn writes_need_an_api_key() {
    let keys = ApiKeyStrategy::new().key("test", "test-key");
    let app = app("a-secret-of-at-least-thirty-two-bytes", keys).unwrap();
    let client = TestClient::new(app.router());

    let refused = client.post("/notes").json(&json!({ "text": "Buy milk" })).send().await;
    assert_eq!(refused.status, 401);

    let created = client.post("/notes").header("x-api-key", "test-key").json(&json!({ "text": "Buy milk" }));
    let created = created.send().await;
    assert_eq!(created.status, 201);
    assert_eq!(created.body, json!({ "id": 1, "text": "Buy milk", "by": "test" }));

    let found = client.get("/notes?search=MILK").send().await;
    assert_eq!(found.body["total"], 1);

    // Server code calls a service through the same hooks. Its calls are
    // internal, so the authentication hook lets them pass.
    let note = app.service("notes").create(json!({ "text": "Call Ada" }), Params::internal()).await.unwrap();
    assert_eq!(note["by"], Value::Null);
}
```

```sh
cargo test
```

## Where next

- [Services](services.md): the `Service` trait, endpoints and typed calls
- [Queries](queries.md): filters, sorting, limits and scopes
- [Hooks](hooks.md): the four kinds of hooks and the order they run in
- [REST](rest.md): routes, status codes and the wire format
- [Errors](errors.md): what clients see when something fails
- [Authentication](authentication.md): tokens, logging in and strategies
- [MongoDB](mongodb.md): running queries against a real database
- [Testing](testing.md): more on testing services and routes
