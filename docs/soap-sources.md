# SOAP data sources

Use `@soap` on query and mutation roots, on fields of REST and SOAP response objects, and on fields of `@table` types. Register each endpoint with `Builder::soap(SoapSource::new(name, url)?)`. SOAP and REST can use the same source name in one schema. Both adapters work with `--no-default-features` for schemas without tables.

The [CountryInfoService schema](../crates/rusuna-server/examples/countryinfo.graphql) shows both a query root and a nested operation. Run the example with SOAP 1.1 or pass `1.2` for SOAP 1.2.

```sh
cargo run -p rusuna-server --no-default-features --features axum,soap --example countryinfo -- 127.0.0.1:3000 1.1
```

Send this query to `http://127.0.0.1:3000/graphql`. The public endpoint uses HTTP.

```graphql
{
  continents { code name }
  japan: country(code: "JP") {
    code
    name
    languages { code name }
    currency { name }
  }
  unknown: country(code: "ZZ") { code }
}
```

- `operation` and `namespace` name the XML operation. `action` sets the quoted SOAP 1.1 `SOAPAction` header or the SOAP 1.2 content type parameter. An empty action is the default.
- `request_bare: true` writes arguments directly in the SOAP body. `response_bare: true` starts result projection at the body. `response_namespace` selects a response wrapper namespace, and `response_empty: true` maps a successful response to null.
- Requests emit child elements in the declaration order of the arguments and input fields. `body` supplies an explicit order and element names. Its templates can reference field arguments, parent scalar fields on nested calls, and session variables. A body element whose entire template is one argument marker uses the argument's GraphQL type and XML mapping. Use `@column(name:)` to rename an argument or input field.
- In literal requests, lists write consecutive elements of the same name. `@xml(item: "entry")` writes a wrapper containing the named entries. An empty list with a wrapper writes an empty wrapper. Omitted values write no element. An explicit null writes an element with `xsi:nil="true"` when `@xml(nillable: true)` applies.
- `@xml(namespace:)` on a field or its named type overrides the inherited element namespace. Child elements start with the operation namespace for `elements: QUALIFIED` and the empty namespace for `elements: UNQUALIFIED`. `@xml(attribute: true)` maps a scalar to an attribute, with the empty namespace by default. `@xml(text: true)` maps a scalar to its enclosing element's text.
- `@xml(type: "{urn:models}Order")` writes an `xsi:type` attribute with a QName bound to `urn:models`. On a literal wrapped list, a field-level `type` applies to the wrapper and the named input type's `type` applies to the entries. Read the lexical QName from a response with `@column(name: "type") @xml(attribute: true, namespace: "http://www.w3.org/2001/XMLSchema-instance")`.
- `response` defaults to `<operation>Response`. `result` follows a path within that element. Output fields use their GraphQL name or `@column(name:)` as the XML local name. Use `ignore_namespaces(true)` for services that vary application element namespaces.
- Repeated elements decode to lists, including a single matching element or an empty list. `@xml(item:)` reads entries from a list wrapper. Use nullable fields to represent the alternatives in an XML Schema choice. `JSON` maps children to keys, repeated children to arrays, and attributes to keys prefixed with `@`. Non-whitespace text on an element with attributes appears under `#text`.
- `@xml(item_namespace:)` overrides the namespace of items inside a list wrapper. `item_nillable` controls whether a null item is written as `xsi:nil`, independently of the wrapper. `@xml(any: true)` maps unmatched XML children to a JSON object. On input, keys are XML child names, arrays repeat child elements, `@name` names an attribute, and `#text` supplies element text.
- `null_when: {path: [...], equals: "..."}` compares text below the result element. `null_fault: [...]` matches SOAP fault code or subcode local names. Both options apply to nullable fields.
- Requests escape inserted values and reject characters outside XML 1.0. Responses support UTF-8, UTF-16, ISO-8859-1, and windows-1252. The decoder rejects DOCTYPE and limits element nesting to 128.
- Faults use the `soap-fault` error code independently of HTTP status. `expose_error_body(true)` includes fault reason and detail. Transport, decoding, and response errors use `soap-source-error`.
- SOAP queries send POST requests and share the REST retry rules for GET. Within a GraphQL request, queries with the same source, URL, HTTP headers, rendered SOAP headers, and body share an upstream response. Each mutation field sends a single POST in document order.
- `schema expand-sdl` preserves `@soap`, `@xml`, and `@soap_header`. `query compile-sql` reports `SoapField` for SOAP queries and mutations.

