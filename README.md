# Taskpacifist

Remote, Taskwarrior-compatible task manager. The server is the source of truth;
the CLI (`tp` binary) is a thin HTTP client.

- API contract: [`openapi.yaml`](./openapi.yaml) (OpenAPI 3.2.0)
- Persistence: embedded [Turso Database](https://github.com/tursodatabase/turso)
  via the `turso` crate (no SQLx)

## Workspace

- `crates/core` — domain model, date expressions, filter parser/evaluator,
  urgency, virtual tags, sorting
- `crates/api` — wire DTOs shared with the OpenAPI contract
- `crates/server` — Axum HTTP server, Turso storage, handlers
- `crates/cli` — Taskwarrior-style CLI (`tp` binary) using the HTTP API

## Running

Server:

```sh
TASKPACIFIST_ADDR=127.0.0.1:8080 \
TASKPACIFIST_DB=./taskpacifist.db \
TASKPACIFIST_TOKEN=dev-token \
TASKPACIFIST_TIMEZONE=America/Sao_Paulo \
cargo run -p taskpacifist-server
```

CLI:

```sh
TASKPACIFIST_URL=http://127.0.0.1:8080 \
TASKPACIFIST_TOKEN=dev-token \
cargo run -p taskpacifist-cli --bin tp -- list
```

Server environment variables:

| Variable | Default | Meaning |
|---|---|---|
| `TASKPACIFIST_ADDR` | `127.0.0.1:8080` | Listen address |
| `TASKPACIFIST_DB` | `taskpacifist.db` | Turso database file (use `:memory:` for ephemeral) |
| `TASKPACIFIST_TOKEN` | unset | Single bearer token mapped to profile `default` |
| `TASKPACIFIST_TOKENS` | unset | Comma list of `token:profile` pairs |
| `TASKPACIFIST_TIMEZONE` | `UTC` | Default IANA time zone |

CLI environment variables:

| Variable | Default | Meaning |
|---|---|---|
| `TASKPACIFIST_URL` | `http://127.0.0.1:8080` | Server URL (`/v1` is appended when missing) |
| `TASKPACIFIST_TOKEN` | unset | Bearer token sent to the server |

If no tokens are configured on the server, authentication is disabled and
requests use the `default` profile.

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
- Data and tools: `export`, `count`, `import`, `sync`, `calc`, `exec`/`execute`.

`rc.key=value` overrides are accepted anywhere and forwarded as server request
overrides. `edit` opens the task description in `$VISUAL`/`$EDITOR`.
`calendar` accepts `[due | <month> <year> | <year>] [y]`; in an interactive
terminal it supports `n`/`p`/`t`/`q` navigation. Reports honor Taskwarrior
column modifiers (for example `due.countdown`, `project.parent`,
`description.truncated_count`), date formats, hidden empty columns,
`print.empty.columns`, minimal-report grouping breaks, row colors and
`rc._forcecolor=on`/`rc.color=off`.

## Implemented API

- `GET /v1/info`
- `GET /v1/config`, `PATCH /v1/config` (with per-request `rc=key=value` overrides)
- `POST /v1/tasks`, `GET|PATCH|DELETE /v1/tasks/{id}` with ETag / `If-Match` /
  `If-None-Match`
- `POST /v1/tasks/{id}/complete`, `/start`, `/stop`
- `GET /v1/tasks` and `QUERY /v1/tasks` (Taskwarrior filter syntax or structured
  JSON filter expressions, reports `list`/`next`/`ready`/`waiting`, sorting,
  cursor pagination)
- `QUERY /v1/count`
- `QUERY /v1/export` (Taskwarrior JSON or NDJSON), `POST /v1/import`
- `POST /v1/tasks/actions` — bulk complete/delete/start/stop/purge/modify/
  annotate/denotate/duplicate with atomic (default) or best-effort execution
- `POST /v1/tasks/{id}/duplicate`, `POST /v1/tasks/{id}/purge`
- `POST /v1/tasks/{id}/annotations`, `DELETE /v1/tasks/{id}/annotations/{index}`
- `GET /v1/undo`, `POST /v1/undo` — snapshot-based undo journal for task
  mutations (add, modify, complete, delete, start, stop, annotate, denotate,
  duplicate, purge, import and bulk actions)
- `GET /v1/stats`, `GET /v1/summary`, `GET /v1/history` (`period` and
  `filter`), `GET /v1/timesheet`, `GET /v1/calendar`, `GET /v1/burndown`
  (`period`, `cumulative` and `filter`)
- `GET /v1/projects`, `GET /v1/tags`, `GET /v1/reports`
- `GET/PUT/DELETE /v1/contexts`, `GET/PUT /v1/contexts/active`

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

Not yet implemented: Taskwarrior hooks, offline sync, and full interactive
TUI behavior.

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
start/stop, duplicate, complete, delete and undo.
If a Taskwarrior 3.x binary is not on `PATH`, those tests are skipped.
