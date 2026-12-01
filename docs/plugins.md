# Plugin protocol

Octa plugins are executable processes connected to the engine through a local socket. The socket
uses UTF-8 JSON Lines: every request and response is one complete JSON object followed by `\n`.
Messages use Serde's adjacent representation:

```json
{"type":"Variant","payload":{"field":"value"}}
```

The Rust definitions in [`crates/octa-plugin/src/protocol.rs`](../crates/octa-plugin/src/protocol.rs)
are the source of truth. Plugin authors should normally use the `octa-plugin` SDK and
`serve_plugin`; the wire format is documented here for compatibility and non-Rust implementations.
Release manifests and lock-file verification are documented in
[Reproducible plugins](plugin-distribution.md).

Configuration and operational requirements for the official autonomous coding
plugin are documented in [Codex task plugin](codex-plugin.md).

`Hello` carries `protocol_version: 2` independently from the Octa and plugin
package versions. Compatibility is decided from this protocol version; product
semver is informational and may differ between Octa and a plugin.

Protocol version 2 adds cache planning and preserves the JSON type of plugin
parameters through execution. It is intentionally incompatible with version
1: before cache lookup, Octa must be able to distinguish a plugin that
explicitly reports an opaque filesystem contract from an older plugin that
does not understand the request.

This private engine-to-plugin transport is distinct from Octa's public
[runtime event stream](events.md). Plugin command IDs are translated into stable plan-level step IDs
when events are emitted; event consumers do not need to implement or observe this protocol.

## Host-side process launch

`PluginManager::new` uses `LocalPluginLauncher`. Embedded hosts can instead call
`PluginManager::with_launcher` with an explicit workspace and their own `PluginLauncher`. A launcher
receives a fully resolved executable, arguments, environment additions, workspace, and socket path
in a `PluginLaunchRequest`, then
returns a `PluginProcess` exposing lifecycle control plus stdout and stderr. This keeps local Tokio
process construction and platform flags outside plugin discovery, handshake, and registry logic.
Launchers add their transport-specific socket argument but do not reinterpret script types.

## Lifecycle

A plugin connection has three phases:

1. `Hello` negotiates the plugin protocol version.
2. `Schema` registers the task key and capabilities.
3. Zero or more side-effect-free `PlanCache` requests and concurrent `Execute`
   requests are served until `Shutdown`.

Octa may also send command-scoped `Cancel`, `Stdin`, `Resize`, and `CloseStdin` messages during the
execution phase.

## Handshake

Octa sends the protocol version, its product version, and enabled features:

```json
{"type":"Hello","payload":{"protocol_version":2,"version":"0.4.0","features":[]}}
```

The plugin responds with the same protocol version and its own product version:

```json
{"type":"Hello","payload":{"protocol_version":2,"version":"0.4.0","features":[]}}
```

| Field | Type | Meaning |
| --- | --- | --- |
| `protocol_version` | integer | Wire protocol version; must equal `2` on both sides |
| `version` | string | Informational Octa or plugin package version |
| `features` | string array | Negotiated feature names; currently empty |

A protocol version mismatch terminates plugin startup. Product versions do not
participate in compatibility checks.

## Schema discovery

After the handshake Octa sends:

```json
{"type":"Schema"}
```

The plugin responds with its task key and optional capabilities:

```json
{
  "type": "Schema",
  "payload": {
    "key": "shell",
    "supports_raw": true,
    "capabilities": ["shell"],
    "input_schema": {"type": "string"},
    "output_schema": {
      "type": "object",
      "properties": {"digest": {"type": "string"}},
      "required": ["digest"],
      "additionalProperties": false
    }
  }
}
```

| Field | Type | Default | Meaning |
| --- | --- | --- | --- |
| `key` | string | required | Octafile task attribute and YAML annotation name |
| `supports_raw` | boolean | `false` | Plugin accepts raw execution and the terminal-input messages |
| `capabilities` | string array | `[]` | Generic behavior exposed independently of the plugin name |
| `input_schema` | JSON object | omitted | JSON Schema used to validate the plugin task value |
| `output_schema` | JSON object | omitted | JSON Schema used to validate successful `Completed.outputs` |

