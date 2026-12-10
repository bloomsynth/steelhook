<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/steelhook-banner-dark.png">
    <img src="assets/steelhook-banner.png" alt="SteelHook: a Rust backend framework without the lock-in. Done for you: routes and status codes; filtering, sorting, paging; errors and auth. Up to you: your database and queries, endpoints and custom methods, axum middleware, response format.">
  </picture>
</p>

<p align="center">
  <a href="https://github.com/bloomsynth/steelhook/actions/workflows/ci.yml"><img src="https://github.com/bloomsynth/steelhook/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI status"></a>
  <a href="#license"><img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-475569" alt="License: MIT OR Apache-2.0"></a>
  <a href="#status"><img src="https://img.shields.io/badge/rust-1.88%2B-475569" alt="Rust 1.88 or later"></a>
</p>

<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="docs/README.md">Guides</a> ·
  <a href="examples/todos">Example</a> ·
  <a href="ROADMAP.md">Roadmap</a> ·
  <a href="https://bloomsynth.com/steelhook/">Website</a>
</p>

---

SteelHook gives a Rust backend one shape. Every resource is a **service** with
the same few methods: `find`, `get`, `create`, `patch`, `remove` and any custom
ones you add. Everything that cuts across services, such as authentication,
permissions, validation, transactions and logging, is a **hook** that runs
before, after or around those methods.

