# Dodo Payments — Invoice & Payment Service

A minimal Invoice & Payment service built for the Dodo Payments backend take-home.
Businesses create customers and invoices, customers pay invoices through a mock
payment processor, and businesses are notified of state changes via signed
webhooks.

> Design doc: [`DESIGN.md`](./DESIGN.md) (primary deliverable)
> Raw notes: [`design_raw.md`](./design_raw.md)
> API spec: [`openapi.yaml`](./openapi.yaml)
> AI disclosure: [`AI_USAGE.md`](./AI_USAGE.md)

## stack

- rust workspace (axum 0.7, sqlx 0.8, tokio)
- postgres 16
- two crates: `invoice-service` (api + webhook dispatcher) and `mock-psp`
- money is `i64` cents end to end, no floats

## run it

```bash
docker compose up --build
```

brings up:

- `db`              postgres 16 on `:5432`
- `mock-psp`        token driven payment processor on `:8081`
- `invoice-service` the api on `:8080`

migrations apply on boot. on first run the service seeds a demo business and
prints an api key to stderr. grab that key and use it in the curl examples
below.

```text
========================================================================
seeded demo business: 018f...
api key (shown once, save it):
    dodo_sk_a1b2c3d4_K8XV9LMNQ2P7Y3J6FE5RTH4WB1ZSDU0C
========================================================================
```

```bash
export DODO_API_KEY=dodo_sk_a1b2c3d4_K8XV9LMNQ2P7Y3J6FE5RTH4WB1ZSDU0C
```

## curl quick start

create a customer:

```bash
curl -s -X POST http://localhost:8080/v1/customers \
  -H "Authorization: Bearer $DODO_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{"name":"Acme Inc.","email":"ap@acme.test"}'
```

create an invoice (server computes total from line items):

```bash
curl -s -X POST http://localhost:8080/v1/invoices \
  -H "Authorization: Bearer $DODO_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "customer_id":"cus_...",
    "due_date":"2026-06-30",
    "line_items":[
      {"description":"Widget","quantity":2,"unit_amount_cents":4999}
    ]
  }'
```

pay an invoice — success path:

```bash
curl -s -X POST http://localhost:8080/v1/invoices/inv_.../pay \
  -H "Authorization: Bearer $DODO_API_KEY" \
  -H "Idempotency-Key: $(uuidgen)" \
  -H "Content-Type: application/json" \
  -d '{"card_token":"tok_success"}'
```

pay an invoice — declined path:

```bash
curl -s -X POST http://localhost:8080/v1/invoices/inv_.../pay \
  -H "Authorization: Bearer $DODO_API_KEY" \
  -H "Idempotency-Key: $(uuidgen)" \
  -H "Content-Type: application/json" \
  -d '{"card_token":"tok_card_declined"}'
```

other tokens: `tok_insufficient_funds`, `tok_timeout` (psp hangs 30s; endpoint
returns 202 pending), `tok_network_error` (psp returns 500; endpoint returns 202 pending).

register a webhook endpoint (signing secret returned once):

```bash
curl -s -X POST http://localhost:8080/v1/webhook_endpoints \
  -H "Authorization: Bearer $DODO_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{"url":"https://your.endpoint/webhook"}'
```

## tests

unit tests (no db needed):

```bash
cargo test --workspace --lib
```

integration tests (need postgres):

```bash
docker compose up -d db
DATABASE_URL=postgres://dodo:dodo_dev_password@localhost:5432/dodo_payments \
  cargo test -p invoice-service --tests
```

three required scenarios are covered:

- `tests/concurrency.rs` — N concurrent `/pay` requests for one invoice; at most one succeeds, psp called at most once, invoice ends in `paid`.
- `tests/idempotency.rs` — replay with same key + body returns cached response and does not call psp twice; same key + different body returns 422.
- `tests/psp_failure.rs` — `tok_timeout` and psp 500 both return 202 pending and leave the invoice in `open`.

## demo video

https://drive.google.com/file/d/13tB3h2VRJ59mvQv1QDAo4UnMqfVKKFQt/view?usp=sharing