Octa compiles both schemas once while loading plugins. It validates matching tasks, annotations,
commands, and conditions against `input_schema` before execution, and validates every successful
`Completed.outputs` against `output_schema`. Because task output references are checked statically,
an output schema must describe a top-level object with explicit `properties` and
`additionalProperties: false`. Omitting a schema leaves that side of the contract unvalidated; a
task cannot export a field that the plugin has not declared.
Only fields listed in the schema's `required` array may be exported. This makes a successful
`Completed` response sufficient to resolve every declared task output without introducing a second
"possibly missing" type into task variables.

The built-in shell plugin advertises the `shell` capability. Octa uses that capability for plain
string commands, `sh:` variable values, and shell template helpers. Keys and capabilities must be
non-empty and unique across loaded plugins. Keys must not collide with Octafile syntax such as
`cmds`, `task`, `if`, `timeout`, or `defer`.

The schema key can be used as a regular field or YAML annotation:

```yaml
tasks:
  build:
    shell: cargo build

  deploy: !docker
    image: app:latest
    command: ./deploy
```

Plugin values are validated against `input_schema` and retain their JSON type in both
`PlanCache.params` and `Execute.params`. A string that contains JSON-looking text therefore remains
a string; plugins do not need to parse it again to distinguish scalar and structured task forms.

## Planning a cache contract

Before looking up a cached task, Octa sends `PlanCache` for every executable
plugin step that can observe the workspace. The request uses parameters already
validated against `input_schema`, but deliberately omits runtime variables,
secrets, and process environment so planning remains deterministic and cannot
become a second execution path:

```json
{
  "type": "PlanCache",
  "payload": {
    "id": "plan-identity",
    "request": {
      "params": {"file":"templates/app.txt"},
      "working_directory": "project",
      "target": {"os": "linux", "architecture": "x86_64"}
    }
  }
}
```

`working_directory` is portable and relative to the workspace; an empty string
means the workspace root. The target labels use Octa's normalized platform
names. A plugin that can describe the invocation completely responds with
workspace-relative input patterns and exact output roots:

```json
{
  "type": "CachePlan",
  "payload": {
    "id": "plan-identity",
    "plan": {
      "inputs": ["project/templates/app.txt"],
      "outputs": ["project/generated"]
    }
  }
}
```

Input patterns are an ordered include/exclude set with the same grammar as
`files.inputs`. Octa keeps each plugin's set independent when it forms their
union, so an exclusion from one source cannot remove a file required by
another. Output roots from the task and all plugins are also unioned, then
checked by the normal cache path, overlap, ownership, and restore rules.

Returning `CachePlan` asserts that the contract is complete; empty arrays mean
the invocation reads and writes no workspace files. If completeness is not
possible—for example, for an arbitrary shell command or a path selected by a
runtime template—the plugin must respond:

```json
{"type":"CachePlanUnavailable","payload":{"id":"plan-identity"}}
```

A cached task may omit `files.inputs` only when every executable step returns a
complete plan. User-declared inputs are additive: they allow opaque steps but
never remove plugin requirements. Artifact and report registration remains a
separate result concern and does not implicitly change the filesystem
contract.

Planning must only inspect the validated parameters, working directory, target
platform, and the plugin's own immutable implementation. It must not read or
write the workspace, start tools, use the network, or resolve secrets. The Rust
SDK exposes this operation as `Plugin::cache_plan`; its default returns
`CachePlanUnavailable`.

## Starting a command

Octa sends an `Execute` request:

```json
{
  "type": "Execute",
  "payload": {
    "id": "9e16d0f3-8aba-4d16-a765-755f627b65dc",
    "params": "cargo test",
    "args": ["--release"],
    "dir": "/workspace/project",
    "envs": {"CI": "true"},
    "vars": {"PROFILE": "release"},
    "secret_vars": ["TOKEN"],
    "redact_params": false,
    "raw": false,
    "dry": false
  }
}
```

| Field | Type | Default | Meaning |
| --- | --- | --- | --- |
| `id` | string | required | Host-assigned command identity; copy it unchanged into every response |
| `params` | JSON value | required | Validated plugin value with its original JSON type |
| `args` | string array | required | Arguments passed to the selected Octa task |
| `dir` | path string | required | Effective task working directory |
| `envs` | string map | required | Effective process environment |
| `vars` | JSON value map | required | Resolved Octafile variables |
| `secret_vars` | string array | `[]` | Variable names whose values must be redacted from SDK diagnostics |
| `redact_params` | boolean | `false` | Treat the complete `params` value as sensitive |
| `raw` | boolean | `false` | Request byte-oriented interactive execution |
| `dry` | boolean | required | Describe/validate work without applying normal side effects |

