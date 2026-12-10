# Security policy

## Reporting a vulnerability

Please report security problems privately, not in a public issue.

Use GitHub's private vulnerability reporting: on the repository's
[Security tab](https://github.com/bloomsynth/steelhook/security), choose
**Report a vulnerability**. The report is visible only to you and the
maintainers.

A good report says which crate and version (or commit) is affected, what an
attacker can do, and how to reproduce it, ideally with a small piece of code.

## What to expect

A maintainer will confirm the report, work on a fix with you in the private
advisory, and credit you in the advisory when the fix is released, unless you
prefer otherwise.

## Supported versions

SteelHook is in early development (0.x). Security fixes go into the latest
version on the `main` branch.

## Scope

In scope are the crates in this repository: `steelhook`, `steelhook-auth` and
`steelhook-mongodb`. Problems that matter most are the ones that get past the
framework's own guardrails, for example:

- a query that reads or filters on a field the `QuerySpec` doesn't allow, or
  that widens a scope set with `Params::restrict`;
- a token or API key that is accepted when it should be refused;
- an error response that shows the source of a server error.

The example apps are for learning and are not meant to be deployed as they
are.
