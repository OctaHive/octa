## 0.11.4 - 2026-12-08

### Fixed

- Mask recognized credential markers and named credential fields before retaining Codex traces. This prevents a command that prints a credential example from causing Factory to reject its trace.
- Redact affected fields in native JSON answers while preserving the structured result and ordinary command metadata.

## 0.11.3 - 2026-12-01

### Fixed

- Preserve the Codex process exit status in the diagnostic when it exits before emitting a terminal event.
- Retain up to 64 KiB of Codex stderr in private run records, mask known task secrets, and mark truncation. The file stays outside published artifacts and live events.

## 0.11.2 - 2026-12-01

### Fixed

- Preserve the reason for a rejected Codex event stream in step diagnostics, including when process cleanup or diagnostic archive retention also fails.
- Keep processing commands when a compatible plugin sends an unfamiliar optional diagnostic code.

### Compatibility

- New executions emit event schema v6 with an optional `failure_code` on step errors. Consumers must qualify v6 before selecting this runtime. The frozen v5 schema remains available for retained journals.
- Runner protocol 3, plugin protocol 2 and supported Codex CLI 0.161.0 remain unchanged. Existing plugin binaries can omit `failure_code`.

## 0.11.1 - 2026-11-29

### Fixed

- Observe exited Codex processes even when Unix child-exit notifications are blocked or missed, so a finished process cannot keep a task waiting until its deadline.

## 0.11.0 - 2026-11-29

### Added

- Retain the full sanitized Codex command invocation alongside its started/completed operation events so authorized operator consoles can show which command is running or failed, including multi-line scripts.

### Fixed

- Replace anonymous command-start progress with the detailed command event instead of emitting duplicate status entries.
- Preserve public command boundaries for silent steps while removing their private invocation text and message identity.

### Compatibility

- Private command text uses the existing optional `progress.message_id` and `progress.message` fields. Public operation observations remain unchanged and contain no command arguments or output.
- Known secret values are removed before command normalization and retention. Older events without invocation text keep their generic presentation.
- Event schema v5, runner protocol 3, plugin protocol 2 and supported Codex CLI 0.161.0 remain unchanged.

## 0.10.0 - 2026-11-23

### Added

- Retain sanitized Codex model-message chunks in the ordered event stream, with distinct bounded identities instead of replacing earlier messages with progress updates.

### Fixed

- Preserve model-message ordering for delayed consumers, UTF-8 chunk boundaries, stdout-silence settings and secret redaction without relabeling command output as model messages.
- Let active consumers drain buffered plugin-message bursts without a false queue overflow; stalled consumers retain the bounded per-command failure policy.

### Security

- Update the locked QUIC and URL dependencies to address the vulnerabilities reported by the release security audit.

### Compatibility

- Release artifacts and coverage checks use Rust 1.100.0; tests and Clippy also run on the latest stable compiler.
- New runs advertise event schema v5 with optional `progress.message_id`. The frozen v4 schema remains available for historical readers; consumers must qualify support for v5 before selecting the updated runtime.
- Runner protocol 3, plugin protocol 2, Codex result format and supported Codex CLI 0.161.0 remain unchanged. This message history does not claim full ATIF capture or turn private model text into public operation evidence.

## 0.9.0 - 2026-11-08

### Added

- Codex tasks can select an explicit task-relative execution workspace and bounded writable directories. Read-only task resources and plugin-owned output paths retain their original locations. Runtimes advertise `codex.execution-workspace.v1` for compatibility checks.

### Fixed

- Explicitly selected MCP tools can execute unattended when the required blocking host authorizer is installed. The host hook still authorizes every invocation; unlisted tools and invocations without that hook keep their existing approval behavior.
- Build the macOS ARM64 release on the supported macOS 15 runner after retirement of macOS 14.

### Compatibility

- Existing task settings and plugin/runner protocols remain compatible. Omitting `execution_workspace` preserves the previous working-directory behavior. Workspace paths must name existing, link-free directories inside the task root; the outer execution owner remains responsible for filesystem isolation.
- Supported Codex CLI remains 0.161.0. Release manifests and compatibility metadata include the new workspace capability.

## 0.8.0 - 2026-10-28

### Added

- Advertise `codex.native-mcp-evidence.v1` for bounded native MCP calls and consumed results in ordinary run-record Artifacts, including after cancellation, timeout or failed native result validation.

### Changed

