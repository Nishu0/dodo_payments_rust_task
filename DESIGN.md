# Design — Invoice & Payment Service

> This document is the primary deliverable. It captures the design decisions,
> the failure model the service is built against, and what was deliberately
> cut. Code-level details are in the source.

## 0. Overview

The service is a small Rust workspace with two crates:

```
            ┌────────────────────────┐         ┌──────────────────┐
 client ──▶ │  invoice-service       │  HTTP   │   mock psp       │
            │  (Axum + SQLx)         │ ──────▶ │   (Axum)         │
            │                        │         └──────────────────┘
            │  ┌──────────────────┐  │
            │  │ webhook worker   │  │  HTTPS (signed)
            │  │ (tokio task)     │ ─┼────────▶ business endpoint
            │  └──────────────────┘  │
            │  ┌──────────────────┐  │
            │  │ reconciler task  │  │  re queries psp for pending
            │  └──────────────────┘  │  attempts older than threshold
            └────────────────────────┘
                       │
                       ▼
                ┌────────────┐
                │ postgres   │
                └────────────┘
```

The HTTP API, the webhook dispatcher, and the reconciler all live in the same
binary but run as independent tokio tasks. They communicate only through
Postgres (no in process channels) so the dispatcher and reconciler can be split
into separate processes without code changes.

Conventions used throughout:

* **Money** is `bigint` cents in Postgres and `i64` in Rust. There is no
  `f32` / `f64` anywhere on the money path. Totals are computed by the server
  from line items; the client supplied total is rejected.
* **IDs** are UUID v7 in storage (time ordered, B tree friendly). At the API
  edge they are wrapped with a short type prefix (`cus_`, `inv_`, `pa_`,
  `we_`, `wd_`) purely for readability, the way Stripe does. Parsing strips
  the prefix.
* **Timestamps** are `timestamptz` and always UTC. The application never
  converts to local time.

## 1. Data Model

### Tables

| table | purpose | primary key | important indexes |
| --- | --- | --- | --- |
| `businesses` | tenant root | `id` (uuid v7) | – |
| `api_keys` | bearer credentials for a business | `id` | `(prefix) where revoked_at is null` (partial unique) |
| `customers` | end customer of a business | `id` | `(business_id, created_at desc)` |
| `invoices` | billable document | `id` | `(business_id, status, created_at desc)`, `(business_id, customer_id)` |
| `line_items` | invoice line | `id` | `(invoice_id, position)` |
| `payment_attempts` | one try at paying an invoice | `id` | `(invoice_id, status)`, `(status, created_at) where status = 'pending'` (partial, used by reconciler) |
| `idempotency_keys` | replay protection for unsafe ops | `(business_id, key)` (composite) | `(status, created_at) where status = 'in_progress'` (partial) |
| `webhook_endpoints` | business registered urls | `id` | `(business_id) where disabled_at is null` |
| `webhook_events` | immutable event log (outbox) | `id` | `(business_id, occurred_at desc)` |
| `webhook_deliveries` | one delivery per (event, endpoint) | `id` | `(status, next_attempt_at) where status = 'pending'` (worker queue) |

### Per table shape and notes

**`businesses`** — `id uuid`, `name text`, `created_at timestamptz`. Single row
seeded at boot in dev. In prod a real signup flow would create rows here.

**`api_keys`** — `id uuid`, `business_id uuid`, `prefix text`,
`secret_hash bytea (32 bytes)`, `created_at`, `last_used_at`, `revoked_at`.
Only the prefix is queried; the secret is compared in constant time. See §5.

**`customers`** — `id uuid`, `business_id uuid`, `name text`, `email citext`,
`created_at`, `updated_at`. Email uses `citext` so lookups are case
insensitive. A `(business_id, email)` partial unique index would be added the
moment we cared about "upsert by email", which the assignment does not.

**`invoices`** — `id uuid`, `business_id uuid`, `customer_id uuid`,
`status text` (constrained by check), `currency text default 'USD'`,
`total_cents bigint not null`, `due_date date`, `created_at`, `updated_at`,
`finalized_at`. `total_cents` is denormalised from `line_items` because we
want a cheap `sum(total_cents)` for reporting and we never want to recompute
it under load. A trigger could keep it in sync; instead we compute it once
inside the create transaction and treat it as immutable for the life of the
invoice (invoice line items are immutable post creation — see §2).

