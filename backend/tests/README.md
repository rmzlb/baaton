# Baaton backend tests

## Layout

- `smoke.sh` — black-box HTTP smoke tests against a running backend (used post-deploy).
- Inline `#[cfg(test)] mod tests { ... }` — unit tests for pure functions, runnable with `cargo test`.

## Running unit tests

```bash
cd backend
cargo test
```

Notable unit-test surfaces:

- `routes::agent_sessions::should_enqueue_pr_comment` — gate predicate for the
  `post_run_comment` background job.
- `routes::public_run_ssr::truncate_chars` — char-boundary-safe truncation for
  multibyte summaries (regression: French accents used to panic on byte slicing).

## Recipient SQL regression

`cargo test` checks the recipient query for accidental literal newline escapes.
To execute the same production query against PostgreSQL, set `DATABASE_URL_TEST`
to a disposable test database and run:

```bash
cargo test --bin baaton-api recipient_sql_postgres_regression -- --ignored
```

The test uses connection-local temporary tables, removed on disconnect. It
checks Backlog/Not OK for self and other actors, status/project/channel filters,
disabled subscriptions, comment self-exclusion and verified-email gating.
It does not call Clerk, notifyd or external recipients.

## Project-scoped API keys (BAA-36)

`project_scope.sh` starts the API binary against a disposable local database,
seeds two orgs with fresh ids, and checks over HTTP that a key limited to one
project sees nothing of another project (reads, lists, search, comments, SSE,
webhooks, MCP), cannot use the organization-wide routes (403), and only mints
keys and webhooks within its projects, while an unscoped key and a simulated
Clerk user keep the whole org. It refuses a database that is not on localhost.

```bash
cargo build
DATABASE_URL_TEST=postgres://user:pass@127.0.0.1:5432/baaton_test \
PSQL="psql postgres://user:pass@127.0.0.1:5432/baaton_test" \
./tests/project_scope.sh target/debug/baaton-api
```

Needs bash, curl, jq, openssl and python3. The API applies the migrations at
startup.

## Organization access suspension

Enable the versioned local authorization gate from the repository root:

    git config --local core.hooksPath scripts/git-hooks

On changes to suspension or authentication, the hook runs the real REST router
against a disposable PostgreSQL database. Set `DATABASE_URL_TEST` with a
loopback host (127.0.0.1 or ::1). The test only uses temporary tables and cached
synthetic Clerk memberships; it never calls Clerk or production.

## Running the smoke script

```bash
BAATON_API_KEY=baa_xxx ./tests/smoke.sh https://api.baaton.dev
```

## Server Gemini key never served (BAA-37)

`ai_key_removed.sh` starts the API binary against a disposable local database
with a marker value as `GEMINI_API_KEY`, and checks over HTTP that `GET /ai/key`
answers 404 to a simulated Clerk user and to an admin API key, that no answer
carries the marker, and that the `/ai/chat` proxy is still mounted. It never
calls Gemini and refuses a database that is not on localhost.

```bash
cargo build
DATABASE_URL_TEST=postgres://user:pass@127.0.0.1:5432/baaton_test \
PSQL="psql postgres://user:pass@127.0.0.1:5432/baaton_test" \
./tests/ai_key_removed.sh target/debug/baaton-api
```

## Deferred — integration test for publish → enqueue → Octocrab loop

A proper integration test for the agent-session → `github_sync_jobs` enqueue
loop would assert, against a real Postgres pool, that:

1. `publish` on a session with `pr_url` set inserts a `post_run_comment` row.
2. `update` to `status=completed` on a public session with `pr_url` enqueues
   a row.
3. `update` that changes `pr_url` clears `pr_comment_id` (so the next comment
   doesn't try to PATCH a stale GitHub comment that lives on the old PR).

This requires non-trivial scaffolding that does not exist yet:

- A `DATABASE_URL_TEST` pointing at a throwaway Postgres
  (or testcontainers-rs spinning one up per run).
- A migration runner invocation in test setup (`sqlx::migrate!` against the
  test pool).
- Org/project/issue/session fixtures (per test, with cleanup or transaction
  rollback).
- A way to run the axum router in-process (or extract the relevant handlers
  into pure-async fns that take `&PgPool` directly).

**Estimate:** half a day to set up properly — out of scope for the initial
post-launch hardening pass.

**Until then:** the predicate at the heart of the loop
(`should_enqueue_pr_comment`) is unit-tested in isolation, and the smoke
script (`smoke.sh`) provides black-box coverage of the public surface
(SSR, OG, public/runs/{token}, agent-sessions CRUD).
