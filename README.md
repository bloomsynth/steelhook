<p align="center">
  <a href="https://bloomsynth.com/steelhook/">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="assets/steelhook-banner-dark.png">
      <img src="assets/steelhook-banner.png" alt="SteelHook: a Rust backend framework without the lock-in. REST APIs on axum with auth, safe queries and typed errors. Any database driver, any middleware.">
    </picture>
  </a>
</p>

<p align="center">
  <a href="https://github.com/bloomsynth/steelhook/actions/workflows/ci.yml"><img src="https://github.com/bloomsynth/steelhook/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI status"></a>
  <a href="#license"><img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-475569" alt="License: MIT OR Apache-2.0"></a>
  <a href="#minimum-supported-rust-version"><img src="https://img.shields.io/badge/rust-1.88%2B-475569" alt="Rust 1.88 or later"></a>
  <a href="#safety"><img src="https://img.shields.io/badge/unsafe-forbidden-475569" alt="No unsafe code"></a>
</p>

<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="docs/README.md">Guides</a> ·
  <a href="#examples">Examples</a> ·
  <a href="https://bloomsynth.com/steelhook/blog/">Blog</a> ·
  <a href="ROADMAP.md">Roadmap</a> ·
  <a href="https://bloomsynth.com/steelhook/">Website</a>
</p>

---

## About SteelHook

