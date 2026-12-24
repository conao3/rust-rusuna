# Example server

`crates/rusuna-server/examples/blog.rs` serves `blog.graphql` with roles `reader` and
`writer`, chosen by the `x-role` header, with `x-user-id` as the `user_id` session value.
It adds the hand-written `viewer { role article }` and `article.wordCount`.

```sh
nix develop --command tools/with-postgres.sh crates/rusuna-server/examples/blog.sql -- \
  cargo run -p rusuna-server --features events --example blog
```

In another terminal:

```sh
curl -s http://127.0.0.1:3000/api/graphql -H 'content-type: application/json' -H 'x-role: reader' \
  -d '{"query":"{ article(order_by: {id: asc}) { id title wordCount author { name } } }"}'
curl -s http://127.0.0.1:3000/api/graphql -H 'content-type: application/json' -H 'x-role: writer' -H 'x-user-id: 2' \
  -d '{"query":"{ viewer { role article(order_by: {id: asc}) { id title published } } }"}'
curl -s http://127.0.0.1:3000/api/graphql -H 'content-type: application/json' -H 'x-role: writer' -H 'x-user-id: 2' \
  -d '{"query":"mutation { insert_article_one(object: {title: \"Ships and software\", published: true}) { id author { name } } }"}'
```

A reader sees published articles only; a writer also sees its own drafts and inserts
articles as itself. `tools/with-postgres.sh` sets `DATABASE_URL`, which the example
reads.

The example also serves the REST endpoint `/api/rest/articles/:id`, the document
`query Article($id: Int!) { article_by_pk(id: $id) { id title author { name } } }`:

```sh
curl -s http://127.0.0.1:3000/api/rest/articles/1 -H 'x-role: reader'
curl -s http://127.0.0.1:3000/api/rest/articles/2 -H 'x-role: writer' -H 'x-user-id: 2'
curl -s -i http://127.0.0.1:3000/api/rest/articles/x -H 'x-role: reader'
```

The first answers `{"article_by_pk":{"id":1,"title":"Notes on the analytical engine","author":{"name":"Ada"}}}`.
The draft 2 is `null` for a reader and the row for its author. The last answers status
400 with the code `bad-request`, since `x` isn't an `Int`.

The same path serves subscriptions over WebSocket. The example reads the role and the
user from the `headers` object of the `connection_init` payload. With
[websocat](https://github.com/vi/websocat) (`nix shell nixpkgs#websocat`), connect and
send the two messages:

```sh
websocat --protocol graphql-transport-ws ws://127.0.0.1:3000/api/graphql
{"type":"connection_init","payload":{"headers":{"x-role":"writer","x-user-id":"2"}}}
{"id":"1","type":"subscribe","payload":{"query":"subscription { article(order_by: {id: asc}) { id title published } }"}}
```

The server answers `connection_ack` and the current articles. A change of the result,
such as publishing the draft of author 2 from another terminal, sends the new list:

```sh
curl -s http://127.0.0.1:3000/api/graphql -H 'content-type: application/json' -H 'x-role: writer' -H 'x-user-id: 2' \
  -d '{"query":"mutation { update_article_by_pk(pk_columns: {id: 2}, _set: {published: true}) { id published } }"}'
```

Send `{"id":"1","type":"complete"}` to end the subscription.

The example also declares the event trigger `article_created` on inserts into `article`,
applies its migration at startup and runs a worker beside the server. Each inserted
article, such as the one of the `insert_article_one` request above, makes the server
print a line from the handler:

```
article 100 created: Ships and software
```

Ctrl-C stops the server, then the worker after its deliveries in progress.
