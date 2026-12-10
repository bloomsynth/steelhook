# SteelHook guides

New to SteelHook? Start with the [quick start](../README.md#quick-start), then
[Getting started](getting-started.md).

| Guide | What it covers |
|---|---|
| [Getting started](getting-started.md) | A first app, step by step: search and paging, a custom method, hooks, API keys and a test |
| [Services](services.md) | The `Service` trait, custom methods, endpoints, calling services from server code |
| [Queries](queries.md) | The URL query syntax, `QuerySpec`, field types, page limits and scopes |
| [Hooks](hooks.md) | The four kinds of hooks, choosing methods, the hook context and the order hooks run in |
| [REST](rest.md) | Routes, status codes, serving with axum, larger routers and changing the format |
| [Errors](errors.md) | Error types, what clients see and server errors |
| [Authentication](authentication.md) | Tokens, API keys, OAuth, logging in and out |
| [MongoDB](mongodb.md) | Lists, lookups by id, transactions, error mapping and JSON |
| [Testing](testing.md) | Testing a service, a call through the hooks and REST routes |

Two complete apps are in the repository: [`examples/notes`](../examples/notes),
which the getting started guide builds, and [`examples/todos`](../examples/todos),
which filters and sorts a list kept in memory.

The code in these guides is compiled and run with the test suite, so it
matches the version of SteelHook it sits next to.
