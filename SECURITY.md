# Security policy

## Supported versions

Security fixes are released for the latest minor version of `rusuna` and `rusuna-server`.

## Reporting a vulnerability

Report a vulnerability with GitHub's private reporting:
<https://github.com/conao3/rust-rusuna/security/advisories/new>. Don't open a public issue.
Include the version, the mapping SDL and request that show the problem, and what a client
can read, change or stop with it.

## Scope

Vulnerabilities include a request that reads or writes rows, columns or operations its role
isn't permitted, a value that reaches SQL as text instead of a parameter, and an error that
shows database or network details to a role that shouldn't receive them.

The mapping SDL, the statements of native queries, the functions of `@function` and the
configuration in Rust are trusted input. Authentication, the choice of the role, rate limits
and the size limit of request bodies belong to the application; see
[docs/server.md](docs/server.md#authentication-and-other-duties-of-the-caller).
