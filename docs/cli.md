# CLI

```sh
nix run . -- schema import-openapi crates/rusuna-cli/tests/fixtures/openapi/petstore.yaml --source petstore --role reader
nix run . -- schema import-wsdl crates/rusuna-cli/tests/fixtures/wsdl/country.wsdl --source countryinfo --role anonymous --query '*'
nix run . -- schema check-sdl --schema file://tests/fixtures/schema.graphql
nix run . -- schema expand-sdl --role admin --schema file://tests/fixtures/schema.graphql --output text
nix run . -- query compile-sql --role admin --schema file://tests/fixtures/schema.graphql --query file://tests/fixtures/queries/a.graphql
nix run . -- query compile-sql --role user --session '{"user_id":3}' --schema file://tests/fixtures/permissions.graphql --query '{ article { id } }'
nix run . -- events generate-migration --triggers file://crates/rusuna-cli/tests/fixtures/events.json --output text
```

`rusuna-cli` installs the binary `rusuna`. Values beginning with `file://` are read from
files, including `file:///dev/stdin`. `query compile-sql` accepts `--operation-name` and
`--variables` and `--session` (JSON objects or files). `schema expand-sdl` and
`query compile-sql` require `--role`. `events generate-migration` takes `--triggers`, a
JSON array of event triggers (default `[]`, the tables and the function only). Global options are `--output json|text|table`
(default `text` for `import-openapi` and `import-wsdl`, `json` otherwise), `--debug`, `--no-debug` and `--version`. Each command level has `help`.
JSON keys are `Sdl`, `Sql` (the migration), or `Fields` containing `ResponseKey`,
`Mutation`, `Sql` and `Params`. `Mutation` is true for a mutation root field: run all
fields of such a document in order in one transaction and roll it back on an error. Text
expansion and the migration are raw text; query text is tab-separated and table output adds column names.
Exit codes are 0 for success, 252 for command syntax or parameter errors, 254 for SDL,
query or event trigger errors (`events generate-migration`), 2 for import errors, and 255
for other failures. Domain and import errors write `{"Error": "..."}` JSON to stderr;
syntax diagnostics go to stderr.

Use `schema check-sdl --schema <mapping>` in a pre-commit check or CI to validate mapping
SDL without a database or upstream services. It reports the available roles in sorted
order, including `admin`: JSON returns a `Roles` array, text prints one role per line,
and table adds a `Role` header. It checks mapping rules, not database objects or
upstream API behavior.

`schema import-openapi <path> --source <name>` reads an OpenAPI 3.0 or 3.1 document
in JSON or YAML and prints raw mapping SDL. Use repeated `--role` flags to grant
access to roles in addition to `admin` and repeated `--include-tag` flags to keep
operations with any of those tags. Configure a `RestSource` with the same name and
the base URL when building the GraphQL schema. The SDL begins with a list of
skipped operations and parameters when applicable. A successful response uses the
`application/json` schema if present, otherwise a schema from a `+json` media type.
An `integer` with `format: int64` becomes `ID` in responses, since a GraphQL `Int` has 32
bits; parameters and request bodies keep `Int`, so requests still send JSON numbers.
Import errors exit with code 2.
The Petstore fixture comes from the [OpenAPI Initiative's Petstore example](https://github.com/OAI/OpenAPI-Specification/blob/main/_archive_/schemas/v3.0/pass/petstore.yaml).

`schema import-wsdl <path> --source <name>` reads a WSDL 1.1 file and prints raw
mapping SDL for its document/literal operations. Save any WSDL imports and XSD
imports or includes at their local relative paths. The imported files must be inside the
directory of the WSDL file, after symbolic links are resolved; `--import-root <directory>`
allows another directory, for documents that import from `../`. XML is limited to 128 levels
of nesting and DOCTYPE declarations are rejected. The header lists the selected
port, SOAP version, endpoint, and any skipped operations. The importer prefers
SOAP 1.1, falls back to SOAP 1.2, and accepts `--port <name>` to select a port.
Use the header's endpoint and version to register a matching `SoapSource`.
Repeat `--role` to grant access to roles in addition to `admin`. Import errors
exit with code 2.

Operation names beginning with `get`, `list`, `find`, `search`, `query`,
`read`, `fetch`, `check`, `count`, `is`, `has`, `retrieve`, or `lookup`
become queries when the prefix ends at a camel-case word boundary, a digit, a
separator (`_`, `-`, or `.`), or the end of the name. Prefix matching ignores
case.
For example, `CheckVat` and `isPrime` become queries and `IssueInvoice`
becomes a mutation. Use `--query '*'` to treat every operation as a query, or
override individual operations with repeated `--query Name` or `--mutation Name`
flags. Exact, case-sensitive names take priority over wildcards. Mutation takes
priority when both flags match with equal specificity.

For document/literal bindings, the importer unfolds a wrapped request into arguments and a wrapped response with one element into its result. Bare operations expose the bound SOAP body parts. For rpc/literal and rpc/encoded bindings, the importer uses the `soap:body` namespace and selected message parts. A single response part becomes the result. Multiple response parts become fields of a response object. Encoded XSD restrictions of the SOAP Encoding `Array` type use `wsdl:arrayType` to determine the list item type.

When the binding declares SOAP headers, the generated comment identifies the operations and points to `SoapSource::soap_header`. Configure the required request headers in Rust. The skipped-operation header records MIME bindings and any operation whose types cannot be mapped, with the reason. XSD types are generated as needed for input and output, with distinct mappings when a type is used under different element namespaces.
