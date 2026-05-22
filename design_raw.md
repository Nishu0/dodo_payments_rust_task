# design (raw notes)

just my working notes. the polished version is in DESIGN.md.

## shape

- rust workspace. two crates: `invoice-service` and `mock-psp`.
- axum + sqlx + tokio. postgres 16.
- one binary runs the http api, the webhook worker and the reconciler as separate tokio tasks. they only talk through postgres so they can be split later.
- money is `i64` cents end to end. no floats anywhere.
- ids are uuid v7 in db, prefixed at the edge (`cus_`, `inv_`, `pa_`...).
- timestamps are `timestamptz`, always utc.

## tables

- `businesses` — tenant root.
- `api_keys` — prefix + sha256(secret) + revoked_at. partial unique on prefix where not revoked.
- `customers` — scoped by business_id. email is citext.
- `invoices` — denormalised `status` + `total_cents`. line items immutable after create.
- `line_items` — quantity * unit_amount_cents, position ordered.
- `payment_attempts` — pending / succeeded / failed. partial index on pending for the reconciler.
- `idempotency_keys` — composite pk (business_id, key). stores request hash + cached response.
- `webhook_endpoints` — url + signing secret.
- `webhook_events` — immutable outbox.
- `webhook_deliveries` — one row per (event, endpoint). worker queues on this.

## why this shape

- denormalise invoice status. derive from payment_attempts means joining on every read.
- outbox for webhooks. state change + delivery intent in one tx, worker dispatches.
- composite pk on idempotency keys. per tenant collision free, also lines up for future partitioning.

## at 100x

- partition invoices / line_items by business_id or month.
- partition + archive `webhook_deliveries` by month.
- ttl + redis cache for idempotency keys.
- read replicas for list endpoints.

## state machine

```
   create ──► [open] ──pay success──► [paid] ●
                │
                ├──void──► [void] ●
                │
                └──mark uncollectible──► [uncollectible] ●
```

- only `open` accepts `/pay`.
- all three target states terminal.
- no reversibility in this version. refunds would not flip `paid → open`, they'd create a credit note.
- transitions go through one `transition_to(target)` function. invalid → 409.
- skipped `draft` because there's no edit after create flow; it would be ceremonial.

## concurrency primitive

- `select ... for update` on the invoice row inside the pay tx.
- never holds the lock across the psp http call. lock, check, insert pending attempt, commit, then call psp.
- ruled out advisory locks (namespacing noise), serializable (too heavy, spurious 40001s), optimistic (still have to detect the conflict).

## the five failure modes

**a) two clients pay at once.** second blocks on `for update`, wakes, sees paid or pending attempt, gets 409. at most one psp call per invoice in flight.

**b) psp times out (`tok_timeout`).** http client kills it at 10s. endpoint returns 202 with attempt id. attempt stays pending. reconciler reqsps the psp every 30s. caller polls or waits on webhook.

**c) psp success then we crash.** attempt is pending in db. reconciler reqs the psp with the attempt id as idempotency key, gets cached success, moves attempt → succeeded and invoice → paid. exactly one charge because the psp dedupes on our key.

**d) idempotency key reused with different body.** we sha256 the body on entry. mismatch → 422 with `idempotency_key_reuse`. nothing else touched.

**e) /pay on a paid invoice.** lock the row, see paid, 409 `invoice_already_paid`. no psp call. if the same idempotency key was reused with the same body, the idempotency layer returns the cached response even earlier.

## webhooks

- header: `Dodo-Signature: t=<unix>,v1=<hex hmac sha256(secret, "t.body")>`. receivers reject t outside ±5m.
- retries at 0, 30s, 5m, 30m, 2h, 6h, 24h. 7 attempts, ~33h budget.
- 2xx is success. anything else retries. each attempt has its own 5s connect / 10s read timeout.
- exhausted → row stays, surfaced via `GET /webhook_deliveries?status=exhausted` and `POST /webhook_deliveries/{id}/redeliver`.
- outbox in the same tx as the state change. worker picks up with `for update skip locked` so N workers run in parallel safely.
- reconcile by replaying exhausted deliveries, listing them, or just `GET /invoices/{id}` since the api is the source of truth.

## api keys

- format `dodo_sk_<8 char prefix>_<32 char secret>`. ~160 bits of entropy.
- store prefix plaintext (indexed), sha256(secret). returned exactly once on create.
- sha256 is fine here. argon2 protects low entropy passwords; api keys are random.
- bearer auth. tls required in prod.
- rotation = create new, deploy, revoke old. no downtime, no limit on active keys.
- revoke = set revoked_at. auth middleware filters in the lookup query.
- leak blast radius = full access until revoked. mitigations missing today: scopes, ip allow lists, short lived keys, audit log.

## things i cut

- `draft` state.
- refunds / partial payments (out of scope per spec).
- cursor pagination (have keyset, no opaque cursor).
- webhook secret rotation (single secret).
- reconciler dashboard.

## things to look after

- observability. no metrics, no traces, no alerts on stuck pending attempts.
- rate limiting. leaked key today eats psp budget.
- audit log. who voided what, when, with which api key.
- per key scopes and ip allow lists.
- dedicated outbox worker process so api and dispatcher scale independently.