The plugin must acknowledge the host-assigned command ID before emitting command output:

```json
{"type":"Started","payload":{"id":"9e16d0f3-8aba-4d16-a765-755f627b65dc"}}
```

Because each `Execute` already contains its identity, concurrent `Started` acknowledgements and
later messages may be interleaved freely. A plugin must not replace the ID or reuse it for another
command.

Plugin implementations must therefore be concurrency-safe. The SDK starts each command in its own
task and routes later control messages by command ID.

## Transport and result limits

Octa bounds every stage between a plugin and the task result:

- one JSONL request or response frame may contain at most 1 MiB, excluding its trailing newline;
- every running command has its own 32-response mailbox;
- captured stdout and stderr share a 64 MiB task-result limit;
- each captured stream stays in memory through 1 MiB and then spills to a temporary file.
- retained structured step and task outputs share a 64 MiB execution limit.

The socket reader yields between frames so runnable consumers can drain their mailboxes even
when an entire burst is already buffered. This does not wait for a stalled consumer.

If one command fills its mailbox, Octa reports that command as failed, sends `Cancel`, and discards
its remaining messages through the terminal response. Other commands on the same plugin connection
continue normally; a noisy command therefore cannot block their routing or grow an unbounded host
queue. Exceeding the result limit also fails and cancels only that command. Raw terminal output is
still subject to these transport and result limits even though it bypasses presentation buffering.

## Output, diagnostics, and completion

Plugins should use `StdoutBytes` and `StderrBytes` for streaming command output. `bytes` is base64
encoded by the protocol serializer, and a chunk may end anywhere: it does not need to contain a
newline or complete UTF-8 character. Send chunks promptly rather than retaining them until a line
ending or command exit:

```json
{"type":"StdoutBytes","payload":{"id":"command-id","bytes":"Y29tcGlsaW5n"}}
{"type":"StderrBytes","payload":{"id":"command-id","bytes":"d2FybmluZzog"}}
```

`Stdout` and `Stderr` remain supported for plugins that naturally produce complete UTF-8 lines:

```json
{"type":"Stdout","payload":{"id":"command-id","line":"compiled crate"}}
{"type":"Stderr","payload":{"id":"command-id","line":"warning: unused value"}}
```

The `line` value does not need a trailing newline; Octa supplies its logical line ending. Do not use
the line variants for partial output because Octa cannot expose that data before the response is
sent. Both forms pass through the selected output renderer, prefixes, buffering, and stream
suppression. The Rust SDK's `stream_output` helper uses byte responses and does not wait for newline.

A plugin can report a structured diagnostic instead of making Octa parse arbitrary stderr text:

```json
{
  "type": "Diagnostic",
  "payload": {
    "id": "command-id",
    "level": "error",
    "message": "unexpected token",
    "location": {"file": "src/main.rs", "line": 18, "column": 7}
  }
}
```

`level` is one of `trace`, `debug`, `info`, `warn`, or `error`. `location` is optional; `line` and
`column` inside it are also optional. When GitHub Actions annotations are enabled, available
coordinates are forwarded as annotation properties.

A technical failure diagnostic may include an optional `failure_code` from
the runner protocol alongside its source location. The plugin still returns
its ordinary terminal response. Existing plugin binaries can continue
omitting this field in protocol v2. A host that receives an unfamiliar code
string processes the diagnostic without a code, keeps its message and source
location, and continues reading the command's responses. Public runner events
carry only recognized codes.

When rebuilding Rust plugins with the updated SDK, include `failure_code: None`
in existing `PluginResponse::Diagnostic` and `ConsoleDiagnostic` literals unless
they report a typed cause. Update exhaustive patterns to bind the new field
or use `..` when the remaining fields are irrelevant.

A plugin can report transient progress without writing presentation text to stdout or stderr:

```json
{
  "type": "Progress",
  "payload": {
    "id": "command-id",
    "progress": {
      "message": "Compiling",
      "current": 37,
      "total": 120,
      "unit": "files"
    }
  }
}
```

