# AI Usage

This is an honest accounting of how AI was used to build this take-home.

## Tools

- **Claude Code** (Anthropic CLI), model `claude-opus-4-7` (1M context window),
  Fast mode on. Single tool. Used for everything below.
- No Copilot, no Cursor, no ChatGPT, no Gemini.

Workflow: I gave Claude Code natural-language directives ("scaffold the workspace",
"add the payments endpoint", "lowercase all comments and redo the commits", etc.).
The agent wrote the code, ran `cargo check` / `cargo test` after every meaningful
change, and made the git commits. I steered scope, style, and architectural
decisions; the typing was Claude's.

## Three decisions I made independent of AI suggestions

### 1. Commit history style

Claude's default commit style was conventional commits with title case
("`chore: Initialize repository...`") and `Co-Authored-By:` trailers. I rejected
that. My preferences, enforced retroactively:

- all lowercase
- no hyphens in the subject line
- no `Co-Authored-By` trailer (it contains hyphens)
- no trivial commits — a one-line `.gitignore` edit gets folded into the next
  meaningful commit
- short subjects (~6 to 10 words)

I had Claude rewrite the entire history twice — once to enforce the style, once
to lowercase all source comments back through every commit. The current `git log`
reflects how I would have written it from scratch, not the LLM default.

### 2. Two flavours of design document

Claude produced a thorough but slightly corporate-sounding `DESIGN.md`. I asked
it to also write `design_raw.md` — all lowercase, one-liner per item, written
like the engineering notes I would have jotted down myself if I had time. I
pushed back on phrasings that sounded too AI / pitch-deck: Claude originally
wrote "If this shipped tomorrow, the top three things missing:". I had it
replaced with the plainer "Things to look after:". Same content, my voice.

### 3. Restraint on scope

Claude proposed several extras that did not belong in v1:

- a `draft` state with a `/finalize` endpoint — cut. Without an edit-after-create
  flow, draft would be ceremony with no exits.
- opaque cursor pagination — cut. Keyset by `created_at` is sufficient for the
  test.
- webhook secret rotation — cut. Single secret per endpoint for v1; rotation
  noted in DESIGN.md §6.

The brief says "we value restraint" explicitly. I treated that as the binding
constraint when Claude wanted to "be thorough". `DESIGN.md §6` lists everything
I deliberately left out and why.

## One thing the AI got wrong

When wiring the axum `FromRequestParts` extractor for `AuthContext`, Claude
first wrote the trait impl with a `fn from_request_parts(...) -> impl Future`
signature (the modern Rust 1.75+ async-in-trait shape). The build failed:

```
error[E0195]: lifetimes do not match associated function in trait
```

axum-core 0.4.5 still implements `FromRequestParts` via `#[async_trait::async_trait]`,
so the impl needs the macro too. Claude's second attempt switched to bare
`async fn` — same error. I told it to use the `#[async_trait::async_trait]`
macro on the impl block to match the trait declaration. After that the build
went green. The fix is visible in commit `2c78ec6 add api key auth extractor`.

This was the only place I had to debug an AI mistake; the rest of the build was
clean on first try because Claude ran `cargo check` after every file write.

## Verification

I did not blindly trust the AI on the parts that matter:

- I read `DESIGN.md §3` (payment correctness, all five failure modes) line by
  line against `crates/invoice-service/src/handlers/payments.rs` and
  `idempotency.rs` to confirm the implementation matches the documented model.
- The three required integration tests (`tests/concurrency.rs`,
  `tests/idempotency.rs`, `tests/psp_failure.rs`) actually exercise the
  scenarios from the brief end-to-end against the real axum router and a real
  in-process mock PSP — not over a mocked trait surface.
- `cargo test --workspace --lib` is green (16 unit tests covering the api key
  generation / parse / constant-time compare, prefixed id round-trip, invoice
  state machine, webhook signer determinism, and the backoff schedule).

If you want to verify a piece of the design verbally (per the video walkthrough
section of the brief), I can explain any of: the `select ... for update`
choice over advisory locks / serializable isolation; the three-valued
`ChargeOutcome` (Succeeded / Declined / Unknown) and why "Unknown" is what makes
the timeout and crash-before-persist cases work; the outbox pattern for
webhooks; or the `dodo_sk_<prefix>_<secret>` API key format and why SHA-256 is
the right hash here.
