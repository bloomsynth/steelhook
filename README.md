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
| `steelhook` | Services, custom methods, hooks, typed errors, URL list queries with an allow-list and page limits, server-enforced scopes, a REST transport on axum with a pluggable format and an in-process test client (feature `rest`) |
| `steelhook-mongodb` | Helpers around the official `mongodb` driver: list query to BSON filter and options, paginated finds, transactions in the request, error mapping, plain JSON for ObjectIds and dates |
| `steelhook-auth` | An authentication service, a JWT strategy with configurable claims, an API-key strategy, a trait for OAuth strategies and an `authenticate` hook |

## A service

```rust,no_run
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use steelhook::{
    App, Error, FieldType, Filter, Hook, HookContext, Hooks, ListQuery, Page, Params, QuerySpec, Result, Service,
};

#[derive(Clone, Serialize, Deserialize)]
struct Todo {
    id: String,
    title: String,
    done: bool,
}

#[derive(Deserialize)]
struct NewTodo {
    title: String,
}

#[derive(Deserialize)]
struct TodoPatch {
    done: Option<bool>,
}

/// What clients may ask of the list. Built once, not on every request.
static SPEC: LazyLock<QuerySpec> = LazyLock::new(|| {
    QuerySpec::new()
        .field("done", FieldType::Boolean) // filter and sort
        .sortable("title") // sort only
        .max_limit(50)
});

/// Stands in for your database handle (with MongoDB, `steelhook-mongodb`
/// turns a `ListQuery` into a filter and runs it).
struct Db;

impl Db {
    async fn list(&self, _query: &ListQuery) -> Result<Page<Todo>> {
        unimplemented!("run the query")
    }

    async fn one(&self, _id: &str, _scope: &[Filter]) -> Result<Option<Todo>> {
        unimplemented!("look the record up")
    }

    async fn complete_all(&self) -> Result<u64> {
        unimplemented!("update the records")
    }
}

struct Todos {
    db: Db,
}

impl Service for Todos {
    type Id = String;
    type Item = Todo;
    type Create = NewTodo;
    type Patch = TodoPatch;

    async fn find(&self, params: &Params) -> Result<Page<Todo>> {
        let query = params.list_query(&SPEC)?; // 400 for anything not allowed
        self.db.list(&query).await
    }

    async fn get(&self, id: String, params: &Params) -> Result<Todo> {
        // `get` reads no list query, so it applies the scope itself.
        self.db.one(&id, params.scope()).await?.ok_or_else(|| Error::not_found("No such todo"))
    }
}

/// A before hook: a type that implements `Hook` (or a `hook_fn` closure).
struct RequireUser;

impl Hook for RequireUser {
    async fn run(&self, ctx: &mut HookContext) -> Result<()> {
        if ctx.params.is_external() && ctx.params.header("authorization").is_none() {
            return Err(Error::not_authenticated("Not authenticated"));
        }
        Ok(())
    }
}

fn main() {
    let app = App::builder()
        .service_with("todos", Todos { db: Db }, |s| {
            s.method("complete_all", |todos, _input: serde_json::Value, _params| async move {
                todos.db.complete_all().await
            })
            .hooks(Hooks::new().before_on(["create", "patch", "complete_all"], RequireUser))
        })
        .build();

    let _router = app.router(); // an axum::Router to serve or merge into yours
}
```

A `QuerySpec` grants each use of a field on its own: `field` (filter and sort),
`filterable`, `sortable` and `selectable` (for `$select`, refused unless
granted). It caps `$limit` (lowered to the maximum) and `$skip` (refused above
`max_skip`, 10 000 by default), and `count_total(false)` tells database helpers
to skip the count, leaving `total` out of the page.

## Scope

A hook can restrict what a call may touch with `params.restrict(filter)`, for
example to the caller's own records. The scope is ANDed with the client's
query: `params.list_query(&spec)` carries it in `ListQuery::scope`,
`steelhook-mongodb` applies it, and nothing in the client query can remove or
widen it. `get`, `patch` and `remove` read no list query, so a service that
supports scoping applies `params.scope()` to its id lookups. The scope is part
of the params, so passing them on to another service passes it on;
`params.without_scope()` makes a copy without it.

## An endpoint

A service's `find` always returns a `Page`. When a path needs another shape,
such as a short list sent as a plain array, mount an endpoint instead: each
method is a closure, only the methods you register are offered, and any
serializable result is allowed. Hooks, errors and the REST format work the
same as for a service.

```rust
use std::sync::Arc;

use steelhook::{App, Error, Hooks, hook_fn};

struct TagStore {
    tags: Vec<String>,
}

let store = TagStore { tags: vec!["home".into(), "work".into()] };
let app = App::builder()
    .endpoint("tags", store, |e| {
        e.find(|store: Arc<TagStore>, _params| async move {
            Ok(store.tags.clone()) // a plain JSON array
        })
        .get(|store: Arc<TagStore>, index: usize, _params| async move {
            store.tags.get(index).cloned().ok_or_else(|| Error::not_found("No such tag"))
        })
        .hooks(Hooks::new().before(hook_fn(|ctx| {
            Box::pin(async move {
                if ctx.params.is_external() && ctx.params.header("authorization").is_none() {
                    return Err(Error::not_authenticated("Not authenticated"));
                }
                Ok(())
            })
        })))
    })
    .build();
assert_eq!(app.paths().collect::<Vec<_>>(), ["tags"]);
```

An endpoint's `find` doesn't page for you: read the `ListQuery` from the params
and keep the list bounded yourself.

## Typed calls

Server code calls services through the hooks with `app.service("todos")`,
which takes and returns JSON, or with `app.typed::<Todos>("todos")?`, which
checks that `todos` is a `Todos` and takes and returns the service's own
`Id`, `Create`, `Patch` and `Item` types. Calls still go through JSON, so
`Create` and `Patch` must be `Serialize` and `Item` `DeserializeOwned`; custom
methods are called through `typed.untyped()`.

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
`{ "total"?, "limit", "skip", "data" }`. Errors are
`{ "name", "message", "status", "data"?, "errors"? }`. Both can be changed by
implementing `rest::Format`; `rest::Rest::new(app).format(...).body_limit(...)`
sets the format and the body limit, and `app.router()` is the shortcut for the
defaults.

REST lives behind the `rest` cargo feature, on by default. Without it
(`default-features = false`) `steelhook` has no axum dependency, and calls run
through `App::execute` or `app.service(...)`.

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