- Codex trace and provenance records use format 2. Trace events include local observation timestamps; provenance identifies capture lifecycle, coverage, terminal presence, record count and the exact trace digest. Consumers of these files must support format 2 before upgrading.
- Failed and cancelled task results retain validated trace/provenance Artifact declarations for Agent output collection without publishing semantic outputs, result reports or cache entries.

### Compatibility

- Codex result format 1, plugin protocol 2, runner protocols, and supported Codex CLI 0.161.0 remain unchanged. Capture coverage describes only emitted native events; absent remote coverage or revisions remain unknown.

## 0.7.3 - 2026-10-28

### Fixed

- Place the Codex root approval option before `exec`, so the pinned native CLI accepts generated invocations.
- Accept the final completed assistant message preceding `turn.completed` as the native execution result. Reuse existing secret sanitization, byte limits and JSON Schema validation for plain and structured results.
- Preserve queued command completion when its progress channel closes, preventing intermittent `Connection closed` failures after successful short commands.

### Security

- Update the cache compression dependency to zstd 0.14.3 and its patched native bindings, resolving reported stream-context disclosure and decompression memory-safety vulnerabilities.

### Compatibility

- Supported Codex CLI 0.161.0, sandbox/approval policy, MCP configuration and all plugin/runner protocol versions remain unchanged.

## 0.7.2 - 2026-10-25

### Fixed

- Include Codex executable qualification and app-server model queries in one 10-second discovery deadline. A slow or stalled runtime returns unavailable model metadata and is terminated through the existing process owner; its stderr drain is cancelled as well.

### Compatibility

- Model catalogs, manual model entry, task execution and all plugin/runner protocol versions remain unchanged.

## 0.7.1 - 2026-10-25

### Added

- Plugins can expose bounded advisory model catalogs and parameter schemas through the existing plugin connection and `--describe-models`. Model identifiers remain open for explicit manual selection.
- Codex discovers model suggestions and per-model reasoning options from the operator-selected runtime without starting a task, inference turn or run records. Explicit refresh returns current metadata; unavailable discovery remains distinguishable from an empty catalog.

### Compatibility

- Model names and support remain runtime-owned. Suggestions are not an entitlement check or an exhaustive allowlist; execution reports an unsupported choice without selecting another model.
- Existing runner and plugin protocol versions, task execution, usage reporting and plugins without model discovery remain compatible. The Codex plugin advertises `model-catalog.v1`.

## 0.7.0 - 2026-10-24

### Added

- Codex tasks accept a finite set of extra CLI arguments and explicit HTTP/stdio MCP servers with selected tools, required startup and existing public/secret environment mappings.
- The plugin and release compatibility metadata advertise `codex.task-runtime-settings.v1` so callers can qualify support before dispatch.

### Compatibility and security

- Existing task fields, runner/plugin protocols, observations and usage records remain compatible. Omitting the new settings keeps the previous command; an explicit MCP map skips the user config. The outer Agent/backend must isolate other Codex configuration layers for exact MCP selection.
- Task arguments cannot replace sandbox, approval, hook, model or output controls. MCP bearer credentials require an explicit secret mapping and HTTPS, and credential values stay out of argv and audit records.
- External integration catalogs and authorization remain caller-owned; no OctaCity dependency or connection registry is introduced.
- Update Tokio to 1.53.3 for RUSTSEC-2026-0386 and register the owned raw-input descriptor with its explicit lifetime contract.

## 0.6.0 - 2026-10-20

### Added

- Codex reports bounded public command and file-operation observations through the existing plugin and runner event channel, with original observation times, safe outcomes and output references.
- Release manifests and compatibility metadata advertise the qualified observation capability; release checks reject missing capabilities.

### Changed

- Rust consumers constructing plugin/output `ProgressUpdate` values must initialize the new optional `observation` field. Use `None` for ordinary progress. Runner protocol 3, event schema 4 and plugin protocol 2 remain unchanged.
- Public operation observations use the existing ordered bounded output queue so delayed consumption cannot replace start/completion events with the latest progress update. Missing measurements remain unknown; summaries grant no acceptance authority.

### Security

- Update QUIC and TLS dependencies to patched versions of quinn-proto, rustls, rustls-webpki and webpki-roots.

## 0.5.1 - 2026-10-08

### Added

- Added an opt-in, capability-advertised blocking Codex `PreToolUse` hook that invokes one fingerprinted operator-selected authorization helper without exposing a task-controlled executable path.

