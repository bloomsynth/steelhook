# Services

A service is one resource of your app, such as todos, users or orders, mounted
at a path. It has up to five standard methods and any number of custom ones,
and every call to it runs through its [hooks](hooks.md).

| Method | What it does | Over REST |
|---|---|---|
| `find` | One page of a list | `GET /todos` |
| `get` | One record by id | `GET /todos/:id` |
| `create` | A new record | `POST /todos` |
| `patch` | Changes to one record | `PATCH /todos/:id` |
| `remove` | Removes one record | `DELETE /todos/:id` |
| `remove` without an id | Opt-in, see [below](#removing-without-an-id) | `DELETE /todos` |
| custom | Anything else | `POST /todos/<name>` |

## The `Service` trait

Implement the methods the resource has. The ones you leave out answer
`405 Method Not Allowed`.

```rust,no_run
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use steelhook::{App, Error, FieldType, Filter, ListQuery, Page, Params, QuerySpec, Result, Service};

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

    async fn insert(&self, _data: NewTodo) -> Result<Todo> {
        unimplemented!("store the record")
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

    async fn create(&self, data: NewTodo, _params: &Params) -> Result<Todo> {
        self.db.insert(data).await
    }
}

fn main() {
    let app = App::builder().service("todos", Todos { db: Db }).build();
    let _router = app.router(); // an axum::Router to serve or merge into yours
}
```

The four associated types say what goes in and out:

- `Id` is the type of an id. It is parsed from the path with `FromStr`, and an
  id that doesn't parse is a `400`.
- `Create` and `Patch` are the request bodies. They are deserialized after the
  before [hooks](hooks.md), just before the method runs, and a body that
  doesn't fit is a `400`. Before hooks see the body as raw JSON.
- `Item` is what the methods return.

Use `serde_json::Value` for a type the service doesn't need.

`find` always returns a `Page`, which serializes as
`{ "total"?, "limit", "skip", "data" }`. `Page::new(&query, data, total)` takes
the limit and skip from the query, and `total` is left out of the JSON when it
is `None`. [Queries](queries.md) explains the `QuerySpec` and the scope.

A service is mounted at a path such as `todos` or `admin/users`. Mounting two
services at the same path panics when the app is built.

## Removing without an id

`DELETE /todos` is a `remove` call without an id. A service answers it only if
it implements `remove_without_id`; otherwise it is a `405`, so a request that
lost its id can't reach a method written for one record. Use it for a call that
has no record to name, such as logging out the caller, or for removing several
records at once when the service decides which. Hooks run as for any
`remove`, with `ctx.id` set to `None`, so hooks registered for `remove` guard
both forms.

When it removes several records, apply `params.scope()` and don't use
`params.query` as it comes: the query string is parsed but not checked
against a spec. Ignore it, or read it with `params.list_query(&spec)` so a
client can only narrow what is removed. Which form runs is decided by `ctx.id`
when the method is called, so a hook that clears the id turns a one-record
`remove` into this one.

```rust
use std::sync::Mutex;

use serde_json::{Value, json};
use steelhook::{App, Error, Params, Result, Service};

/// Signed-in devices by user, as `(user, device)`.
struct Devices(Mutex<Vec<(String, String)>>);

impl Service for Devices {
    type Id = String;
    type Item = Value;
    type Create = Value;
    type Patch = Value;

    /// `DELETE /devices/<device>`: sign out one device.
    async fn remove(&self, id: String, _params: &Params) -> Result<Value> {
        let mut devices = self.0.lock().unwrap();
        let before = devices.len();
        devices.retain(|(_, device)| *device != id);
        if devices.len() == before {
            return Err(Error::not_found("No such device"));
        }
        Ok(json!({ "removed": 1 }))
    }

    /// `DELETE /devices`: sign out every device of the caller.
    async fn remove_without_id(&self, params: &Params) -> Result<Value> {
        let user = params.header("x-user").ok_or_else(|| Error::not_authenticated("Not authenticated"))?;
        let mut devices = self.0.lock().unwrap();
        let before = devices.len();
        devices.retain(|(owner, _)| owner != user);
        Ok(json!({ "removed": before - devices.len() }))
    }
}

let devices = Devices(Mutex::new(vec![("ada".into(), "phone".into()), ("ada".into(), "laptop".into())]));
let app = App::builder().service("devices", devices).build();
let _router = app.router();
```

From server code it is `app.service("devices").remove_without_id(params)`, or
the same method on a typed handle. An endpoint registers it with
`.remove_without_id(|state, params| ...)`, apart from `.remove`.

## Custom methods

A custom method is a closure that gets the service, the request body
deserialized into the type it names, and the params. It may return anything
that serializes. Add it with `service_with`:

```rust
use std::sync::{Arc, Mutex};

use serde::Deserialize;
use serde_json::{Value, json};
use steelhook::{App, Params, Service};

#[derive(Default)]
struct Counter(Mutex<i64>);

impl Service for Counter {
    type Id = String;
    type Item = Value;
    type Create = Value;
    type Patch = Value;
}

#[derive(Deserialize)]
struct AddInput {
    by: i64,
}

#[tokio::main]
async fn main() {
    let app = App::builder()
        .service_with("counter", Counter::default(), |s| {
            s.method("add", |counter: Arc<Counter>, input: AddInput, _params| async move {
                let mut value = counter.0.lock().unwrap();
                *value += input.by;
                Ok(*value)
            })
        })
        .build();

    // Over REST this is `POST /counter/add` with the body `{"by": 2}`.
    let value = app.service("counter").method("add", json!({ "by": 2 }), Params::internal()).await.unwrap();
    assert_eq!(value, 2);
}
```

A method name is made of ASCII letters, digits, `_` and `-`, and can't be one
of the five standard names. Hooks select custom methods by name like any other
method.

Over REST a custom method is `POST /<path>/<name>`, with no id in the path. A
method that works on one record takes the id in its body, such as
`{"id": "1", "by": 2}`. `POST /counter/1` is a call of a custom method named
`1`, which the service doesn't have, so it is a `405`.

## Endpoints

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

The closures get the endpoint's state as an `Arc`. An endpoint's `find`
doesn't page for you: read the `ListQuery` from the params and keep the list
bounded yourself.

## Calling services from server code

Server code calls a service through its hooks with `app.service(path)`. The
handle takes and returns JSON:

```rust
use serde_json::{Value, json};
use steelhook::{App, Params, Result, Service};

struct Echo;

impl Service for Echo {
    type Id = String;
    type Item = Value;
    type Create = Value;
    type Patch = Value;

    async fn create(&self, data: Value, _params: &Params) -> Result<Value> {
        Ok(json!({ "echo": data }))
    }
}

#[tokio::main]
async fn main() {
    let app = App::builder().service("echo", Echo).build();

    let answer = app.service("echo").create(json!("hello"), Params::internal()).await.unwrap();
    assert_eq!(answer, json!({ "echo": "hello" }));

    // Methods the service doesn't have fail the same way as over REST.
    let error = app.service("echo").find(Params::internal()).await.unwrap_err();
    assert_eq!(error.status(), 405);
}
```

`Params::internal()` marks the call as coming from the server, which hooks
such as authentication trust. Inside a service or a hook, `params.app()` is
the app that is running the call, so one service can call another. The app
sets it, so it is `None` when code such as a unit test calls a method on the
service value directly (`Echo.create(data, &params)`) instead of through
`app.service(...)`. Passing the call's own params on, instead of
`Params::internal()`, keeps the caller's identity and
[scope](queries.md#scopes) for the nested call.

### Typed calls

`app.typed::<Todos>("todos")?` checks that the service at `todos` is a `Todos`
and returns a handle that takes and returns the service's own `Id`, `Create`,
`Patch` and `Item` types:

```rust
use steelhook::{App, Params, Result, Service};

struct Numbers;

impl Service for Numbers {
    type Id = u32;
    type Item = u32;
    type Create = u32;
    type Patch = u32;

    async fn get(&self, id: u32, _params: &Params) -> Result<u32> {
        Ok(id * 2)
    }
}

#[tokio::main]
async fn main() {
    let app = App::builder().service("numbers", Numbers).build();
    let numbers = app.typed::<Numbers>("numbers").unwrap();
    assert_eq!(numbers.get(21, Params::internal()).await.unwrap(), 42);
}
```

Typed calls run the hooks too, so data and results still go through JSON:
`Create` and `Patch` must be `Serialize` and `Item` `DeserializeOwned`. Custom
methods have no typed form and are called through `typed.untyped()`. Endpoints
have no service type and can't be called this way.

## Without REST

The REST transport sits behind the `rest` cargo feature, which is on by
default. With `default-features = false`, `steelhook` has no axum dependency,
and calls run through `app.service(...)` or `App::execute`.
