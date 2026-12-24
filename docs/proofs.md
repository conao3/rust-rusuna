# What is proved

The Lean definitions and theorems are in `src/compiler.rs`. Each theorem is universally
quantified over its Lean inputs.
[PROOFS.md](../PROOFS.md) lists the exact statements and their classification.
The permission statements concern successful resolution with a schema and session.
REST data sources, including role visibility, row and column permissions,
template rendering, and upstream execution, are outside the Lean proofs.

Properties:

| Theorem | Statement |
|---|---|
| `run_params`, `compile_params`, `resolve_values` | Parameters follow document order: the arguments of a native query root in the order of their markers, then the filter values, with each scan's bound permission values after its user filter. |
| `runWrite_params`, `emitWrite_params` | The parameters of a write statement are the values of its plan in the order of the SQL text: the inserted or updated values, the conflict update, the row condition, the permission checks and the filters of `returning`. |
| `compile_erase` | Resolved plans that differ only in their query or session-derived values produce the same SQL text. |
| `placeholders_numbered`, `slots_numbered` | The placeholders are `$1` … `$n`, in the order of the parameters. |
| `unquote_quote`, `unquote_quoteChars` | `unquoteChars`, a reader of a double-quoted identifier written after PostgreSQL's lexical rules, reads a quoted name back as the name and stops at its closing quote. |
| `unquote_quoteString`, `unquote_quoteStringChars` | Reading a quoted string literal returns the original string and stops at the closing quote. |
| `resolve_declared` | Every scan in the plan, including relationship predicates inside `EXISTS`, reads a declared type: a table scan its declared SQL table, a native query or function scan a text equal to the declared statement or call (of the type or of a root field returning it) once the values are erased. |
| `resolveOrder_error` | Every ordering failure reports `unknownField` with the table name and the first order field for which `findColumn` returns `none`. |
| `distinct_iff` | The check for repeated aliases accepts exactly the lists without duplicates. |
| `resolve_scan_conditions`, `resolve_tables` | Every non-admin scan, including scans inside permission predicates, contains the bound condition of that role and has a permission definition. |
| `resolve_columns` | User column references in selections, filters, ordering and aggregates belong to the role's visible columns; join keys and policy columns are excluded. |
| `resolve_limits`, `capLimit_cap`, `capLimit_user`, `capLimit_choice` | For a non-admin role whose permission has a `limit`, every list root, array relationship and aggregate `nodes` list of the plan has a limit of at most that value. The applied limit is at most the permission's and the query's and equals one of them. |

`compile_erase` erases `Value` operands, including bound session operands. It doesn't
erase pagination, `_is_null` flags, names, role choices or permission syntax.

Conditions written a second time, as an equivalence next to the definition:

| Theorem | Statement |
|---|---|
| `aliasValid_iff`, `selectionValid_iff` | An accepted selection isn't empty, has at most 1000 fields, and its aliases are distinct, not empty, not `%` and at most 63 bytes long. |
| `relationValid_iff` | An accepted relationship has as many columns as references, and at least one. |
| `lateralScan_object`, `lateralScan_array`, `lateralScan_aggregate`, `lateralScan_limit` | The scan of an object relationship has the limit 1 and the conditions of the relationship; array and aggregate scans are unchanged. |
| `scalarValid_iff`, `membershipValid_iff` | Comparison values are non-null and finite, and membership lists respect their size bound. |
| `predicateEq_iff`, `predicatesEq_iff`, `hasConjunct_iff` | Structural expression equality and immediate conjunct membership have their stated meanings. |
| `appendCondition_exact`, `addPermission_condition` | The inserted scan is exactly the original scan with the requested role condition appended; binding errors are preserved. |
| `limitScan_exact`, `listScan_array`, `listScan_other`, `limitNodes_limit`, `listChildren_limits`, `listChildren_other` | A row limit is applied to the scan of a list and the `nodes` of an aggregate, and nothing else changes. |
| `sourceToks_table`, `sourceToks_tokens`, `sourceFits_iff`, `sourceDeclared_iff`, `tableBodies_iff` | A scan emits its table or the tokens of its statement or call, and the declaration check accepts exactly the declared table, statement or call of the type or of a root field returning it, with the values erased. |
| `namedToks_pair`, `namedToks_single`, `callToks_exact` | A function call names each argument and passes its value as a parameter, in the declared order. |
| `argumentValid_iff`, `acceptsArguments_iff`, `resolveSource_exact` | Root arguments are accepted when their names are the declared ones in order and no value is a nonfinite float; the statement is then filled with them. |
| `resolveWrite_permissions`, `resolveWrite_user_columns` | Aborting checks, operation row conditions and authorized writes; user columns exclude presets. |
| `resolveWrite_declared`, `resolveWrite_tables` | Physical write targets are declared and have the requested operation permission. |
| `resolveWrite_returning_conditions` | Relationship and predicate scans in returning carry their read permission conditions. |
| `resolveSelection_accepts`, `runSelection_accepts` | Pre-permission resolution and compilation succeed exactly when the Boolean `acceptsSelection` accepts the schema and selection. |
| `resolve_accepts`, `run_accepts` | For a role and session, resolution and compilation succeed exactly when the raw plan of the visible schema exists and `queryAuthorized` holds: declared sources, resolvable role conditions, role conditions inside permission relationships, and visible columns. |

