# Hooks

A hook is code that runs around service methods. Whatever cuts across
services goes in a hook instead of being repeated in each method:
authentication, permissions, validation, transactions, logging, reshaping
results.

Hooks are registered for the whole app with `AppBuilder::hooks`, or for one
service or endpoint inside `service_with` and `endpoint`.

## The four kinds

| Kind | Runs | Typical use |
|---|---|---|
| `before` | Before the method | Authenticate, validate, restrict the call |
| `after` | After the method succeeded | Reshape or trim the result |
| `around` | Around everything inside it, and sees how it ended | Timing, transactions, retries |
| `error` | When something inside it failed | Report, replace or recover from the error |

A before, after or error hook is a type that implements `Hook`, or a closure
wrapped in `hook_fn`. An around hook implements `AroundHook`, or is a closure
wrapped in `around_fn`, and calls `next.run(ctx)` to run what is inside it.

```rust
use serde_json::{Value, json};
use steelhook::{App, AroundHook, Error, Hook, HookContext, Hooks, Next, Params, Result, Service, hook_fn};

struct Users;

impl Service for Users {
    type Id = String;
    type Item = Value;
    type Create = Value;
    type Patch = Value;

    async fn create(&self, data: Value, _params: &Params) -> Result<Value> {
        Ok(data)
    }
}

/// A before hook: refuses a user without an email address.
struct RequireEmail;

impl Hook for RequireEmail {
    async fn run(&self, ctx: &mut HookContext) -> Result<()> {
        let has_email = ctx.data.as_ref().is_some_and(|data| data["email"].is_string());
        if !has_email {
            return Err(Error::unprocessable("A user needs an email address"));
        }
        Ok(())
    }
}

/// An around hook: times the call, whether it succeeds or fails.
struct Timing;

impl AroundHook for Timing {
    async fn run(&self, ctx: &mut HookContext, next: Next) -> Result<()> {
        let started = std::time::Instant::now();
        let outcome = next.run(ctx).await;
        println!("{} {} took {:?}", ctx.path(), ctx.method(), started.elapsed());
        outcome
    }
}

#[tokio::main]
async fn main() {
    // An after hook from a closure: the password never leaves the server.
    let hide_password = hook_fn(|ctx| {
        Box::pin(async move {
            if let Some(Value::Object(user)) = ctx.result.as_mut() {
                user.remove("password");
            }
            Ok(())
        })
    });

    let app = App::builder()
        .hooks(Hooks::new().around(Timing)) // every service
        .service_with("users", Users, |s| {
            s.hooks(Hooks::new().before_on(["create", "patch"], RequireEmail).after(hide_password))
        })
        .build();
    let users = app.service("users");

    let error = users.create(json!({ "name": "Ada" }), Params::internal()).await.unwrap_err();
    assert_eq!(error.status(), 422);

    let ada = json!({ "email": "ada@example.com", "password": "secret" });
    let user = users.create(ada, Params::internal()).await.unwrap();
    assert_eq!(user, json!({ "email": "ada@example.com" }));
}
```

## Choosing methods

Each kind comes in three forms:

- `before(hook)` runs for every method.
- `before_on(["create", "patch"], hook)` runs for the methods listed.
- `before_except(["find", "get"], hook)` runs for every method but those
  listed, including custom methods added later.

The same goes for `after`, `around` and `error`.

Method names are checked when the app is built. A name that is neither a
standard method nor a custom method of the service (for app hooks, of any
service) panics at startup, so a typo can't leave a method unguarded.

## The hook context

A hook gets the `HookContext` of the call:

| | |
|---|---|
| `ctx.app()`, `ctx.path()`, `ctx.method()` | The app, the service path and the method. Fixed for the call. |
| `ctx.id` | The id, for `get`, `patch` and `remove`; `None` for a `remove` without an id |
| `ctx.data` | The request body as JSON, for `create`, `patch` and custom methods. `ctx.data_as::<T>()` deserializes it. |
| `ctx.params` | The query, headers, the caller's scope and typed values added by hooks |
| `ctx.result` | The result as JSON, once the method ran. `ctx.result_as::<T>()` and `ctx.set_result(&value)` read and write it typed. |
| `ctx.error` | The error, while error hooks run |
| `ctx.status`, `ctx.response_headers` | A status other than the default and extra headers for the REST response |

Hooks hand values to later hooks and to the service through the params:
`ctx.params.insert(value)` stores a value by its type, and
`params.get::<T>()` reads it back. An authentication hook stores the caller
this way.

`ctx.params.is_external()` tells a call that came in over a transport from
one made by server code with `Params::internal()`.

Before hooks run before the body is deserialized into the service's `Create`
or `Patch` type or a custom method's input. They see the JSON as it came, which
may not fit that type at all, and an error from a before hook wins over the
`400` the body would get for not fitting.

## Fields the server sets

