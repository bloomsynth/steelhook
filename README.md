# Steelhook

Services, hooks and a REST transport for [axum](https://github.com/tokio-rs/axum).

Steelhook is inspired by the service and hook patterns of Feathers.js: an app
is a set of services, each with up to five standard methods (`find`, `get`,
`create`, `patch`, `remove`) and any number of custom methods, and hooks run
before, after and around them. It doesn't hide your database: services use the
native driver, and Steelhook only checks what clients may ask for.

Status: early (0.x).

## Crates

| Crate | What it has |
|---|---|
| `steelhook` | Services, custom methods, hooks, typed errors, URL list queries with an allow-list and page limits, a REST transport on axum with a pluggable format, an in-process test client |
| `steelhook-mongodb` | Helpers around the official `mongodb` driver: list query to BSON filter and options, paginated finds, transactions in the request, error mapping, plain JSON for ObjectIds and dates |
| `steelhook-auth` | An authentication service, a JWT strategy with configurable claims, an API-key strategy, a trait for OAuth strategies and an `authenticate` hook |

## A service

```rust,ignore
use steelhook::{App, Error, Hooks, Page, Params, QuerySpec, FieldType, Result, Service};

struct Todos { /* a database handle */ }

impl Service for Todos {
    type Id = String;
    type Item = Todo;
    type Create = NewTodo;
    type Patch = TodoPatch;

    async fn find(&self, params: &Params) -> Result<Page<Todo>> {
        let spec = QuerySpec::new().field("done", FieldType::Boolean).max_limit(50);
        let query = params.list_query(&spec)?; // 400 for anything not allowed
        // run the query with your database driver
    }

    async fn get(&self, id: String, _params: &Params) -> Result<Todo> {
        // ...
        Err(Error::not_found("No such todo"))
    }
}

let app = App::builder()
    .service_with("todos", Todos::new(), |s| {
        s.method("complete_all", |todos, _input: serde_json::Value, params| async move {
            todos.complete_all(&params).await
        })
        .hooks(Hooks::new().before_on(["create", "patch"], require_user))
    })
    .build();

let router = app.router(); // an axum::Router
```

## An endpoint

A service's `find` always returns a `Page`. When a path needs another shape,
such as a short list sent as a plain array, mount an endpoint instead: each
method is a closure, only the methods you register are offered, and any
serializable result is allowed. Hooks, errors and the REST format work the
same as for a service.

```rust,ignore
let app = App::builder()
    .endpoint("tags", TagStore::new(db), |e| {
        e.find(|store, params| async move {
            store.all_tags(&params).await // Result<Vec<Tag>>: a plain JSON array
        })
        .get(|store, id: String, _params| async move { store.tag(&id).await })
        .hooks(Hooks::new().before(require_user))
    })
    .build();
```

An endpoint's `find` doesn't page for you: read the `ListQuery` from the params
and keep the list bounded yourself.

## REST

| Request | Method |
|---|---|
| `GET /todos?done=false&$sort[createdAt]=-1&$limit=20` | `find` |
| `GET /todos/:id` | `get` |
| `POST /todos` | `create` |
| `POST /todos/complete_all` | custom method |
| `PATCH /todos/:id` | `patch` |
| `DELETE /todos/:id` | `remove` |

Request bodies (`POST` and `PATCH` only) must be sent as `application/json`;
other content types get `415`. A service's lists are
`{ "total", "limit", "skip", "data" }`. Errors are
`{ "name", "message", "status", "data"?, "errors"? }`. Both can be changed by
implementing `rest::Format`.

## Hooks

Hooks are registered app-wide and per service, and nest like this, outermost
first:

```text
app error hooks
  app around hooks
    service error hooks
      service around hooks
        before hooks (app, then service) -> method -> after hooks (service, then app)
```

`around` hooks wrap everything inside them and see its outcome. The method runs
unless a before hook already set a result. `error` hooks run when anything
inside them failed, with `ctx.error` set: a service's error hooks also see
failures of its around hooks (a failed commit, say), and app error hooks see
every failure. An error hook that takes the error out of `ctx.error` turns the
call into a success for everything outside it.

`before_on(["create", "patch"], hook)` runs a hook for some methods and
`before_except(["find", "get"], hook)` for all others, including custom methods
added later. Method names are checked when the app is built, and an unknown
name panics, so a typo can't leave a method unguarded.

## Minimum Rust version

1.88.

## License

Licensed under either of Apache License, Version 2.0 or MIT license at your option.
