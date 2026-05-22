# ai usage

i used ai to accelerate boilerplate and scaffolding. the core architecture and the hard design calls — concurrency, idempotency, the failure mode handling — were mine. i wrote the core backend, worked out the state machine and the failure modes in `design_raw.md` first, and expanded that into `design.md`.

## tools

- claude code (anthropic cli), model `claude-opus-4-7`. used for cargo workspace setup, dockerfile / docker compose layout, sqlx query reformatting, and reviewing the rust i wrote (idiomatic patterns, missing match arms, error type ergonomics). also used to draft the doc comments at the top of each module once the logic was in place.
- no copilot, no cursor, no chatgpt.

## how i used ai

- i wrote the handlers (`customers`, `invoices`, `payments`, `webhook_endpoints`) and the supporting modules (`auth`, `api_key`, `invoice_state`, `psp`, `idempotency`, `outbox`, `webhooks/*`).
- ai reviewed the code for idiomatic rust, suggested cleanups (`query_as` over tuple destructures, partial indexes on the active rows, `for update skip locked` for the dispatcher queue), and wrote the doc comments / inline notes at the top of each module.
- ai scaffolded the integration test harness after i described the three required scenarios and the assertions.
- i pushed back on scope and style — cut the draft state, cut webhook secret rotation, cut cursor pagination, enforced lowercase commits and lowercase source comments.

### examples of "claude drafted x, i revised because y"

- claude drafted the initial migration as plain column types. i revised it to use `citext` for email, `bytea` with `check (octet_length(...) = 32)` for hash columns, and partial unique indexes (`api_keys.prefix where revoked_at is null`, `webhook_deliveries (next_attempt_at) where status = 'pending'`).
- claude drafted the payments handler holding the invoice row lock across the psp http call. i rejected that — holding a lock across `tok_timeout` (30s) turns a slow psp into a database meltdown. the final flow is two transactions: lock → check → insert pending → commit (release lock) → call psp → second tx to finalize.
- claude drafted error messages in title case prose. i made them all lowercase and added a structured `code` field so clients branch on the code, not the prose.
- claude proposed a `draft` state with a `/finalize` endpoint. i cut it — without an edit after create flow, draft is ceremonial. documented in `design.md §6`.

## three decisions i made myself

1. **`select ... for update` on the invoice row, lock released before the psp call.** natural primitive for guarding a single row, and releasing the lock before the psp call is what prevents `tok_timeout` from chaining into a db outage. `design.md §3`.

2. **three valued `chargeoutcome`: succeeded / declined / unknown.** `unknown` keeps the attempt pending instead of failing it — so a timeout or network error never loses a charge the psp actually made. `design.md §3 (b)`, `§3 (c)`.

3. **outbox for webhooks.** state change and `webhook_events` row written in the same tx; dispatcher worker drains with `for update skip locked`. atomic, non blocking, multi worker safe. `design.md §4`.

## one thing the ai got wrong

when wiring the axum `fromrequestparts` extractor for `authcontext`, claude wrote the impl with bare `async fn` (rust 1.75+ async in trait). build failed with `error[e0195]: lifetimes do not match associated function in trait`. axum core 0.4.5 still uses `#[async_trait::async_trait]` on that trait. i told claude to switch to the macro; build went green. visible in commit `2c78ec6 add api key auth extractor`.

## verification

- read `design.md §3` line by line against `crates/invoice-service/src/handlers/payments.rs` to confirm the implementation matches the documented failure modes.
- three required integration tests in `tests/` exercise the brief's scenarios end to end against the real axum router and an in process mock psp — not a mocked trait surface.
- `cargo test --workspace --lib` is green (16 unit tests).
- i can explain any design decision above verbally without notes.