A hook that writes server-owned fields into the body, such as the owner or the
tenant of a new record, must refuse a body that isn't a JSON object. Serde
reads a struct from a JSON array as well, field by field in order, so a hook
that only stamps objects lets `["text", "mallory"]` through with the client's
own owner in it.

```rust
use serde::Deserialize;
use serde_json::{Value, json};
use steelhook::{App, Error, Hooks, Params, Result, Service, hook_fn};

#[derive(Deserialize)]
struct NewNote {
    text: String,
    owner: String,
}

struct Notes;

impl Service for Notes {
    type Id = String;
    type Item = Value;
    type Create = NewNote;
    type Patch = Value;

    async fn create(&self, data: NewNote, _params: &Params) -> Result<Value> {
        Ok(json!({ "text": data.text, "owner": data.owner }))
    }
}

#[tokio::main]
async fn main() {
    let set_owner = hook_fn(|ctx| {
        Box::pin(async move {
            // Anything but an object is refused, not passed on unstamped.
            let Some(Value::Object(data)) = ctx.data.as_mut() else {
                return Err(Error::bad_request("The body must be a JSON object"));
            };
            data.insert("owner".into(), json!("ada")); // the caller, from your authentication
            Ok(())
        })
    });

    let app = App::builder()
        .service_with("notes", Notes, |s| s.hooks(Hooks::new().before_on(["create"], set_owner)))
        .build();
    let notes = app.service("notes");

    let note = notes.create(json!({ "text": "hi", "owner": "mallory" }), Params::internal()).await.unwrap();
    assert_eq!(note["owner"], "ada");

    let error = notes.create(json!(["hi", "mallory"]), Params::internal()).await.unwrap_err();
    assert_eq!(error.status(), 400);
}
```

The same goes for a `patch` hook, and for a hook that removes fields a client
may not set.

## Order

For each call the hooks nest like this, outermost first:

```text
app error hooks
  app around hooks
    service error hooks
      service around hooks
        before hooks (app, then service) -> method -> after hooks (service, then app)
```

- `around` hooks run in the order they were added. Each decides when to call
  `next.run(ctx)` and sees its outcome.
- `before` hooks run app hooks first, then the service's.
- `after` hooks run the service's first, then the app's.
- `error` hooks run when anything inside them failed, with `ctx.error` set. A
  service's error hooks see failures of its around, before and after hooks and
  of the method. App error hooks see every failure, including one in an app
  around hook.

## Methods a service doesn't have

A call to a method the service doesn't have runs the hooks like any other and
fails with a `405` where the method would run. This includes a custom method
it lacks, `PATCH /todos/1` without `patch`, and `DELETE /todos` on a service
without `remove_without_id`: an unauthenticated request there gets the
authentication hook's `401`, not the `405`. Before hooks for `remove` can see
`ctx.id` set to `None` (from `DELETE /todos`), so check it rather than unwrap
it.

## Answering without the method

A before hook that sets a result skips the service method. The remaining
before hooks and the after hooks still run.

## Recovering from errors

An error hook that takes the error out of `ctx.error` turns the call into a
success, with `ctx.result`, for everything outside it. One that returns `Err`
replaces the error. All error hooks of a level run, even after one of them has
recovered.

```rust
use std::sync::Arc;

use serde_json::json;
use steelhook::{App, Error, Hooks, Params, hook_fn};

#[tokio::main]
async fn main() {
    // A before hook that answers by itself.
    let known_answer = hook_fn(|ctx| {
        Box::pin(async move {
            if ctx.id.as_deref() == Some("answer") {
                ctx.set_result(&42)?;
            }
            Ok(())
        })
    });

    // An error hook that recovers from a `503`.
    let fallback = hook_fn(|ctx| {
        Box::pin(async move {
            if ctx.error.as_ref().is_some_and(|error| error.status() == 503) {
                ctx.error = None;
                ctx.set_result(&json!({ "unavailable": true }))?;
            }
            Ok(())
        })
    });

    let app = App::builder()
        .endpoint("doubles", (), |e| {
            e.get(|_state: Arc<()>, id: String, _params| async move {
                match id.parse::<i64>() {
                    Ok(number) => Ok(json!(number * 2)),
                    Err(_) => Err(Error::unavailable("Can't double that")),
                }
            })
            .hooks(Hooks::new().before(known_answer).error(fallback))
        })
        .build();
    let doubles = app.service("doubles");

    assert_eq!(doubles.get("21", Params::internal()).await.unwrap(), 42);
    assert_eq!(doubles.get("answer", Params::internal()).await.unwrap(), 42); // the method didn't run
    assert_eq!(doubles.get("oops", Params::internal()).await.unwrap(), json!({ "unavailable": true }));
}
```

## Hooks that ship with SteelHook

- `steelhook-auth`: `auth.hook(&["jwt"])` requires an authenticated caller.
  See [Authentication](authentication.md).
- `steelhook-mongodb`: `TransactionHook` keeps a MongoDB transaction for the
  length of a call. See [MongoDB](mongodb.md).
