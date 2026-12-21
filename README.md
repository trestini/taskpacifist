# Taskpacifist

Remote, Taskwarrior-compatible task manager. The server is the source of truth;
the `tp` binary is an HTTP client that can also start the embedded server via
`tp server` (enabled by the default `server` Cargo feature).

- API contract: [`openapi.yaml`](./openapi.yaml) (OpenAPI 3.2.0)
- Persistence: embedded [Turso Database](https://github.com/tursodatabase/turso)
  via the `turso` crate (no SQLx)

## Acknowledgements

Taskpacifist is an independent project inspired by and built for compatibility
with [Taskwarrior](https://taskwarrior.org/). Its command-line interface, data
model, configuration semantics and golden behaviors were modeled after
Taskwarrior, and this project is very grateful to the Taskwarrior project and
its contributors for creating and maintaining such a thoughtful, open-source
tool.

Taskpacifist is not affiliated with, endorsed by, or otherwise connected to the
Taskwarrior project or its maintainers. References to Taskwarrior are made only
to describe compatibility goals and behavior parity.

## Workspace

- `crates/core` — domain model, date expressions, filter parser/evaluator,
  urgency, virtual tags, sorting
- `crates/api` — wire DTOs shared with the OpenAPI contract
- `crates/server` — Axum HTTP server library, Turso storage, handlers, embedded
  server entry point
- `crates/cli` — Taskwarrior-style CLI (`tp` binary, the single workspace
  binary) using the HTTP API, with `tp server` behind the `server` feature

## Running

Server:

```sh
TASKPACIFIST_TOKEN=dev-token \
cargo run -- server \
  --addr 127.0.0.1:8080 \
  --db ./taskpacifist.db \
  --timezone America/Sao_Paulo
```

`tp server` accepts `--addr`, `--db`, `--timezone`, `--token` (repeatable),
`--tokens` (comma-separated `token[:profile]`), `--backup-dir` and
`--backup-keep`. Flags override the corresponding environment variables and
defaults; `tp server --help` lists every option.

CLI:

```sh
TASKPACIFIST_URL=http://127.0.0.1:8080 \
TASKPACIFIST_TOKEN=dev-token \
cargo run -- list
```

The `server` feature is enabled by default. Build a thin HTTP-only client with
`cargo build -p taskpacifist-cli --no-default-features`; in that build
`tp server` exits with a usage error explaining that server support is not
compiled in.

Server environment variables:

| Variable | Default | Meaning |
|---|---|---|
| `TASKPACIFIST_ADDR` | `127.0.0.1:8080` | Listen address |
| `TASKPACIFIST_DB` | `taskpacifist.db` | Turso database file (use `:memory:` for ephemeral) |
| `TASKPACIFIST_TOKEN` | unset | Single bearer token mapped to profile `default` |
| `TASKPACIFIST_TOKENS` | unset | Comma list of `token:profile` pairs |
| `TASKPACIFIST_TIMEZONE` | `UTC` | Default IANA time zone |
| `TASKPACIFIST_MAX_BODY_BYTES` | `16777216` | Global request body cap |
| `TASKPACIFIST_MAX_TASK_BYTES` | `1048576` | Body cap for `/api/v1/tasks` and task action routes |
| `TASKPACIFIST_MAX_IMPORT_BYTES` | `max_body` | Body cap for `/api/v1/import` |
| `TASKPACIFIST_MAX_QUERY_BYTES` | `1048576` | Body cap for QUERY and other routes |
| `TASKPACIFIST_MAX_CONFIG_BYTES` | `262144` | Body cap for `/api/v1/config` |
| `TASKPACIFIST_RATE_LIMIT_RPS` | `100` | Per-principal token refill rate (`0` disables rate limiting) |
| `TASKPACIFIST_RATE_LIMIT_BURST` | `200` | Per-principal token bucket size |
| `TASKPACIFIST_AUDIT` | `on` | Persist mutating requests to the audit log |
| `TASKPACIFIST_AUDIT_MAX_ENTRIES` | `10000` | Per-profile audit entries retained (`0` disables pruning) |
| `TASKPACIFIST_HOOK_TIMEOUT_MS` | `30000` | Per-hook execution timeout (`0` disables) |
| `TASKPACIFIST_HOOK_SESSION_TTL_SECS` | `300` | Idle hook session lifetime before garbage collection |
| `TASKPACIFIST_HOOK_MAX_SESSIONS` | `1024` | Upper bound of live hook sessions (oldest evicted first) |
| `TASKPACIFIST_REQUEST_TIMEOUT_MS` | `60000` | Request timeout returning 504 `gateway_timeout` (`0` disables); timed-out handlers finish safely in the background |
| `TASKPACIFIST_SHUTDOWN_TIMEOUT_SECS` | `10` | Graceful shutdown drain window for in-flight requests after SIGINT/SIGTERM |
| `TASKPACIFIST_BACKUP_DIR` | unset | Copy the database file into this directory on startup before opening/migrating it |
| `TASKPACIFIST_BACKUP_KEEP` | `5` | Number of timestamped startup backups to retain (`0` keeps all) |
| `TASKPACIFIST_CORS_ORIGIN` | unset | Allowed browser origin(s) for CORS: `*`, a single origin, or comma-separated origins; unset disables CORS |

CLI environment variables:

| Variable | Default | Meaning |
|---|---|---|
| `TASKPACIFIST_URL` | `http://127.0.0.1:8080` | Server URL (`/api/v1` is appended when missing) |
| `TASKPACIFIST_TOKEN` | unset | Bearer token sent to the server |

If no tokens are configured on the server, authentication is disabled and
requests use the `default` profile. When the server cannot be reached, `tp`
prints a friendly error naming the configured URL and reminding you to check
that the server is running and that `TASKPACIFIST_URL` is correct.

## CLI commands

The binary is named `tp` and accepts Taskwarrior-style arguments:

```sh
tp add Buy milk project:Home +errand due:tomorrow
tp list
tp next
tp 1 modify project:Work priority:H +urgent
tp 1 annotate waiting for supplier
tp 1 done
tp rc.confirmation=off 2 delete
tp 2 duplicate
tp 2 annotate waiting for supplier
tp 2 done
tp rc.confirmation=off 3 purge
tp undo
tp stats
tp summary
tp history.monthly
tp ghistory.weekly
tp calendar 12 2026
tp calendar 2026 y
tp timesheet
tp burndown.daily
tp calc 'today + 2d'
tp 1 append "more detail"
tp ids
tp show dateformat
tp project:Work export
tp context define work project:Work && tp context work
tp config report.list.sort due+,priority-
tp import tasks.json
```

Supported commands:

- Reports: `list`, `ls`, `long`, `minimal`, `next`, `ready`, `waiting`,
  `active`, `all`, `blocked`, `blocking`, `unblocked`, `completed`, `overdue`,
  `oldest`, `newest`, `recurring`.
- Task operations: `add`, `modify`, `done`/`complete`, `delete`/`rm`, `start`,
  `stop`, `annotate`, `denotate`, `duplicate`/`dup`, `purge`, `append`,
  `prepend`, `log`, `edit`, `undo`.
- Metadata and configuration: `info`, `version`, `config`, `show`,
  `columns`, `reports`, `udas`, `projects`, `tags`, `context`, `ids`, `uuids`,
  `diagnostics`, `aliases`/`_aliases`, `attributes`/`_zshattributes`,
  `commands`, `get`/`_get`, `unique`/`_unique`, `urgency`/`_urgency`,
  `color`/`colors`, `logo`, `news`.
- Analytics: `stats`, `summary`, `history.{daily,weekly,monthly,annual}`,
  `ghistory.{daily,weekly,monthly,annual}`,
  `burndown.{daily,weekly,monthly,annual}`, `timesheet`/`ts`, `calendar`/`cal`.
  `history` aliases `history.monthly`, `ghistory` aliases `ghistory.monthly`,
  and `burndown` aliases `burndown.weekly`.
- Data and tools: `export`, `count`, `import`, `sync` (stub informativo),
  `calc`, `exec`/`execute`.

`rc.key=value` overrides are accepted anywhere and forwarded as server request
overrides. `edit` opens the task description in `$VISUAL`/`$EDITOR`.
`calendar` accepts `[due | <month> <year> | <year>] [y]`; in an interactive
terminal it supports `n`/`p`/`t`/`q` navigation. Reports honor Taskwarrior
column modifiers (for example `due.countdown`, `project.parent`,
`description.truncated_count`), date formats, hidden empty columns,
`print.empty.columns`, minimal-report grouping breaks, row colors and
`rc._forcecolor=on`/`rc.color=off`.

## Implemented API

- `GET /api/v1/info`
- `GET /api/v1/config`, `PATCH /api/v1/config` (with per-request `rc=key=value` overrides)
- `POST /api/v1/tasks`, `GET|PATCH|DELETE /api/v1/tasks/{id}` with ETag / `If-Match` /
  `If-None-Match`
- `POST /api/v1/tasks/{id}/complete`, `/start`, `/stop`
- `GET /api/v1/tasks` and `QUERY /api/v1/tasks` (Taskwarrior filter syntax or structured
  JSON filter expressions, reports `list`/`next`/`ready`/`waiting`, sorting,
  cursor pagination)
- `QUERY /api/v1/count`
- `QUERY /api/v1/export` (Taskwarrior JSON or NDJSON), `POST /api/v1/import`
- `POST /api/v1/tasks/actions` — bulk complete/delete/start/stop/purge/modify/
  annotate/denotate/duplicate with atomic (default) or best-effort execution
- `POST /api/v1/tasks/{id}/duplicate`, `POST /api/v1/tasks/{id}/purge`
- `POST /api/v1/tasks/{id}/annotations`, `DELETE /api/v1/tasks/{id}/annotations/{index}`
- `GET /api/v1/undo`, `POST /api/v1/undo` — snapshot-based undo journal for task
  mutations (add, modify, complete, delete, start, stop, annotate, denotate,
  duplicate, purge, import and bulk actions)
- `GET /api/v1/stats`, `GET /api/v1/summary`, `GET /api/v1/history` (`period` and
  `filter`), `GET /api/v1/timesheet`, `GET /api/v1/calendar`, `GET /api/v1/burndown`
  (`period`, `cumulative` and `filter`)
- `GET /api/v1/projects`, `GET /api/v1/tags`, `GET /api/v1/reports`
- `GET/PUT/DELETE /api/v1/contexts`, `GET/PUT /api/v1/contexts/active`
- `GET /health` (server root), `GET /api/v1/metrics`, `GET /api/v1/audit`
- `POST /api/v1/hooks/launch`, `POST /api/v1/hooks/exit` (CLI hook sessions)

Urgency reads the standard Taskwarrior configuration keys (`urgency.*.coefficient`,
`urgency.age.max`, `urgency.inherit`, `urgency.uda.*`, `urgency.user.project.*`,
`urgency.user.tag.*`, `urgency.user.keyword.*`) from server config and per-request
`rc.` overrides.

Recurrence follows Taskwarrior 3's template model: adding a task with `recur`
and `due` creates a `recurring` template, and queries materialize child
instances with `parent`, `rtype` and `imask`, updating the template's `mask`
(`-` pending, `+` completed, `X` deleted, `W` waiting). Materialization respects
`recurrence`/`recurrence.limit`, `gc`, `until`, and periodic vs chained
semantics; calendar months clamp to the last valid day. Expired `wait`
timestamps are materialized as pending on reads.

Recurring-series operations honor `recurrence.confirmation` (`prompt` by
default, or `yes`/`no` and their boolean spellings) and per-request `rc.`
overrides. Deleting, modifying, appending, prepending or annotating a
recurrence child can cascade to pending siblings and the parent template;
modifying a template cascades to active children; appending, prepending or
annotating a template affects only the template. Purging a template is rejected
while any child is not deleted, and confirmed purges remove deleted children
together with the template. In the CLI, `prompt` asks interactively on stdin
with Taskwarrior's wording (declining or reaching EOF leaves the series
untouched); direct API calls can answer explicitly with the
`X-Recurrence-Confirmation: yes|no` header. `TaskModification` also accepts
`appendDescription` and `prependDescription` intent fields so cascades append or
prepend independently to every affected task.

Mutating requests accept `Idempotency-Key`; successful responses are replayed
with `Idempotent-Replayed: true`, and reusing a key with a different request
returns 422.

## Taskwarrior hooks

Hooks run server-side when `hooks` is enabled (default `on`). Executable files
are discovered directly in `hooks.location`, or in `<data.location>/hooks`
(default `~/.task/hooks`), sorted lexicographically. A script participates in an
event when its path contains `/<event>` (for example `on-add.01.py`). Events:

- `on-launch` and `on-exit` wrap each `tp` invocation. The CLI opens a hook
  session with `POST /api/v1/hooks/launch` and closes it with `POST /api/v1/hooks/exit`;
  failure of a launch/modify/add hook aborts the invocation and skips `on-exit`.
- `on-add` runs for new tasks (`add`, `log`, `duplicate`, `import` of new tasks,
  materialized recurrence children).
- `on-modify` runs for mutations and cascades (`modify`, `done`, `delete`,
  `start`, `stop`, `annotate`, `denotate`, `import` merges, recurrence mask
  updates).

Each script receives `api:2`, `args:`, `command:`, `rc:`, `data:` and `version:`
arguments, task JSON on stdin (`on-add`: one task; `on-modify`: original and
modified; `on-exit`: changed tasks) and must emit task JSON on stdout;
`on-launch`/`on-exit` must emit no task JSON. Multiple hooks chain: the next
script sees the previous script's output. Non-JSON stdout and script stderr are
returned as feedback footnotes on stderr by the CLI. A nonzero exit, missing or
invalid JSON, wrong task UUID, or wrong task count aborts the command with CLI
exit code 4 (API problem `hook_error`) and rolls back the mutation. A hook
exceeding `TASKPACIFIST_HOOK_TIMEOUT_MS` is killed and reported as `hook_error`.
Direct API calls run `on-add`/`on-modify`; `on-launch`/`on-exit` require a CLI
hook session. Sessions are pruned on launch/exit by age and by the
`TASKPACIFIST_HOOK_MAX_SESSIONS` cap (oldest evicted first).

## Taskwarrior parity notes

- `nag` (default `You have more urgent tasks.`) is emitted as feedback after
  `complete`/`start` when a modified task is not tagged `nonag` and another
  READY task has strictly higher urgency; set `nag=` to disable.
- Hooks, recurrence masks/templates, urgency configuration/inheritance,
  filters, reports, contexts, aliases, undo, log/append/prepend/purge and
  import/export follow Taskwarrior 3 behavior as covered by golden tests.
  Hook output validation errors, chained hook propagation and empty selection
  errors mirror Taskwarrior; validation errors exit with code 2 and hook
  failures with code 4.

## Production hardening

- Per-principal token-bucket rate limiting returns `429` problem
  `rate_limited` with `Retry-After`, `X-RateLimit-Limit` and
  `X-RateLimit-Remaining`; `/health` is exempt. Allowed responses also include
  the rate limit headers.
- Dedicated body size limits are enforced per endpoint, returning `413`
  `payload_too_large` before the handler runs.
- CORS is disabled by default and enabled by setting `TASKPACIFIST_CORS_ORIGIN`
  to `*`, one origin (`https://app.example.com`), or a comma-separated list.
  Preflight requests allow the Taskpacifist methods (including `QUERY`) and
  request headers (`Authorization`, `Content-Type`, `If-Match`,
  `Idempotency-Key`, hook and time-zone headers), and responses expose
  `X-Request-Id`, rate-limit headers, `Retry-After`, `ETag`, `Location` and hook
  feedback headers.
- Mutating requests are recorded in a persistent `audit_log` table with a
  generated or propagated `X-Request-Id` (returned on every response), actor
  profile, timestamp, method, path and status, independent of the undo journal.
  `GET /api/v1/audit?limit=N` lists entries for the authenticated profile; filters
  (`method`, `path`, `status`, `request_id`, `since`, `until`) and `offset`
  pagination return a `total` count. Per-profile retention is capped by
  `TASKPACIFIST_AUDIT_MAX_ENTRIES`.
- Structured request logs include request id, method, path, status, latency and
  profile. `GET /api/v1/metrics` exposes request/error/rate-limit/mutation counters,
  active requests (`in_flight`), average/max latency and uptime; `GET /health`
  verifies database connectivity.
- Requests exceeding `TASKPACIFIST_REQUEST_TIMEOUT_MS` return `504`
  `gateway_timeout` without cancelling a running transaction or hook. SIGINT and
  SIGTERM trigger graceful shutdown with a drain window of
  `TASKPACIFIST_SHUTDOWN_TIMEOUT_SECS`.
- Schema changes are applied through versioned, idempotent migrations recorded
  in `schema_migrations`. When `TASKPACIFIST_BACKUP_DIR` is set, the server
  copies the existing database file there before opening/migrating it and
  rotates timestamped backups according to `TASKPACIFIST_BACKUP_KEEP`.

## CI, packaging and release

- `.github/workflows/ci.yml` runs formatting, clippy and the workspace test
  suite on Linux x86_64 and Linux arm64 when a pull request targeting a
  `release/*` branch is opened or updated. When such a pull request is merged,
  it appends the feature pull request details to the open draft release pull
  request body.
- `.github/workflows/release.yml` runs when a pull request from a `release/*`
  branch is merged into `main`. It validates that the `Cargo.toml` workspace
  version matches the release branch name, builds the single release binary
  (`tp`), creates the `v<version>` tag at the merge commit and attaches Linux
  x86_64, Linux arm64 and macOS arm64 archives to the GitHub release. Release
  notes use the release pull request body, falling back to generated notes when
  the body is empty.
- `Dockerfile` builds a minimal runtime image running `tp server`, exposing
  port `8080` with the database volume at `/data`:

  ```sh
  docker build -t taskpacifist .
  docker run -p 8080:8080 -v taskpacifist-data:/data -e TASKPACIFIST_TOKEN=dev-token taskpacifist
  ```

- `packaging/taskpacifist.service` is a sample systemd unit running
  `tp server` with startup backups enabled and graceful SIGTERM shutdown.

Out of scope: offline synchronization/replication and a full-screen interactive
TUI. O Taskwarrior original também não possui TUI embutida; o comando `sync`
permanece apenas como stub informativo de compatibilidade.

Intentional differences from Taskwarrior 3:
- Numeric task ids are stable and never recycled or renumbered; closed tasks are
  still exported with id 0.
- `alias.<name>` entries from the effective configuration (including rc
  overrides) expand recursively in command and filter positions; expansion
  stops at `--` and is bounded to prevent alias cycles.
- Reports defined through `report.<name>.columns` can be invoked directly by
  report name or through `tp custom <name> [filter]`.

Known compatibility differences from Taskwarrior 3:
- Filter case sensitivity follows `search.case.sensitive` (default `1`).
  Pattern operators (`has`/`contains`, regex, `startswith`/`endswith`, `word`
  and bare-word description matching) toggle with the setting, while equality
  checks, tags and status keep Taskwarrior's exact behavior. Color keyword and
  project rules and `denotate` also follow the setting.
- Chained recurrence accepts `rtype:chained` and advances from the terminal
  child's end date; Taskwarrior 3.6 rejects `rtype:chained` input.

## Tests

```sh
cargo test --workspace
```

`crates/cli/tests/golden.rs` contains golden compatibility tests that run both
Taskpacifist and the real `task` 3.x binary in isolated environments and compare
normalized exports, filters, counts, date expressions, modifications,
annotations, dependencies, recurrence templates/masks/until/duplicates and
recurrence confirmation cascades, configurable urgency and inheritance,
start/stop, duplicate, complete, delete, purge, log, append/prepend, hooks
(including chaining, feedback and failure exit codes) and undo.
If a Taskwarrior 3.x binary is not on `PATH`, those tests are skipped.
