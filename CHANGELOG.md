# Changelog

Changes to SteelHook that a user of the crates would notice are recorded here,
newest first. The three crates share one version number.

While SteelHook is 0.x, a new minor version (0.1 to 0.2) may change the API,
which is how Cargo reads versions below 1.0. Such changes are listed under
"Changed" with what to do about them.

## Unreleased

Version 0.1.0, the first one. It lives on the `main` branch and has not been
published to crates.io: add the crates from Git.

### `steelhook`

- Services: the `Service` trait with `find`, `get`, `create`, `patch` and
  `remove`, custom methods, and `remove` without an id for services that opt
  in. A method a service leaves out answers `405`.
- Endpoints: paths whose methods are closures and may return any serializable
  shape.
- Hooks: `before`, `after`, `around` and `error` hooks for the whole app or
  one service, for every method, the methods listed or all but those listed.
  Method names are checked when the app is built.
- List queries: a bracket query-string parser and `QuerySpec`, which says
  which fields a client may filter, sort and select, with typed values and
  limits on page size, skip and nesting.
- Scopes: `Params::restrict` adds a server-side filter that a client's query
  can't widen.
- Typed errors: `Error` with a status, a stable name and a JSON body. Server
  errors keep their cause for the logs and don't show it to clients.
- Calls from server code through `App::service`, typed handles with
  `TypedService`, and `App::execute`.
- REST on axum behind the `rest` feature (on by default): routes for every
  service, a replaceable `Format` for queries, results and errors, a body
  limit, and `TestClient` for requests without a network.
- `Timestamp`, a UTC instant with millisecond precision that reads and writes
  RFC 3339.

### `steelhook-auth`

- `Jwt`: HS256, HS384 and HS512 tokens with minimum secret lengths, a `typ`
  check and key rotation.
- Strategies: `JwtStrategy`, named `ApiKeyStrategy` and `OAuthStrategy` with
  an audience check. `Strategy` is a public trait.
- `Authentication::builder`, the `authenticate` hook and
  `AuthenticationService` for logging in and out.
- `AuthFormat`, which sets the header and the response an app uses, and
  optional token revocation through the `Revocation` trait.

### `steelhook-mongodb`

- `filter_document` and `find_options` turn a checked `ListQuery` into a
  filter and options for the official driver, with the caller's scope and the
  service's base filter joined under `$and`.
- `scope_filter` for lookups by id, and `paginate` for pages with optional
  totals.
- `Transaction`, `TransactionHook` and `run_transaction`: a transaction that
  lasts one call.
- `mongo_error`, which maps driver errors (`409` for duplicate keys and write
  conflicts).
- `plain_json`, which turns ObjectIds, dates and decimals into plain JSON.
