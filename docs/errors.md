# Errors

Every method, hook and helper in SteelHook returns `steelhook::Result<T>`,
whose error is `steelhook::Error`: an HTTP status, a stable name and a message
for the client.

```rust
use serde_json::json;
use steelhook::Error;

let error = Error::not_found("No such todo");
assert_eq!(error.status(), 404);
assert_eq!(error.to_json(), json!({ "name": "NotFound", "message": "No such todo", "status": 404 }));

// Details for the client: `data` for anything, `errors` for problems per field.
let error = Error::unprocessable("The todo is not valid").with_errors(json!({ "title": "Must not be empty" }));
assert_eq!(error.to_json()["errors"]["title"], "Must not be empty");

// An unexpected failure: the client sees a plain 500, the logs get the cause.
let error = Error::internal(std::io::Error::other("disk on fire"));
assert_eq!(error.to_json(), json!({ "name": "InternalError", "message": "Internal server error", "status": 500 }));
assert!(std::error::Error::source(&error).is_some());
```

## What clients see

The default REST format sends an error as its status and this body:

```json
{ "name": "NotFound", "message": "No such todo", "status": 404 }
```

`data` and `errors` are added when the error has them. The source of an error
is never sent. The name is stable, so clients can match on it instead of on
the message. An app that needs another shape implements
[`rest::Format`](rest.md#changing-the-format).

## Constructors

| Constructor | Status | Name |
|---|---|---|
| `Error::bad_request` | 400 | `BadRequest` |
| `Error::not_authenticated` | 401 | `NotAuthenticated` |
| `Error::payment_required` | 402 | `PaymentRequired` |
| `Error::forbidden` | 403 | `Forbidden` |
| `Error::not_found` | 404 | `NotFound` |
| `Error::method_not_allowed` | 405 | `MethodNotAllowed` |
| `Error::not_acceptable` | 406 | `NotAcceptable` |
| `Error::timeout` | 408 | `Timeout` |
| `Error::conflict` | 409 | `Conflict` |
| `Error::gone` | 410 | `Gone` |
| `Error::length_required` | 411 | `LengthRequired` |
| `Error::payload_too_large` | 413 | `PayloadTooLarge` |
| `Error::unsupported_media_type` | 415 | `UnsupportedMediaType` |
| `Error::unprocessable` | 422 | `Unprocessable` |
| `Error::too_many_requests` | 429 | `TooManyRequests` |
| `Error::general` | 500 | `InternalError` |
| `Error::not_implemented` | 501 | `NotImplemented` |
| `Error::bad_gateway` | 502 | `BadGateway` |
| `Error::unavailable` | 503 | `Unavailable` |

`Error::new(status, name, message)` makes an error with any other status and
name.

## Server errors

For a failure you didn't expect, use `Error::internal(source)`, usually as
`.map_err(Error::internal)?`. The client gets `Internal server error` and
nothing else, and the source stays with the error for the logs.

`Error::general(message)` is a `500` with a message of your own, which the
client does see. `with_source(source)` attaches a cause to any error without
showing it.

The REST transport logs server errors with their source at `error` level and
client errors at `debug`, through `tracing`.

## Errors the framework raises

| When | Status |
|---|---|
| A query uses a field, operator or value the `QuerySpec` doesn't allow | 400 |
| A request body doesn't fit the method's type, or an id doesn't parse | 400 |
| The service doesn't have the method, or the route not the HTTP method | 405 |
| The request body is larger than the limit | 413 |
| The request body isn't sent as JSON | 415 |

`steelhook-auth` answers `401` for missing or refused credentials, and
`steelhook-mongodb` maps a duplicate key or a write conflict to `409` and any
other driver error to a `500` that hides its details.

## Handling errors in hooks

Error hooks see the error in `ctx.error` and can report it, replace it or
recover from it. See [Hooks](hooks.md#recovering-from-errors).
