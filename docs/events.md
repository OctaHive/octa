# Runtime event stream

`octa --output jsonl` is the supported machine interface for observing a run. Consumers must not
parse human output: terminal renderers may change their wording or layout without changing this
contract.

Every line is one UTF-8 JSON object described by the checked-in
[version 6 JSON Schema](../crates/octa-output/schema/events-v6.schema.json). The current schema and
the frozen version 1–5 schemas are embedded in `octa-output` as `EVENT_SCHEMA_V6` through
`EVENT_SCHEMA_V1`; `EVENT_SCHEMA_VERSION` is written to every new entry.

## Envelope and ordering

Every entry contains:

| Field | Meaning |
| --- | --- |
| `schema_version` | Event contract version, currently `6` |
| `sequence` | Strictly increasing position in this Octa process's output stream |
| `timestamp` | RFC 3339 emission time |
| `category` | `execution`, `diagnostic`, or `document` |
| `data` | Category-specific event payload |

All entries, including logical stderr, are emitted on process stdout. Consumers should process
them in `sequence` order. A timestamp is descriptive and is not an ordering key.

## Execution hierarchy

The execution hierarchy is explicit:

```text
run (`run_id`)
└── task invocation (`scope.id`, optional `scope.parent_task_id`)
    └── executable step (`step.id`, `step.parent_task_id`)
        ├── streamed output (`step_id`, `command_id`)
        └── transient progress (`step_id`, `command_id`)
```

- A run is one invocation of the executor and is bounded by `run_started` and `run_finished`.
- A scope is one task invocation, not merely a task name. Calling the same task twice creates two
  distinct scope IDs. A nested task's `parent_task_id` points to the calling scope; a root scope
  omits it.
- A step is one executable plugin command in the expanded plan. Its `parent_task_id` always equals
  the containing scope's `id`. Step IDs are unique within a run and remain stable for that plan's
  lifetime, but are not persistent identifiers across separate runs.
- An output or task-specific diagnostic carries `step_id` when it came from a particular step.
  `command_id` identifies the concrete plugin-protocol execution and is intentionally separate from
  the plan-level step ID.

A version-6 step error diagnostic can include a closed `failure_code` supplied by the
plugin. Associate it with the failed step in the same runner invocation.
The accompanying `message` is intended for display and can change.

A `progress` event carries a human-readable `message` plus optional `current`, `total`, and `unit`.
It is transient command state, not stdout/stderr, and is therefore not included in output capture or
the terminal result's textual outputs. Consumers may display or store progress events, but must not require one
before accepting a terminal step event. If a producer outpaces its consumer, Octa coalesces pending
updates per command and preserves the newest value; progress delivery is best-effort and never
delays terminal output. Plugins that do not support structured progress continue to work; the
`replacing` renderer falls back to the latest output line.

An output payload with `format: "bytes"` carries a base64-encoded chunk from an ordinary stdout or
stderr pipe. Chunks are ordered but may split lines and UTF-8 characters; consumers must concatenate
bytes per `command_id` and stream before decoding when complete text is required. `format:
"raw_bytes"` is reserved for an exclusive raw/PTY session. The number and boundaries of chunks are
not stable API behavior.

`artifact_registered` and `report_registered` contain paths already resolved and checked by Octa.
Paths in these events are relative to the execution workspace. The future agent must still validate
them immediately before collection because a task may modify the filesystem after registration.

## Cache lifecycle

Cache events belong to a task scope and use the canonical action digest as their correlation key:

| Event | Meaning |
| --- | --- |
| `cache_lookup_started` | The complete action identity was computed and lookup began. |
| `cache_hit` | A reusable action result and its metadata were accepted. |
| `cache_miss` | No result was selected; `reason` is a stable diagnostic identifier. |
| `cache_restore_finished` | A hit's filesystem transaction finished; zero bytes means matching outputs were already materialized. |
| `cache_publish_started` | A successful task passed its final input recheck and began publication. |
| `cache_published` | Blob-first immutable publication completed or found an identical result. |
| `cache_error` | Cache work failed and normal task execution continued; `reason` is stable and `action` is absent if identity was not available. |

The stream reports task-level transitions rather than individual blob chunks. Cache failures are
non-fatal unless cancellation is requested, so consumers must use the task's terminal result—not
the presence of `cache_error`—to determine build success.

Scope and step declarations are emitted in plan declaration order before scheduling. A scope starts
when its first DAG node is considered for execution. A step starts only after it has acquired
scheduler capacity; condition and cache evaluation are part of the started step. A
normally executed step follows
`step_declared → step_started → step_finished`. Work cancelled before it starts can go directly from
declared to a terminal `step_finished` event. `scope_finished` is emitted only after all of the
scope's steps have reached a terminal state. A deferred command is represented by its own child
scope; if it calls a task, that task is a child of the deferred-command scope. Following
`parent_task_id` therefore always reaches the task that registered the defer without losing the
cleanup boundary.

