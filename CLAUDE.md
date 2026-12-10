# SteelHook

An open-source Rust framework: services, hooks, custom methods, typed errors, URL list queries and a REST transport on axum. Licensed MIT OR Apache-2.0.

## Rules

- **Standalone.** This repo knows nothing about any application built on it: no app names, domains, field names, fixtures or business logic from users of the framework. Defaults are neutral and configurable. Wire formats of other frameworks (error bodies, method headers, query quirks) belong in the app as a `rest::Format`. The README may say "inspired by Feathers.js patterns"; SteelHook is not a Feathers port.
- **No private links** in code, docs, commits or PR descriptions.
- **No database abstraction.** Services use native drivers (`mongodb`, later `sqlx`). Database crates only turn a validated `ListQuery` into a filter, own connections and transactions, and map errors. Don't add a generic adapter or ORM.
- Client-facing guardrails stay in the framework: allow-listed query fields, page limits, typed coercion, server filters joined with `$and` so clients can't widen them, 5xx errors that hide their source.

## Layout

- `crates/steelhook`: `Service` trait, endpoints (`endpoint.rs`: closures with any result shape), `App` builder, typed handles (`typed.rs`), hooks (`hooks.rs` documents the order), `Error`, `Params` with its server-made scope (`restrict`), `Timestamp`, `query/` (bracket query string parser and `ListQuery`/`QuerySpec` with separate filter/sort/select grants), and behind the default `rest` feature `rest.rs` (`Rest`: axum router, `Format`, body limit) and `testing.rs` (`TestClient`). Other crates depend on it with `default-features = false`.
- `crates/steelhook-mongodb`: `filter_document` (scope, base and client filter under `$and`), `scope_filter` (scope for id lookups), `find_options`, `paginate` (optional totals), `Transaction`/`TransactionHook`/`run_transaction`, `mongo_error` (409 for duplicate keys and write conflicts), `plain_json`
- `crates/steelhook-auth`: `Jwt` (HS256/384/512, minimum secret lengths, `typ` check, rotation, `TokenError`), strategies (`JwtStrategy`, named `ApiKeyStrategy`, `OAuthStrategy` with an audience check), `Authentication::builder` with `AuthenticateHook`, `AuthenticationService`, `AuthFormat` (header and response wire format) and optional `Revocation`
- `examples/todos`: runnable example that filters and sorts a list kept in memory
- `examples/notes`: the app `docs/getting-started.md` builds. A test there fails when a Rust block of that guide is no longer part of its `main.rs`; change the two together
- `docs/`: the guides, listed in `docs/README.md`. Their Rust samples and the README's run as doctests: the core guides through the `guides` module at the end of `crates/steelhook/src/lib.rs`, `authentication.md` through `steelhook-auth` and `mongodb.md` through `steelhook-mongodb`. Samples are complete programs without hidden `#` lines, because GitHub shows them as written
- `assets/`: the logo, mark and icon (SVG), and the icon and cover as PNG. The cover is rendered from `steelhook-cover.html` (the command is at its top); change the HTML and render again rather than editing the PNG. The README banner (`steelhook-banner.png` and `-dark.png`) is rendered the same way from `steelhook-banner.html`; its two lists follow "What you get" in the README
- `ROADMAP.md`: planned work (`steelhook-sql`) and an "Under consideration" list that is not a commitment

## Checks

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo clippy -p steelhook --no-default-features --all-targets -- -D warnings
cargo test -p steelhook --no-default-features
STEELHOOK_MONGODB_URI="mongodb://localhost:27017/?replicaSet=rs0&directConnection=true" cargo test -p steelhook-mongodb
```

MongoDB tests skip without `STEELHOOK_MONGODB_URI` and need a replica set (transactions). CI runs them against a replica set in Docker; locally: `docker run -d -p 27017:27017 mongo:8 --replSet rs0` and `rs.initiate()`. CI also runs `cargo audit`.

MSRV is 1.88 (set by `jsonwebtoken` and `mongodb` 3.7+); CI checks it.

- `bson` 2.x, the `mongodb` driver's default. Moving to `bson` 3 is a breaking change for users.
- `bson::to_document` serializes in human-readable mode, unlike the driver's raw path; don't add serde types whose BSON form depends on `is_human_readable`. Results become plain JSON through `plain_json` instead.