`message` is required; `current`, `total`, and `unit` are optional. Progress is command-scoped and
non-terminal: a plugin may send any number of updates before `Completed` or `Error`. Octa forwards
updates as structured runtime events, but may coalesce pending updates per command when their
producer outpaces the consumer. A progress burst therefore cannot overflow the command output queue
or fail the command. The `replacing` renderer displays progress even when task stdout and stderr are
silent, preferring it over the latest output line. Progress is not appended to captured command
output and does not alter the task result.

A plugin may register artifacts and reports before its terminal response. Paths are relative to the
effective `Execute.dir` working directory:

```json
{"type":"RegisterArtifact","payload":{"id":"command-id","artifact":{"name":"binary","path":"dist/app","content_type":"application/octet-stream"}}}
{"type":"RegisterReport","payload":{"id":"command-id","report":{"name":"tests","path":"reports/junit.xml","format":"junit"}}}
```

`format` is an opaque, stable identifier owned by the producer. It must contain 1-128 ASCII letters,
digits, `.`, `_`, `/`, `+`, `:`, or `-`, and must begin with a letter or digit. Common identifiers
include `junit`, `cobertura`, and `sarif`; a plugin may emit a namespaced identifier such as
`acme/benchmark-v2` without a protocol or Octa release. Consumers decide which identifiers they can
parse and preserve unknown reports as files. Octa resolves the path after successful command
completion, requires it to exist, converts it to a workspace-relative path, and rejects absolute
paths, the workspace root, missing reports, and symlinks whose resolved target leaves the workspace.
Octa only publishes the declaration and includes it in the terminal result; it never uploads files.

The official `junit` plugin demonstrates this boundary. It owns the `junit` identifier and turns a
typed plugin command into `RegisterReport`; it does not make the executor or event protocol aware of
JUnit XML. Enable it explicitly with `plugins: [junit]`, then use it after the test command:

```yaml
tasks:
  test:
    cmds:
      - shell: ./run-tests.sh
      - junit:
          name: unit-tests
          path: reports/junit.xml
```

Every started command must finish with exactly one terminal response:

```json
{"type":"Completed","payload":{"id":"command-id","code":0,"outputs":{"digest":"sha256:..."}}}
```

or:

```json
{"type":"Error","payload":{"id":"command-id","message":"failed to start compiler"}}
```

`Completed` represents the normal terminal result of an operation, including an operation with a
non-zero `code`. Its optional `outputs` object carries typed values such as an image digest. For a
successful operation Octa validates that object against `output_schema`, stores the raw object on
the corresponding `StepResult`, and exposes only fields explicitly exported by the task. A non-zero
completion does not export values or register resources. `Error` represents a plugin/protocol failure for which no normal
completion result is available. After either response, Octa removes the command ID; sending later
output for it is a protocol violation.

A task may export a required schema field under a stable task-level name. Marking that export
`secret: true` keeps the typed value available to dependent task variables and propagates secret
redaction to the consumer. The value itself is omitted from both `StepResult.outputs` and
`TaskResult.outputs`; `TaskResult.redacted_outputs` contains its exported name. The same plugin
field cannot be exported as both public and secret because that would leak it through the public
alias.

## Raw and PTY execution

A plugin must declare `supports_raw: true` before Octa will send `Execute.raw: true`. Raw mode uses
the same byte response variants as normal streaming, but treats them as an exclusive terminal
protocol and bypasses presentation transforms. Base64 lets arbitrary bytes survive the UTF-8
transport:

```json
{"type":"StdoutBytes","payload":{"id":"command-id","bytes":"G1sySg=="}}
{"type":"StderrBytes","payload":{"id":"command-id","bytes":"d2FybmluZw=="}}
```

For a raw command, Octa can send terminal input after `Started`:

```json
{"type":"Stdin","payload":{"id":"command-id","bytes":"eWVzCg=="}}
{"type":"Resize","payload":{"id":"command-id","rows":40,"cols":120}}
{"type":"CloseStdin","payload":{"id":"command-id"}}
```

| Request | Meaning |
| --- | --- |
| `Stdin` | Forward decoded bytes to the command's standard input |
| `Resize` | Update the command PTY window size |
| `CloseStdin` | Deliver end-of-input to this command |

The built-in shell plugin allocates a real PTY, forwards resize events, and replies with byte
events. Other plugins may implement a different terminal backend, but they must preserve byte order
and command isolation. Raw output bypasses line prefixes and buffering because either transformation
could corrupt a terminal protocol.

