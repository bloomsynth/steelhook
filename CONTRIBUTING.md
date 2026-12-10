# Contributing to SteelHook

Thank you for helping. Bug reports, questions, documentation fixes and code
are all welcome.

## Reporting a bug or asking a question

Open an issue. For a bug, the smallest piece of code that shows it helps most,
along with what you expected and what happened instead.

Please don't report security problems in an issue. See
[`SECURITY.md`](SECURITY.md).

## Before a larger change

Open an issue first for a new feature or a change in behaviour, so that the
direction is agreed before the work is done. [`ROADMAP.md`](ROADMAP.md) lists
what is planned and what is under consideration.

A few things SteelHook holds to:

- **It stands alone.** The framework knows nothing about any app built on it.
  The wire format of another framework or client belongs in the app, as a
  `rest::Format` or an `AuthFormat`.
- **No database abstraction.** Services use native drivers. Database crates
  only turn a checked `ListQuery` into a filter, own connections and
  transactions, and map errors.
- **Client-facing guardrails stay in the framework**: allow-listed query
  fields, page limits, typed values, scopes a client can't widen, and server
  errors that hide their source.

## Building and testing

You need Rust 1.88 or later.

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
```

`steelhook` also builds without its default `rest` feature:

```sh
cargo clippy -p steelhook --no-default-features --all-targets -- -D warnings
cargo test -p steelhook --no-default-features
```

The MongoDB tests need a replica set, because they use transactions, and are
skipped when `STEELHOOK_MONGODB_URI` is not set:

```sh
docker run -d --name steelhook-mongo -p 27017:27017 mongo:8 --replSet rs0
docker exec steelhook-mongo mongosh --quiet --eval 'rs.initiate()'
STEELHOOK_MONGODB_URI="mongodb://localhost:27017/?replicaSet=rs0&directConnection=true" cargo test -p steelhook-mongodb
```

CI runs all of the above, checks the minimum Rust version and runs
`cargo audit`.

## Documentation

The code in `README.md` and in `docs/` is compiled and run by `cargo test`,
so a change to the API that breaks a guide fails the tests.

- Write samples as complete programs in plain `rust` blocks (`rust,no_run`
  for ones that need a server).
- `docs/getting-started.md` is different: each of its Rust blocks is taken
  from `examples/notes/src/main.rs`, and a test there checks that they still
  match. Change the two together.

## Pull requests

- Keep a pull request to one change, with tests for what it changes.
- Commit messages follow the pattern already in the history, such as
  `fix(auth): refuse tokens without a subject` or `docs: explain scopes`.
- Don't put private links or the names of private projects in code, docs,
  commits or pull request descriptions.

## License

SteelHook is licensed under either of the Apache License, Version 2.0 or the
MIT license, at your option. Unless you state otherwise, any contribution you
submit for inclusion in SteelHook, as defined in the Apache-2.0 license, is
licensed in the same way, without additional terms or conditions.