## RPC and encoded SOAP

Document style is the default. Set `style: RPC` for an operation with explicit message parts. The request wrapper uses `namespace` and the direct part elements are unqualified. Children of a part use the usual `elements` and `@xml(namespace:)` rules. The response uses the configured wrapper name, which defaults to `<operation>Response`. Its direct parts are also unqualified. Rusuna prefers the operation namespace for the response wrapper and accepts a different namespace when `response_namespace` is omitted.

Set `encoded: true` for RPC with SOAP Encoding, in either SOAP version. Each request element receives an `xsi:type`. Rusuna uses the type in `@xml(type:)` when supplied, uses the operation namespace for named input objects, and maps GraphQL scalars to XML Schema types such as `xsd:string`, `xsd:int`, `xsd:double`, `xsd:boolean`, and `xsd:dateTime`. Lists write a SOAP Encoding `Array` with version-specific item type and size attributes. For an encoded list, `@xml(type:)` supplies the item type and `@xml(item:)` can name the item elements.

Encoded responses resolve SOAP 1.1 `href` and `id` or SOAP 1.2 `enc:ref` and `enc:id` throughout the body. Encoded arrays read their children in order regardless of the item names. Reference expansion has a budget of 65,536 element visits, a depth limit of 128, and a byte budget of `max_body_bytes` for copied XML names and content. Invalid references, cycles, and exhausted reference budgets produce `soap-source-error` with reason `unexpected-response`.

## MTOM responses

SOAP 1.1 and 1.2 responses can use `multipart/related` with `type="application/xop+xml"`. Rusuna reads the root part selected by `start`, or the first part when `start` is omitted. Each `xop:Include` supplies the base64 string of the part identified by its percent-decoded `cid:` URI. The same XML charset and fault rules apply to the root part.

The wire response, including attachment bytes and MIME headers, counts toward `max_body_bytes`. The UTF-8 length of the decoded root XML plus the base64 text inserted for each include is subject to the same limit. Rusuna accepts up to 1,024 parts and 16 KiB of headers per part, with `binary`, `8bit`, `7bit`, or `base64` transfer encoding.

## SOAP limitations

- XML signature and encryption
- WS-ReliableMessaging
- WSDL 2.0
- Attachments in requests

## Filtering, relationships, and subscriptions

Use `filter: true` on lists of response objects to add `where`, `order_by`, `limit`, and `offset`. A root also gets a `<field>_aggregate` field. An output type's `@permission` controls its visible fields and applies session-based row filters and row limits to both SOAP and REST results. Aggregate metrics use all matching rows, and the permission limit applies to `nodes`.

SOAP response objects can use `@relation` to read tables and `@remote_relation` to call a remote GraphQL schema. Both SOAP and REST response objects can carry nested `@soap` and `@rest` fields. Use the parent field's GraphQL name in templates and relationship keys. A table field can call SOAP using the scalar columns its role can select, including under aggregate `nodes` and the `returning` of a mutation's last root field.

Set `subscribe: true` on a SOAP query root to poll at `SoapSource::poll_interval` (default 1 second, at least 10 milliseconds). Subscriptions using the same source with matching URLs, HTTP headers, rendered SOAP headers, and XML bodies share a poll. Each subscriber receives changes to its selected, filtered, and permitted result. A subscription that selects a table relationship or a field on a table fails at startup.