## Cancellation

Octa cancels one command without shutting down the plugin:

```json
{"type":"Cancel","payload":{"id":"command-id"}}
```

The plugin should stop the command and still send `Completed` or `Error`. The SDK exposes a
command-scoped `CancellationToken` and waits for the terminal response with a bounded timeout.
On Windows, the built-in shell plugin places each command tree in a Job Object configured with
kill-on-close. This provides forced cleanup of command descendants when cooperative cancellation
does not terminate them itself. Other plugins remain responsible for the processes they launch.
Unix shell commands continue to use process groups.

## Shutdown

At the end of the engine lifecycle Octa sends:

```json
{"type":"Shutdown"}
```

The plugin responds:

```json
{"type":"Shutdown","payload":{"message":"Shutting down"}}
```

The SDK cancels remaining commands, closes the connection, and terminates the plugin process if it
does not exit normally.

## Minimal Rust plugin

The SDK owns handshake, schema discovery, command registration, routing, cancellation, and shutdown.
A plugin implements `Plugin::version` and `Plugin::execute_command`; it may also override
`Plugin::cache_plan` when it can provide a complete filesystem contract:

```rust
use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use octa_plugin::{
  logger::Logger, protocol::PluginResponse, serve_plugin, Plugin, PluginCommand, PluginSchema,
};
use tokio::{io::{AsyncWrite, AsyncWriteExt}, sync::Mutex};
use tokio_util::sync::CancellationToken;

struct EchoPlugin;

#[async_trait]
impl Plugin for EchoPlugin {
  fn version(&self) -> String {
    env!("CARGO_PKG_VERSION").to_owned()
  }

  async fn execute_command(
    &self,
    command: PluginCommand,
    writer: Arc<Mutex<impl AsyncWrite + Send + Unpin + 'static>>,
    _logger: Arc<impl Logger>,
    _cancel_token: CancellationToken,
  ) -> Result<()> {
    let line = command
      .value
      .as_str()
      .ok_or_else(|| anyhow::anyhow!("echo value must be a string"))?
      .to_owned();
    let output = PluginResponse::Stdout {
      id: command.id.clone(),
      line,
    };
    let done = PluginResponse::Completed {
      id: command.id,
      code: 0,
      outputs: serde_json::Map::from_iter([(
        "value".to_owned(),
        serde_json::Value::String("finished".to_owned()),
      )]),
    };

    let mut writer = writer.lock().await;
    for response in [output, done] {
      writer.write_all(serde_json::to_string(&response)?.as_bytes()).await?;
      writer.write_all(b"\n").await?;
    }
    writer.flush().await?;
    Ok(())
  }
}

#[tokio::main]
async fn main() -> Result<()> {
  serve_plugin(
    EchoPlugin,
    PluginSchema {
      key: "echo".to_owned(),
      supports_raw: false,
      capabilities: vec![],
      input_schema: serde_json::json!({"type": "string"})
        .as_object()
        .cloned(),
      output_schema: serde_json::json!({
        "type": "object",
        "properties": {"value": {"type": "string"}},
        "required": ["value"],
        "additionalProperties": false
      })
      .as_object()
      .cloned(),
    },
  )
  .await
}
```

For raw support, consume `PluginCommand.input`, emit `StdoutBytes`/`StderrBytes`, and set
`PluginSchema.supports_raw` to `true`. Normal commands should also prefer byte responses when output
can be incremental. Use the built-in shell plugin as the reference implementation.

### Optional runtime model catalog

Plugins with runtime model discovery advertise `model-catalog.v1` in their
ordinary registration schema. Implement the optional `Plugin::model_catalog`
hook and return the shared `ModelCatalog`; the default remains unsupported.
The SDK exposes the same hook through `DescribeModels` and `--describe-models`.
Hosts use `PluginClient::model_catalog()` only after checking the capability.
This explicit operation is separate from side-effect-free cache planning and
must not execute a workload or inference turn.

Use JSON Schema for plugin-owned parameter contracts and keep model identifiers
open in the task input schema. The shared wire type bounds catalog bytes,
entry count and model/label text, and rejects duplicate identifiers. Refresh
suggestions explicitly; a catalog is not a model entitlement or a global model
registry. Existing runner/plugin protocol versions are unchanged.