### Changed

- Updated the exact supported Codex CLI release from `0.130.0` to stable `0.161.0`; prerelease and unqualified versions remain rejected before task inputs or credentials are exposed.

## 0.5.0 - 2026-10-06

### Highlights

- Added the official `codex` task plugin for bounded unattended Codex CLI execution through the existing Octa plugin and runner protocols.
- Added strict prompt, environment, structured-result, deliverable, audit-record, and supported Codex CLI `0.130.0` contracts without introducing an OctaCity-specific execution path.
- Added sanitized bounded JSONL progress, complete process-tree cancellation, schema-validated results, and generic artifact/report publication for Codex tasks.
- Added automatic local task-result caching for explicitly cacheable CLI task graphs while keeping headless runner caching explicitly negotiated.

### Important changes

- Release archives now contain `octa_plugin_codex`, `codex.plugin.yml`, and the matching `Octa.lock` entry on every supported platform. Codex CLI and its authentication remain operator-installed inputs and are not bundled.
- `OCTA_CODEX_EXECUTABLE` must identify an absolute operator-protected Codex CLI `0.130.0` executable. Unsupported or mutable executable identities are rejected before task inputs or credentials are exposed.
- Codex tasks are non-cacheable by default. Any explicit cache configuration remains the workflow author's responsibility and must describe all relevant model, tool, and external-service inputs.

## 0.4.0 - 2026-09-15

### Highlights

- Added a headless `octa-runner` with a versioned JSONL protocol, structured events and results, cancellation, bounded I/O, and capability discovery for remote agents.
- Added portable task-result caching with content-addressed local storage, concurrent publication, crash-safe restoration, garbage collection, explicit capacity limits, and an optional HTTP remote cache.
- Added plugin-provided cache file contracts so specialized plugins can declare semantic inputs and outputs without duplicating them in every task.
- Added structured task outputs, artifacts, reports, diagnostics, and byte-accurate output streaming across the CLI, embedded runtime, and runner.
- Added reproducible plugin manifests and lock files with protocol compatibility, platform declarations, and executable digest verification.
- Added environment, file, process, and Vault secret providers with bounded values and centralized redaction.
- Improved execution and cache hot paths and added repeatable performance comparisons with go-task.

### Important changes

- The runner protocol is now version 3. Integrations using an earlier runner protocol must migrate before launching this release.
- The old timestamp/hash freshness cache has been replaced by an explicit task-result cache. Add `cache: {}` to opt a task into result reuse.
- Cache identity now includes the resolved task, inputs, selected environment, runtime, arguments, and exact plugin implementations. Existing cache state is not reused.
- Plugin installations intended for reproducible or agent execution must provide compatible manifests and a verified `Octa.lock`.

## 0.3.0 - 2026-09-04

### Highlights

- Added automatic monorepo discovery with cached project hierarchies and colon-based task namespaces.
- Added task and command conditions, deferred commands, timeouts, fail-fast execution, watch mode, and configurable concurrency.
- Added output-aware freshness checks, source and output exclusions, hash and timestamp strategies, and hierarchical `.octaignore` files.
- Added ordered, required, interactive, secret, shell-backed, and dynamically constrained variables, including CLI variable overrides.
- Added Octafile- and task-level dotenv loading, plugin-backed template evaluation, and file-backed template tasks.
- Added platform and architecture selectors for tasks, commands, and interpolated include paths.
- Added plugin task annotations, plugin-provided validation schemas, and configurable default command plugins.
- Added task search, default task execution, improved Octafile discovery, and automatic creation of task directories.
- Replaced platform-specific command shells with the cross-platform Brush shell and bundled commonly used core utilities.

### Important changes

- Shell commands now use Bash-compatible Brush syntax on every platform. Windows `cmd.exe` syntax such as `%NAME%`, `if exist`, and `exit /B` must be replaced with their Bash equivalents.
- The shell plugin bundles `base64`, `cat`, `cp`, `ls`, `mkdir`, `mktemp`, `mv`, `rm`, `sleep`, and `touch`, so these commands no longer require separate installation on Windows.

## 0.2.0 - 2025-01-20
Support for a plugin system for executors within tasks has been implemented. Built-in functionality for running the templating engine and shell commands has been moved to plugins

- First release

## 0.1.0 - 2024-12-22

- First release