SteelHook is a backend framework for Rust, built on
[axum](https://github.com/tokio-rs/axum). It covers what a REST API needs and
plain axum leaves to you: routes for each resource, filtering, sorting and
paging from the URL on the fields you allow, typed errors that answer with the
right status code, authentication with JWTs, API keys or tokens from an OAuth
provider, MongoDB support with transactions and pagination, and a test client
that needs no network.

Everything else stays yours. `app.router()` is an `axum::Router`, tower
middleware works as before, and your database is used through the driver you
already know, with no ORM in between.

Resources are written as services with a standard set of methods, and rules
that apply to many of them, such as permission checks or transactions, run as
hooks around those methods. These two patterns are inspired by Feathers.js.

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

## Features

- **[Queries](docs/queries.md) that are safe by default.** Clients filter,
  sort, page and select with URL queries such as
  `?done=false&$sort[createdAt]=-1&$limit=20`, but only on the fields a
  service allows. Values are converted to the field's type, page sizes are
  capped, and anything else is a `400`.
- **[Scopes](docs/queries.md#scopes) a client can't widen.** A hook restricts
  a call, for example to the caller's own records, and the restriction is
  ANDed with whatever the client asks for.
- **[Typed errors](docs/errors.md).** `Error::not_found("No such note")` is a
  `404` with a stable name and a JSON body. Server errors keep their cause for
  the logs and never show it to clients.
- **[Authentication](docs/authentication.md).** `steelhook-auth` has JWTs with
  key rotation, named API keys, OAuth token exchange, a login and logout
  service and optional revocation. Guarding a service is one hook:
  `before_on(["create", "patch", "remove"], auth.hook(&["jwt"]))`.
- **[Your database, your driver](docs/mongodb.md).** There is no ORM and no
  generic adapter. `steelhook-mongodb` turns a validated query into a filter
  for the official driver and adds pagination, transactions that last one
  call and error mapping. A SQL counterpart is planned.
- **[Tests without a network](docs/testing.md).** Call services directly, or
  send requests through the in-process `TestClient`.
- **[Built on axum](docs/rest.md#inside-a-larger-router).** `app.router()` is
  an `axum::Router`: serve it, add tower middleware, or merge it into a router
  you already have.
- **[Services](docs/services.md).** Implement `Service` for a resource and
  mount it at a path. Methods you leave out answer `405`. When a path needs
  another shape, an [endpoint](docs/services.md#endpoints) does the same from
  closures.
- **[Hooks](docs/hooks.md).** `before`, `after`, `around` and `error` hooks,
  for the whole app or one service, for every method, some, or all but some.
  Method names are checked when the app is built, so a typo can't leave a
  method unguarded.
- **[Your wire format](docs/rest.md#changing-the-format).** How queries are
  read and how results and errors look can be replaced, for REST and for
  authentication.

## Philosophy

axum gives a Rust backend routing, extractors and the tower ecosystem, and
leaves the shape of the application to you. That is fine for five routes. By
fifty, a project has grown its own answers to the same questions: where
permission checks go, how a list endpoint reads its filters, what an error
looks like, how a transaction wraps a request. The answers differ from one
project to the next, and often from one handler to the next.

SteelHook settles those questions and leaves the rest alone:

- **Guardrails belong to the framework.** Which fields a client may query,
  how large a page may be and what a client sees of a server error are
  decided once, on the server, with safe defaults. A restriction the server
  puts on a call can't be widened by the client.
- **Every resource behaves the same.** Routes, status codes, error bodies and
  paging are the same for each resource, so a new one is written, read and
  tested like the last.
- **Rules are written once.** A permission check, a validation or a
  transaction is attached where the app is built, and it runs for a call from
  your own code the same as for one that came in over REST.
- **Nothing is taken away.** There is no ORM, no generic database adapter and
  no runtime of its own. The database driver, the `axum::Router`, the tower
  middleware and the wire format stay yours, and services can be called with
  no HTTP at all.

## Learning SteelHook

Start with the [quick start](#quick-start) above, then
[Getting started](docs/getting-started.md), which builds a notes app step by
step. The code in the guides is compiled and run with the test suite, so it
matches the version of SteelHook it sits next to.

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

The [SteelHook blog](https://bloomsynth.com/steelhook/blog/) has longer
walkthroughs with code that was compiled and run: a CRUD API, JWT
authentication, error handling and more.

For the API reference, build the docs from a checkout:

```sh
cargo doc --workspace --no-deps --open
```

### Examples

Two complete apps are in the repository:

- [`examples/todos`](examples/todos): a todo list with filters, sorting, a
  custom method and API-key authentication for writes.
- [`examples/notes`](examples/notes): the app the getting started guide
  builds, with search and paging, a custom method, API keys and a test.

```sh
cargo run -p todos-example
cargo run -p notes-example
```

## Crates

| Crate | What it has |
|---|---|
| [`steelhook`](crates/steelhook) | Services, custom methods, endpoints, hooks, typed errors, validated list queries, server-enforced scopes, and a REST transport on axum with a replaceable format and an in-process test client (feature `rest`, on by default) |
| [`steelhook-auth`](crates/steelhook-auth) | HMAC JWTs with key rotation, JWT, named API-key and OAuth strategies, an `authenticate` hook, a login and logout service, a replaceable header and response format and optional token revocation |
| [`steelhook-mongodb`](crates/steelhook-mongodb) | Helpers around the official `mongodb` driver: list query to BSON filter and options, a scope filter for id lookups, paginated finds with optional totals, transactions that last one call, error mapping (`409` for duplicate keys and write conflicts), plain JSON for ObjectIds, dates and decimals |

Start with `steelhook` and add the others when you need them. Each is added
from Git in the same way:

```sh
cargo add steelhook-auth --git https://github.com/bloomsynth/steelhook
cargo add steelhook-mongodb --git https://github.com/bloomsynth/steelhook
```

## Safety

SteelHook has no `unsafe` code. The workspace sets `unsafe_code = "forbid"`,
so a change that adds any does not compile.

## Minimum supported Rust version

SteelHook builds on Rust 1.88 and later. CI checks that version on every pull
request.

## Status

SteelHook is early (0.x), at version 0.1.0. The API can still change between
versions, and the crates are not on crates.io yet.
[`CHANGELOG.md`](CHANGELOG.md) records what changes, and
[`ROADMAP.md`](ROADMAP.md) lists what is planned (`steelhook-sql`, for
PostgreSQL and SQLite) and what is under consideration.

## Getting help

- The [guides](docs/README.md) answer most questions about how a part works.
- For a question the guides don't answer, or for a bug,
  [open an issue](https://github.com/bloomsynth/steelhook/issues/new/choose).
  For a bug, the smallest piece of code that shows it helps most.

## Contributing

Bug reports, documentation fixes and pull requests are welcome.
[`CONTRIBUTING.md`](CONTRIBUTING.md) explains how to build and test the
workspace and what SteelHook holds to. For a new feature or a change in
behaviour, open an issue first so the direction is agreed before the work is
done.

## Code of Conduct

Everyone who takes part in this project is expected to follow the
[Code of Conduct](CODE_OF_CONDUCT.md).

## Security vulnerabilities

Please report a security problem privately, not in a public issue.
[`SECURITY.md`](SECURITY.md) says how, and what is in scope.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you state otherwise, any contribution you submit for inclusion in
SteelHook, as defined in the Apache-2.0 license, is licensed in the same way,
without additional terms or conditions.