## Versioning policy

Versions 1–5 are frozen as exact external contracts. Version 4 added task cache lifecycle events
and version 2 added `progress`. Renaming or removing a field, changing a field's type
or requiredness, adding a field or event variant, or changing an enum value requires a new
`schema_version` and a new immutable schema file. Corrections that only clarify prose do not.

Consumers should reject schema versions they do not support and validate records against the
matching schema. They should correlate IDs only inside their owning run. Octa may change
human-readable messages, task labels, timestamps, and the number or size of output chunks without a
schema version change; those values are data, not protocol structure.

JSON output cannot be combined with raw/PTY mode because terminal control bytes would corrupt the
JSON Lines stream.

Resolved secret values are redacted before ordinary output, progress,
diagnostics, errors, and terminal results reach this stream. Raw/PTY execution
is rejected when resolved secrets are present because arbitrary terminal bytes
cannot provide the same guarantee. Provider configuration and trust boundaries
are documented in [secret providers](secrets.md).

## Embedded execution API

Structured observation and presentation are separate. `Console::with_event_sink` accepts an
`EventSink` alongside its `ConsoleRenderer`. The sink receives every fully sequenced
`ConsoleEntry` in global order, whether or not the renderer displays it. Presentation-only updates
used by interactive renderers are not runtime records and do not reach the sink.

The sink executes on the console writer thread. It should return promptly; an application that
sends events over a network should enqueue them into its own bounded channel and choose an explicit
backpressure policy. A sink error is returned to the event producer, but the corresponding renderer
call is still attempted.

The live event stream and the Rust `ExecutionResult` use the same `run_id`, task IDs, and step IDs.
Events are the streaming observation interface; the result returned by `Executor::execute` is the
authoritative terminal snapshot with timestamps and structured conclusions for the run, its tasks,
and their steps. Each `StepResult.outputs` map contains the typed object supplied by the plugin's
successful terminal `Completed` response except fields exported as secret. `TaskResult.outputs`
contains only public fields explicitly exported from named steps; `redacted_outputs` names secret
exports whose values remain internal to dependency resolution. `OutputReference` points back to matching output events instead of
retaining a second copy of their payloads. Expected execution failures are represented in the
snapshot, while an `ExecutorError` return means a complete snapshot could not be formed or
published.

Each returned task has a `main` or `deferred` role. A failed deferred task remains visible without
changing an otherwise successful run conclusion; failure to form or publish its terminal result is
an `ExecutorError`. A declared task that was never scheduled because a dependency failed has a
`skipped` conclusion.

`Executor::start` consumes an executor and returns an `ExecutionHandle`. The handle exposes
the run ID, a clonable `CancellationToken`, idempotent `cancel`, and `wait`/`cancel_and_wait` methods.
Dropping a live handle requests cooperative cancellation instead of detaching work silently. Use
`start_with_token` when the execution must be a child of an application-owned cancellation tree;
the handle owns a child token, so cancelling it never cancels its parent or sibling executions.

Most applications should use `ExecutionEngine::start(ExecutionRequest)` instead. The engine owns
the reusable execution dependencies and performs DAG construction before starting the executor.
Its handle therefore covers both preparation and task execution. Cancellation or configuration
failure during preparation still produces matching `RunStarted`/`RunFinished` events and a
structured terminal `ExecutionResult`; infrastructure failures remain `ExecutorError` values.

`ExecutionEngine::prepare` returns a `PreparedExecution` for callers such as the CLI that need to
declare several plans in order, inspect watch targets, or choose batch presentation before any plan
starts. Plugin discovery, plugin startup, and loading the `Octafile` are application bootstrap and
remain outside individual execution requests.

## Retained model messages

Version 5 adds optional `progress.message_id`: a bounded 64-character digest
identifying one sanitized model-message chunk. These chunks are durable responses,
not replaceable progress. They preserve input ordering and UTF-8 chunk boundaries;
consumers concatenate chunks only when presenting their original message stream.
Ordinary command stdout remains an `output` record and has no message identity.
Legacy stdout copies remain for existing text consumers. Model text obeys stdout
silence and the existing secret sanitizer; ordinary operation/status metadata
remains available for silent steps. The frozen version-4 schema is unchanged.

A message body remains private execution content. A message identity does not
qualify prose as a public operation observation, test result or acceptance fact.
This live history does not advertise the separate full ATIF capture capability,
which requires its own qualified runtime source and coverage contract.

`progress.message_id` also identifies sanitized private invocation text when the
same record contains a command `progress.observation`. It has the same private
content and stdout-silence policy as retained model text. Public operation
projections consume only the observation, never the enclosing message. The
observation keeps ordering/durability even when silence removes the message.