**`line_items`** — `id uuid`, `invoice_id uuid`, `position int`,
`description text`, `quantity int check (quantity > 0)`,
`unit_amount_cents bigint check (unit_amount_cents >= 0)`. Server side
computed `subtotal_cents` is not stored because it is `quantity *
unit_amount_cents`; storing it would invite drift.

**`payment_attempts`** — `id uuid`, `invoice_id uuid`, `idempotency_key text`
(also stored on the row so reconciler can ship it back to the PSP),
`amount_cents bigint`, `status text` (`pending` / `succeeded` / `failed`),
`psp_ref text`, `error_code text`, `created_at`, `updated_at`. The partial
index on pending rows is what the reconciler uses; it keeps the index tiny
because pending is the rare case.

**`idempotency_keys`** — composite PK `(business_id, key)`,
`request_hash bytea (32 bytes)`, `request_method text`, `request_path text`,
`status text` (`in_progress` / `completed`), `response_status smallint`,
`response_body jsonb`, `created_at`, `completed_at`. See §3 for the algorithm
and §3(d) for the request hash mismatch case.

**`webhook_endpoints`** — `id uuid`, `business_id uuid`, `url text`,
`signing_secret bytea (32 bytes)`, `created_at`, `disabled_at`. Secret never
leaves the server after creation (returned exactly once on POST).

**`webhook_events`** — immutable. `id uuid`, `business_id uuid`,
`event_type text` (`invoice.created`, `invoice.paid`,
`invoice.payment_failed`), `payload jsonb`, `occurred_at`. This is the outbox.

**`webhook_deliveries`** — one row per (event, endpoint).
`id uuid`, `event_id uuid`, `endpoint_id uuid`, `status text`
(`pending` / `succeeded` / `failed` / `exhausted`), `attempts int`,
`next_attempt_at timestamptz`, `last_status_code int`, `last_error text`,
`delivered_at timestamptz`. The worker queries this table with
`for update skip locked` so we can run multiple workers safely.

### Why this shape over alternatives

* **Outbox over fire and forget HTTP from the handler.** The handler that
  marks an invoice paid does not call the customer's webhook URL. It writes a
  `webhook_events` row inside the same DB transaction that changed the state.
  This makes the state change and the delivery intent atomic: either both are
  durable, or neither. The worker picks it up from there. This is the entire
  reason "webhook delivery must not block the API response" is possible
  without losing events.
* **Composite `idempotency_keys` PK.** Keys are scoped per business. A second
  business reusing the same client generated key never collides with the
  first. Using business_id as the lead column also gives natural per tenant
  data isolation when we partition later.
* **Status denormalised on `invoices`** instead of derived from
  `payment_attempts`. Derivation works but every read becomes a join against
  a fast growing table. Status is a small set with strict transitions
  enforced in code (§2), so denormalising it is the right call.

### What changes at 100x scale

| concern | change |
| --- | --- |
| `invoices`, `line_items` | partition by `business_id` (range/hash) or by `created_at` month. Reporting queries already filter by business. |
| `webhook_deliveries`, `webhook_events` | partition by `created_at` month and archive partitions older than 90 days to cold storage. The worker only ever reads the current partition. |
| `idempotency_keys` | TTL eviction job (e.g. drop completed rows older than 24h). At very high QPS, promote to a Redis write through cache with Postgres as durable backup. |
| `api_keys` | add a partial functional index for `prefix` on non revoked rows so revoked keys do not bloat the lookup index. |
| read paths | read replicas for `GET /invoices` listing; writes still go to primary. |
| ID strategy | UUID v7 already covers us — time ordered insert keeps B trees from fragmenting under high write volume. |

## 2. Invoice State Machine

```
                                 ┌────── mark_uncollectible ──────► [uncollectible] ●
                                 │
   create(line_items) ──► [open] ┼── pay (psp succeeded) ─────────► [paid] ●
                                 │
                                 └── void ────────────────────────► [void] ●
```

`●` marks terminal states.

### States