## SOAP headers and authentication

Call `SoapSource::soap_header(xml)?` once per fixed header element. Supply its namespace declarations in the XML. Use `{{$session-variable}}` in element text or attribute values to insert XML-escaped session data. A missing or null session variable produces a validation error, as it does with `session_header`.

```rust,ignore
use rusuna_server::graphql::{PasswordType, SoapSource};
use std::time::Duration;

let source = SoapSource::new("orders", "https://example.com/soap")?
    .soap_header(r#"<o:Account xmlns:o="urn:orders">{{$account-id}}</o:Account>"#)?
    .username_token(username, password, PasswordType::Digest)
    .timestamp(Duration::from_secs(60))
    .addressing(true);
```

`username_token` uses the OASIS UsernameToken profile. `PasswordType::Digest` sends a random nonce, a UTC creation time, and the digest for each HTTP attempt. `PasswordType::Text` sends the XML-escaped password. Use an HTTPS endpoint to protect the credentials in transit. `timestamp(ttl)` adds a UTC creation and expiration time in the same `wsse:Security` header. The SOAP version determines the header's `mustUnderstand` value. [OASIS UsernameToken Profile](https://docs.oasis-open.org/wss-m/wss/v1.1.1/os/wss-UsernameTokenProfile-v1.1.1-os.html)

`addressing(true)` sends `To`, `Action`, a fresh UUID `MessageID`, and an anonymous `ReplyTo`. Set a nonempty `action` on every operation using that source. Retries regenerate the nonce, timestamps, and MessageID. Query deduplication, subscription sharing, and pagination loop detection use the stable parts of the request. [WS-Addressing 1.0 SOAP Binding](https://www.w3.org/TR/ws-addr-soap/)

## Batching, pagination, and response metadata

For a nested or table field returning an object, set `batch: {element: "Key", key: "id", max_size: 50}` and place the parent marker in the body, such as `body: {Key: "{{id}}"}`. The named body entry contains a single parent marker. Each request repeats the element at that position for up to `max_size` distinct non-null keys. Rusuna maps result objects back by the scalar `key` field, written as its GraphQL name or its unambiguous XML name. A null parent key resolves to null. A key missing from a successful response resolves to null on a nullable field and raises `unexpected-response` on a non-null field. A failed request produces an error at each affected field.

Paginate a query list with `paginate: {cursor: {next: ["Meta", "Next"], element: "After"}}` or `paginate: {offset: {element: "Skip", size: 50}}`. The cursor path starts at the response wrapper, or at the SOAP body for `response_bare: true`. A missing, nil, or empty cursor ends the list. Offset starts at zero and stops when the response contains fewer elements than `size`. Both modes stop before repeating a request or after `max_pages` (default 10, maximum 1000). Filtering and permissions apply after the pages are joined.

A generated page value replaces the matching entry in an explicit `body`, or the matching XML element in the declared arguments when `body` is omitted. If neither provides a slot, the page element follows the other request elements. For cursor pagination, the first request uses the declared body or argument value. An explicit entry such as `body: {First: "a", After: null, Last: "b"}` omits the cursor in the first request and reserves its position for later pages.

On an object returned directly by `@soap`, `@response_header(name: "x-total-count")` exposes an HTTP header using the same types as REST. Declare `scalar JSON` to use a `JSON` field marked `@body`, which reads the XML-to-JSON value of the element at `result`. In a batch, each object receives the headers from its HTTP response and the raw XML-to-JSON value of its own result element.

On a SOAP-only response type, declare a nullable field such as `trace: String @soap_header(name: "Trace", namespace: "urn:orders")` to read the text of a direct child of the SOAP `Header`. Omitting `namespace` selects an unqualified element. An absent element yields null. Each result object, including nested objects and list elements, receives values from its own SOAP response. For pagination and batching, that means the page or batch that supplied the object.