[leanassay](https://github.com/conao3/lean-leanassay/tree/da091b2d76c449ecb2894de1e7f9650c5a2edb0f) checks which theorems rule out
broken implementations: the audit covers forty-two functions, with 266 mutations, 194 killed,
11 equivalent on the sampled inputs, 61 stillborn, zero holes, zero untested and zero timed out.
There are fifteen independent properties (twenty-seven principal theorem statements), thirty-eight
restated conditions and zero variable-free checks. The executable audit checks full
scan equalities as well as their limit projection. AGENTS.md lists the functions it covers and the ones it doesn't.

The permission insertion audit has the following table (`✗` means a theorem refuted
the mutation):

| Mutation | `appendCondition_exact` | `addPermission_condition` |
|---|---|---|
| `appendCondition := fun _ _ => default` | ✗ | ✗ |
| `appendCondition := fun x _ => x` | ✗ | ✗ |
| `addPermission := fun _ _ _ => default` | - | ✗ |

Replacing the requested role with `"other"` isn't generated by the pinned mutator.
A manual mutation failed both the insertion and parameter-preservation proofs.

`make survey` examines functions outside that audit with the boundary theorems:

| Group | Functions | Mutations | Killed | Holes | Equivalent on sampled inputs | Untested | Timed out | Stillborn |
|---|---|---|---|---|---|---|---|---|
| SQL emission | 8 | 180 | 26 | 101 | 2 | 0 | 0 | 51 |
| Selection resolution | 2 | 139 | 34 | 16 | 33 | 0 | 0 | 56 |
| Permission resolution | 3 | 2 | 1 | 0 | 1 | 0 | 0 | 0 |
| Write emission | 3 | 92 | 22 | 57 | 10 | 0 | 0 | 3 |
| Write resolution | 3 | 57 | 1 | 20 | 32 | 0 | 0 | 4 |
| Total | 19 | 470 | 84 | 194 | 78 | 0 | 0 | 114 |

The survey uses 1000 samples and a 30-second deadline per mutation. Timeouts are
unresolved and depend on machine load. Equivalent means equal outputs on the sampled
inputs; untested means an output comparison couldn't be performed. Stillborn
mutations fail to typecheck or raise an error when run. The holes concern SQL text, the error a
rejected input reports and the acceptance of write inputs; the tests cover these by example.

Outside the proofs:

- What PostgreSQL returns. The row permission theorem proves that each `Scan` contains
  its role condition as an expression in the plan. It doesn't interpret SQL execution,
  or prove that the expression represents the application author's intended policy.
  Differential tests compare PostgreSQL results with Hasura-generated statements.
- Which error a rejected input reports, apart from `resolveOrder_error`, and the acceptance
  of write inputs. Tests cover these cases by example.
- leanfran, which translates the Lean definitions to the Rust that runs. The tests run
  the generated Rust.
- `src/lib.rs`, which converts public Rust types to Lean types and back; SDL parsing,
  role-specific SDL rendering and scalar type checking in `src/graphql/`; authentication
  and construction of the session by the caller.
- The `postgres`, `graphql` and `routes` modules in `rusuna-server`: parameter encoding,
  the dynamic schema, the selection hand-off, transactions, HTTP and WebSocket. The HTTP
  tests cover them.
- The row limits inside a mutation's `returning`. `resolve_limits` concerns query plans; the
  mutation fixtures of a limited role test `returning`.
- The multiplexed subscription statement. `rusuna_server::postgres` rewrites the placeholders of the
  SQL text in Rust; `placeholders_numbered` fixes what it expects, and a test runs the
  rewritten statement of every admin and permission fixture against its single statements.
- `unquoteChars` as a description of PostgreSQL's reader.
- The statements of native queries and the functions of `@function`. They are trusted input of
  the schema author; the proofs show that their text and calls reach the SQL as declared and
  their arguments only as parameters, not what PostgreSQL computes from them.
- The `events` module: the trigger function, the claim and lease statements, cron occurrences
  and webhook delivery. The tests in `crates/rusuna-server/tests/events.rs` cover them on PostgreSQL.