* **open** — finalised, total computed, awaiting payment. The only state
  in which `/pay` is accepted. Set on `POST /invoices`.
* **paid** — terminal. A `payment_attempt` for this invoice succeeded.
* **void** — terminal. Manually cancelled by the business. No payment
  attempts are accepted.
* **uncollectible** — terminal. Manually written off as bad debt. Distinct
  from `void` because it preserves accounting truth — the customer still
  owed the money, the business chose to stop collecting.

### Transitions

| from | to | trigger | who can call it |
| --- | --- | --- | --- |
| `open` | `paid` | successful payment attempt | server side, in same tx that records the success |
| `open` | `void` | `POST /invoices/{id}/void` | business |
| `open` | `uncollectible` | `POST /invoices/{id}/uncollectible` | business |

All three target states are terminal. **There are no reversible transitions
in this version.** Reversibility (refunds → paid back to open, un void)
belongs to the refund and credit note features which are explicitly out of
scope.

### Rejection of invalid transitions

Enforced in two layers:

1. **Database constraint.** `invoices.status` has a `check` constraint
   limiting it to the four values above. A bug that tried to write `'foo'`
   fails at commit.
2. **Application code.** Every transition goes through a single
   `Invoice::transition_to(target)` method that takes the current row,
   matches `(from, to)` against the allow list, and returns
   `Error::InvalidTransition` otherwise. The HTTP layer maps that to
   `409 Conflict` with body `{"code":"invalid_state_transition","from":"...","to":"...","invoice_id":"..."}`.

The state mutation is always done inside the same DB transaction as the
`select … for update` on the invoice row, so a concurrent transition that
would also be valid in isolation cannot race past the state check.

### Why no `draft`

The spec offers `draft` as a typical state. I cut it. Without an edit after
create flow (line items become immutable on creation in this MVP), a draft
state is a state with no exits other than "be opened immediately on create".
Including it without a `POST /invoices/{id}/finalize` endpoint would be
ceremonial. If invoice editing were added later, `draft → open` is the
obvious place to add it.

## 3. Payment Correctness & Failure Modes

The five scenarios from the brief, answered specifically.

### Request flow

```
client          invoice-service                        psp               business's url
   │                  │                                  │                       │
   │  POST /pay       │                                  │                       │
   ├─────────────────▶│                                  │                       │
   │                  │ ┌── tx_a ───────────────────────┐                        │
   │                  │ │ select … for update invoice   │                        │
   │                  │ │ check status = open           │                        │
   │                  │ │ check no pending attempt      │                        │
   │                  │ │ insert pending attempt        │                        │
   │                  │ │ commit  (lock released)       │                        │
   │                  │ └───────────────────────────────┘                        │
   │                  │           post /v1/charges       │                       │
   │                  ├─────────────────────────────────▶│                       │
   │                  │           result                 │                       │
   │                  │◀─────────────────────────────────┤                       │
   │                  │ ┌── tx_b ───────────────────────┐                        │
   │                  │ │ update payment_attempt        │                        │
   │                  │ │ if succeeded: invoice → paid  │                        │
   │                  │ │ insert webhook_events row     │                        │
   │                  │ │ insert webhook_deliveries     │                        │
   │                  │ │ commit                        │                        │
   │                  │ └───────────────────────────────┘                        │
   │ ◀──── 200/202 ───┤                                                          │
   │                                                                             │
   │                  ┌── dispatcher (separate task) ───┐                        │
   │                  │ select … for update skip locked │                        │
   │                  │ hmac sha256 sign body           │                        │
   │                  │ post                            ├───────────────────────▶│
   │                  │ record outcome + backoff        │◀──── 2xx or fail ──────┤
   │                  └─────────────────────────────────┘
```

Two transactions, one psp call between them, dispatcher decoupled. `tx_a` is what guards concurrency; `tx_b` is what couples the state change to the webhook outbox. The lock is **never** held across the psp http call.

### Concurrency primitive: `select … for update` on the invoice row

Every `POST /invoices/{id}/pay` does, in order, inside one transaction:

1. `select * from invoices where id = $1 and business_id = $auth for update`
2. assert `status = 'open'`
3. assert there is no `payment_attempt` for this invoice in `pending`
4. insert a fresh `payment_attempt(status='pending', idempotency_key=…)`
5. commit (releases the row lock)
6. then, **outside the transaction**, call the PSP

We do not hold the lock across the HTTP call to the PSP. Locks across
network IO is how you turn a payments service into a global outage.

Why row level lock over the alternatives:

* **Advisory locks (`pg_advisory_xact_lock(hash(invoice_id))`)** — equivalent
  semantics but extra namespacing concerns and easier to forget the unlock
  side. We are already locking exactly one row, so the row lock is the
  natural primitive.
* **Serializable isolation (`set transaction isolation level serializable`)** —
  works but bills the rest of the database for our payment hotspot, and is
  vulnerable to spurious `40001` retries under load.
* **Optimistic concurrency (a `version` column with conditional update)** —
  fine for low contention, but you still have to detect the conflict and
  decide what to do. Pessimistic locking on a single row collapses the
  race into a queue and is dead simple to reason about.

### (a) Two clients call `/pay` on the same invoice at the same instant

The first transaction to reach `select … for update` acquires the row lock
and proceeds. The second blocks at the same `select` (Postgres queues row
lock waiters). When the first commits, the second wakes up, re reads the row
inside its own transaction, sees either `status = 'paid'` (if the first
succeeded synchronously) or a `pending` payment attempt (if the PSP call is
still in flight), and rejects with `409 Conflict`:

* `{"code":"invoice_already_paid"}` if state is paid.
* `{"code":"payment_in_progress","attempt_id":"pa_…"}` if a pending attempt exists.

At most one PSP call is ever issued per invoice in flight at a time. No
double charge.

### (b) The PSP times out (`tok_timeout`, 30s)

The HTTP client to the PSP has a hard timeout of `5s` for the body read and
a `10s` total budget per attempt. `tok_timeout` blows through both. On
timeout:

* The endpoint returns `202 Accepted` with body
  `{"payment_attempt_id":"pa_…","status":"pending","poll_url":"/v1/payment_attempts/pa_…"}`.
* The `payment_attempt` row stays in `status='pending'` with `error_code=null`
  and `psp_ref=null`. The invoice is still `open`.
* The reconciler task wakes on a 30s tick, finds pending attempts older than
  60 seconds (configurable), and re queries the PSP using the
  `payment_attempt.id` as the PSP side idempotency key. The PSP eventually
  responds with the real outcome and the reconciler advances the attempt and
  the invoice to the right state — and only then does the `invoice.paid` or
  `invoice.payment_failed` webhook fire.
* The caller learns the eventual result by polling `GET /v1/payment_attempts/{id}`
  or by listening on its webhook endpoint.

The endpoint never blocks for 30 seconds.

### (c) The PSP returns success but our service crashes before persisting it

This is the hard one and the reason the design separates "PSP call" from
"state mutation":

* When we call the PSP, we pass our `payment_attempt.id` as
  `Idempotency-Key`. The mock PSP echoes it back and would, in a real PSP,
  use it to deduplicate.
* If we crash after the PSP says `succeeded` but before we update the DB,
  the `payment_attempt` is still `pending`.
* The reconciler picks the row up (same flow as (b)) and re queries the PSP
  with the same idempotency key. The PSP returns the cached success. We
  advance state and emit the webhook.
* If the reconciler also crashes mid update — the DB transaction either
  committed (in which case the attempt is no longer pending and is not
  picked up) or rolled back (in which case the next tick picks it up
  again). Either way the customer is charged exactly once because the PSP
  side idempotency key is identical across all retries.

The invariant we rely on: every successful charge has exactly one
`payment_attempt.id`, which is also the idempotency key on the PSP side.

### (d) Idempotency key reused with a different request body

We hash the canonical JSON of the request body with SHA 256 on entry and
store it in `idempotency_keys.request_hash`. The first time a key is seen:

* `insert … on conflict do nothing` of an `in_progress` row.
* If the insert returned a row, we own the key and proceed.
* If it conflicted, we read the existing row and compare `request_hash`.
  * Same hash, `status = 'completed'` — replay the cached
    `(response_status, response_body)`.
  * Same hash, `status = 'in_progress'` — respond `409 idempotent_request_in_progress`
    and tell the caller to retry shortly.
  * **Different hash** — respond `422 Unprocessable Entity` with
    `{"code":"idempotency_key_reuse","detail":"key was previously used with a different request body"}`.
    The original record is left intact; the second request is rejected
    without touching state.

