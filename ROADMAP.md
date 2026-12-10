# Roadmap

## Planned

- **`steelhook-sql`**: list queries, pagination, transactions and error
  mapping for PostgreSQL and SQLite on top of `sqlx`, in the same way
  `steelhook-mongodb` does for MongoDB.

## Under consideration

These are ideas that may be taken up if they fit the direction of the
project. None of them is committed or scheduled.

- **Real-time transport.** Services would emit events when records change, and
  the events would reach subscribed clients, with a way to decide who
  receives which event. Today calls arrive through REST or from server code
  only. `Provider` is non-exhaustive, so another transport could be added.
- **Route parameters.** Services would be mounted on paths with parameters
  (a todo list under a user, say), and the values would reach the service
  through `Params`. Today service paths are fixed: segments with `{`, `}`,
  `*` or `:` are refused when the app is built. `Params` is non-exhaustive, so
  a field for path values could be added.
- **Password strategy for `steelhook-auth`.** Login with an identifier and a
  password, with password hashing. Today the strategies are JWT, API keys and
  OAuth, and `Strategy` is a public trait, so an app can write its own.
- **Service setup and teardown.** Per-service steps would run when the app
  starts and stops, such as creating indexes or closing connections. Today
  the `Service` trait has only the five standard methods, and apps do such
  work themselves before serving and after it ends.
- **`WWW-Authenticate` on `401` responses.** The header would tell clients
  which authentication scheme to use. Today no response sets it; an app can
  add it in its own `rest::Format`, whose `error` method builds the whole
  response.