Write a service and you have a REST API on
[axum](https://github.com/tokio-rs/axum). SteelHook maps the routes, reads
filters, sorting and paging from the URL, and answers with the right status
code when a call fails. Protecting a method takes one hook, with JWTs, API
keys or tokens from an OAuth provider. Your database stays yours: services
use the driver you already know, with no ORM in between.

The service and hook patterns are inspired by Feathers.js.

## Quick start

SteelHook is not on crates.io yet, so it is added from Git:

```sh
cargo new notes && cd notes
cargo add steelhook --git https://github.com/bloomsynth/steelhook
cargo add axum serde_json
cargo add serde --features derive
cargo add tokio --features macros,rt-multi-thread,net
```

`src/main.rs`: a service that keeps notes in memory, and a hook that times
every call.

```rust,no_run
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use steelhook::{App, Error, Hooks, Page, Params, QuerySpec, Result, Service, around_fn};

#[derive(Clone, Serialize)]
struct Note {
    id: u64,
    text: String,
}

#[derive(Deserialize)]
struct NewNote {
    text: String,
}

#[derive(Default)]
struct Notes {
    items: Mutex<Vec<Note>>,
}

/// What clients may ask of the list: paging only, at most 50 a page.
static SPEC: LazyLock<QuerySpec> = LazyLock::new(|| QuerySpec::new().max_limit(50));

impl Service for Notes {
    type Id = u64;
    type Item = Note;
    type Create = NewNote;
    type Patch = serde_json::Value; // no `patch` here, so any type will do

    async fn find(&self, params: &Params) -> Result<Page<Note>> {
        let query = params.list_query(&SPEC)?; // 400 for anything the spec doesn't allow
        let items = self.items.lock().unwrap();
        let data = items.iter().skip(query.skip as usize).take(query.limit as usize).cloned().collect();
        Ok(Page::new(&query, data, Some(items.len() as u64)))
    }

    async fn get(&self, id: u64, _params: &Params) -> Result<Note> {
        let items = self.items.lock().unwrap();
        items.iter().find(|note| note.id == id).cloned().ok_or_else(|| Error::not_found("No such note"))
    }

    async fn create(&self, data: NewNote, _params: &Params) -> Result<Note> {
        let mut items = self.items.lock().unwrap();
        let note = Note { id: items.len() as u64 + 1, text: data.text };
        items.push(note.clone());
        Ok(note)
    }
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    // A hook around every call of every service.
    let timing = around_fn(|ctx, next| {
        Box::pin(async move {
            let started = Instant::now();
            let outcome = next.run(ctx).await;
            println!("{} {} took {:?}", ctx.path(), ctx.method(), started.elapsed());
            outcome
        })
    });

    let app = App::builder().hooks(Hooks::new().around(timing)).service("notes", Notes::default()).build();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:3030").await?;
    axum::serve(listener, app.router()).await
}
```

`cargo run`, and the service is a REST API:

```console
$ curl -X POST localhost:3030/notes -H 'content-type: application/json' -d '{"text":"Buy milk"}'
{"id":1,"text":"Buy milk"}

$ curl 'localhost:3030/notes?$limit=5'
{"total":1,"limit":5,"skip":0,"data":[{"id":1,"text":"Buy milk"}]}

$ curl localhost:3030/notes/99
{"name":"NotFound","message":"No such note","status":404}

$ curl 'localhost:3030/notes?text=milk'
{"name":"BadRequest","message":"Field `text` can't be used in a query","status":400}

$ curl -X DELETE localhost:3030/notes/1
{"name":"MethodNotAllowed","message":"This service has no `remove` method","status":405}
```

The last two answers are the framework at work: the query spec doesn't let
clients filter on `text`, and the service has no `remove`.
[Getting started](docs/getting-started.md) builds this up step by step and
adds filters, a custom method, authentication and a test.

## What you get

- **Services instead of handlers.** Implement `Service` for a resource and
  mount it at a path. Methods you leave out answer `405`. When a path needs
  another shape, an endpoint does the same from closures.
- **Hooks.** `before`, `after`, `around` and `error` hooks, for the whole app
  or one service, for every method, some, or all but some. Method names are
  checked when the app is built, so a typo can't leave a method unguarded.
- **Queries that are safe by default.** Clients filter, sort, page and select
  with URL queries such as `?done=false&$sort[createdAt]=-1&$limit=20`, but
  only on the fields a service allows. Values are converted to the field's
  type, page sizes are capped, and anything else is a `400`.
- **Scopes a client can't widen.** A hook restricts a call, for example to the
  caller's own records, and the restriction is ANDed with whatever the client
  asks for.
- **Typed errors.** `Error::not_found("No such note")` is a `404` with a
  stable name and a JSON body. Server errors keep their cause for the logs and
  never show it to clients.
- **Authentication.** `steelhook-auth` has JWTs with key rotation, named API
  keys, OAuth token exchange, a login and logout service and optional
  revocation. Guarding a service is one hook:
  `before_on(["create", "patch", "remove"], auth.hook(&["jwt"]))`.
- **Your database, your driver.** There is no ORM and no generic adapter.
  `steelhook-mongodb` turns a validated query into a filter for the official
  driver and adds pagination, transactions that last one call and error
  mapping. A SQL counterpart is planned.
- **Built on axum.** `app.router()` is an `axum::Router`: serve it, add tower
  middleware, or merge it into a router you already have.
- **Your wire format.** How queries are read and how results and errors look
  can be replaced, for REST and for authentication.
- **Tests without a network.** Call services directly, or send requests
  through the in-process `TestClient`.

## Guides

| Guide | What it covers |
|---|---|
| [Getting started](docs/getting-started.md) | A first app, step by step |
| [Services](docs/services.md) | The `Service` trait, custom methods, endpoints, calling services from server code |
| [Queries](docs/queries.md) | The URL query syntax, `QuerySpec`, page limits and scopes |
| [Hooks](docs/hooks.md) | The four kinds of hooks, their order and the hook context |
| [REST](docs/rest.md) | Routes, status codes, serving with axum and changing the format |
| [Errors](docs/errors.md) | Error types and what clients see |
| [Authentication](docs/authentication.md) | JWTs, API keys, OAuth, login and logout |
| [MongoDB](docs/mongodb.md) | Filters, pagination, transactions and error mapping |
| [Testing](docs/testing.md) | Testing services and REST routes |

## Crates

| Crate | What it has |
|---|---|
| [`steelhook`](crates/steelhook) | Services, custom methods, endpoints, hooks, typed errors, validated list queries, server-enforced scopes, and a REST transport on axum with a replaceable format and an in-process test client (feature `rest`, on by default) |
| [`steelhook-auth`](crates/steelhook-auth) | HMAC JWTs with key rotation, JWT, named API-key and OAuth strategies, an `authenticate` hook, a login and logout service, a replaceable header and response format and optional token revocation |
| [`steelhook-mongodb`](crates/steelhook-mongodb) | Helpers around the official `mongodb` driver: list query to BSON filter and options, a scope filter for id lookups, paginated finds with optional totals, transactions that last one call, error mapping (`409` for duplicate keys and write conflicts), plain JSON for ObjectIds, dates and decimals |

## Example

[`examples/todos`](examples/todos) is a complete app: a todo list with
filters, sorting, a custom method and API-key authentication for writes.

```sh
cargo run -p todos-example
```

## Status

SteelHook is early (0.x): the API can still change between versions. The
minimum Rust version is 1.88. [`ROADMAP.md`](ROADMAP.md) lists what is planned
and what is under consideration.

## Contributing

Bug reports, questions and pull requests are welcome.
[`CONTRIBUTING.md`](CONTRIBUTING.md) explains how to build and test the
workspace, and [`SECURITY.md`](SECURITY.md) how to report a vulnerability.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.