After the endpoint produces a final response we write
`(response_status, response_body)` back to the row in a tiny follow up tx and
set `status='completed'`. A `completed_at` is recorded so we can TTL stale
rows.

### (e) A `paid` invoice receives another `/pay`

The `select … for update` returns `status='paid'`, the state check fails, the
transaction rolls back, and we return:

```
409 Conflict
{"code":"invoice_already_paid","invoice_id":"inv_…"}
```

No PSP call is made, no `payment_attempt` row is created.

If the same call carried an `Idempotency-Key` that we have seen before with
the same body, the idempotency layer short circuits even earlier and returns
the cached response from the previous successful call — see (d).

## 4. Webhook Design

### Signing

Header on every delivery:

```
Dodo-Signature: t=1716240000,v1=8c3b9b... (hex sha256)
```

* `t` — UTC unix seconds at the moment the worker sent the request.
* `v1` — `hex(hmac_sha256(signing_secret, f"{t}.{raw_body}"))`. The body is
  the bytes we sent, byte for byte (no canonicalisation needed because we
  control the serialisation).
* The receiver recomputes the HMAC and compares in constant time.
* **Replay protection.** A receiver must reject `t` outside a 5 minute
  window. (We document this; we cannot enforce it on a third party. It's
  in our webhook integration docs.)

We deliberately do **not** include the URL or HTTP method in the signed
string. The receiver already knows its own URL; including it adds zero
attacker resistance and breaks receivers that sit behind a path rewriting
proxy.

### Retry policy

| attempt | wait before this attempt |
| --- | --- |
| 1 | 0 (immediate) |
| 2 | 30s |
| 3 | 5m |
| 4 | 30m |
| 5 | 2h |
| 6 | 6h |
| 7 | 24h |

Maximum **7 attempts** spread over roughly **33 hours**. After the 7th
failure the delivery row moves to `status='exhausted'` and is no longer
picked up by the worker. We treat exhausted deliveries as visible: there
is a `GET /v1/webhook_deliveries?status=exhausted` endpoint for the
business to reconcile.

A delivery is considered a success on HTTP `2xx`. Anything else (timeout,
3xx, 4xx, 5xx) is a failure for retry purposes. Each attempt has its own
small timeout (5s connect, 10s read) so a slow receiver cannot stall the
worker pool.

### How a business reconciles missed events

Three layers, cheapest first:

1. **Replay an exhausted delivery.** `POST /v1/webhook_deliveries/{id}/redeliver`
   creates a new delivery for the same event id and the same endpoint.
2. **List exhausted deliveries** to drain the dead letter list.
3. **Pull state directly.** `GET /v1/invoices/{id}` always returns the
   authoritative state. Webhooks are a notification optimisation; the
   source of truth is the API.

### Why delivery is decoupled, and how

* The API handler that succeeds a payment writes the state change and a
  `webhook_events` row in **the same transaction**. The handler never
  performs network IO to the customer endpoint.
* The webhook worker is a separate tokio task. It does
  `select … for update skip locked` against `webhook_deliveries` ordered by
  `next_attempt_at`. `skip locked` lets us run N workers in parallel
  without coordination.
* The work item is dispatched with a per request timeout; the response
  updates `attempts`, `next_attempt_at`, and `last_*` fields.

Decoupling matters because (i) the API tail latency does not depend on the
customer's slowest webhook receiver, and (ii) a flapping receiver cannot
back pressure the payment path.

## 5. API Key Model

### Format

`dodo_sk_<8 char prefix>_<32 char secret>`, e.g.:

```
dodo_sk_a1b2c3d4_K8XV9LMNQ2P7Y3J6FE5RTH4WB1ZSDU0C
```

* `dodo_sk_` — fixed brand and "secret key" type marker. Future key types
  (e.g. `dodo_pk_` public) reuse the prefix scheme.
* `prefix` — 8 chars base32, public, indexed in DB. Shown to the user in
  the dashboard for identification (so they can revoke "the key starting
  with `a1b2c3d4`").
* `secret` — 32 chars base32 ≈ 160 bits of entropy.

### Generation

`OsRng` → 5 bytes for prefix → base32 lowercase, 20 bytes for secret → base32
upper. Combined into the canonical string and returned to the caller
**exactly once** on `POST /v1/api_keys`. The full key is never logged or
stored.

### Storage

* `prefix` — plaintext, unique, indexed.
* `secret_hash` — `sha256(secret)` (32 bytes, `bytea`).
* `revoked_at` — null while live.

We use SHA 256, not bcrypt / argon2. Argon2 protects **low entropy**
passwords from offline brute force. API keys here have 160 bits of entropy;
brute forcing the SHA 256 of a uniformly random 160 bit secret is
computationally infeasible regardless of hash speed. A slow KDF would just
add latency to every API call.

### Transmission

`Authorization: Bearer dodo_sk_…`. The service requires TLS in production
(termination at the load balancer). HTTP is allowed in dev only.

### Rotation

There is no limit on active keys per business. Rotation is "create a new
key, deploy it, revoke the old one". No downtime.

### Revocation

`POST /v1/api_keys/{id}/revoke` sets `revoked_at = now()`. The auth
middleware filters on `revoked_at is null` in the same query that fetches
the row. A revoked key fails the next request with `401`.

### Blast radius if leaked

Until revoked, full read/write access to the business's resources. Mitigations
that exist today: the user can revoke instantly, and `last_used_at` is
updated on every request so unfamiliar usage is visible. Mitigations that do
**not** exist today (and would in prod): per key scopes (`invoices:read`
etc.), IP allow lists, short lived keys, audit log. These are listed in §7.

## 6. What I Cut and Why

1. **`draft` state and a finalize endpoint.** With no line item editing
   after creation, `draft` would have zero exits other than an immediate
   `→ open`. It is ceremony, not a meaningful state. See §2.
2. **Refunds and partial payments.** Explicitly out of scope per the brief.
   Worth noting that refunds would need a `refunds` table, a new event
   type (`invoice.refunded`), and a careful answer for "does `paid → open`
   ever happen" (it doesn't — refunds create a credit note, the invoice
   stays paid).
3. **Cursor pagination on `GET /invoices` and `GET /customers`.** The
   listing endpoints support `limit` and `created_before` (created_at
   keyset) but I did not build the opaque cursor encoding the way Stripe
   does. The keyset works for one page back; a full cursor implementation
   is mechanical and not interesting design wise.
4. **Webhook signing secret rotation.** A real product wants overlapping
   secrets (sign with current, accept with previous for a window) so a
   receiver can rotate without missed deliveries. I cut this and document
   the single secret model.
5. **A real reconciler dashboard / admin UI.** The reconciler runs but
   only exposes itself via DB tables and the `GET /payment_attempts/{id}`
   endpoint. An operator would want a list of "stuck" attempts surfaced
   with metrics; today they would query Postgres directly.

## 7. Production Readiness Gap

Things to look after:

1. **Observability beyond stdout `tracing`.** No metrics emitted (request
   rate, PSP latency p99, webhook delivery success ratio, pending payment
   attempt count), no distributed tracing across the API → PSP boundary,
   no error reporting integration. The reconciler especially needs an
   alert on "count of pending attempts older than N minutes".
2. **Rate limiting and quota.** A leaked API key today can exhaust the
   PSP's rate budget for the business. A token bucket per API key,
   probably enforced at the edge (e.g. nginx, envoy, or a Redis backed
   middleware) with a sensible default and per business overrides.
3. **Audit log.** Every state changing operation (create / void /
   uncollectible / api key revoke) writes a row to an append only audit
   table with `(actor_api_key_id, action, resource_id, before_state,
   after_state, occurred_at, request_id)`. Today we can grep `tracing`
   output, which is not a long term answer for a billing product.

Honourable mentions: per key scopes, dunning workflow, multi currency
groundwork in the schema even if not exposed, structured customer email
deliverability, and a dedicated `outbox_worker` process so the API binary
can scale independently of the dispatcher.
