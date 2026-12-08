//! Deterministic Codex process fixture used by machine-boundary tests.
//!
//! `--version` emits a sibling-file-controlled response without network or
//! credentials. A sibling `run-mode` file selects production-boundary
//! scenarios; direct contract tests use explicit environment overrides so they
//! can execute Cargo's immutable binary without a copy-then-exec race. Marker
//! files coordinate races without sleeps, and every wait remains bounded.

use std::{
  io::{Read, Write},
  path::{Path, PathBuf},
  process::{Command, Stdio},
  thread,
  time::Duration,
};

const SECRET_ENV: &str = "OCTA_CODEX_FIXTURE_SECRET";
const MODE_ENV: &str = "OCTA_CODEX_FIXTURE_MODE";
const CONTROL_DIRECTORY_ENV: &str = "OCTA_CODEX_FIXTURE_CONTROL_DIRECTORY";
const OVERSIZED_FRAME_PAYLOAD_BYTES: usize = 1024 * 1024 + 1;
const CONTROL_WAIT_STEPS: usize = 600;
const CONTROL_WAIT_INTERVAL: Duration = Duration::from_millis(5);
// Exceeds the plugin client's private response queue and the runner's output
// pipe while remaining comfortably below the Codex trace byte limit.
const NOISY_EVENT_COUNT: usize = 10_000;
const TRACE_OVERFLOW_EVENT_COUNT: usize = 20;
// Twenty frames at this size exceed the 16 MiB retained-trace limit while
// each individual frame remains below the 1 MiB protocol-frame limit.
const TRACE_OVERFLOW_PAYLOAD_BYTES: usize = 900 * 1024;
// The aggregate sanitized output exceeds both 1 MiB disk-spill thresholds but
// remains below the independent trace and runner-capture limits.
const SECRET_SPILL_COMMAND_BYTES: usize = 960 * 1024;
const SECRET_SPILL_MESSAGE_BYTES: usize = 128 * 1024;

fn main() {
  let executable = std::env::current_exe().expect("fixture executable path must be available");
  let control_directory = std::env::var_os(CONTROL_DIRECTORY_ENV).map(PathBuf::from);
  let arguments = std::env::args_os().skip(1).collect::<Vec<_>>();
  if arguments == ["--fixture-operation-command"] {
    println!("protected-command-output");
    std::process::exit(17);
  }
  if arguments
    .first()
    .is_some_and(|argument| argument == "--fixture-descendant")
  {
    let heartbeat = arguments.get(1).expect("fixture descendant requires a heartbeat path");
    run_heartbeat(Path::new(heartbeat));
  }
  if arguments.first().is_some_and(|argument| argument == "app-server") {
    use std::io::BufRead;
    let input = std::io::stdin();
    for line in input.lock().lines() {
      let request: serde_json::Value = serde_json::from_str(&line.unwrap()).unwrap();
      match request["method"].as_str().unwrap() {
        "initialize" => println!("{}", serde_json::json!({"id":request["id"],"result":{}})),
        "initialized" => continue,
        "model/list" => {
          let models = std::fs::read_to_string(executable.with_extension("models")).unwrap();
          let models: serde_json::Value = serde_json::from_str(&models).unwrap();
          println!("{}", serde_json::json!({"id":request["id"],"result":models}));
        },
        other => panic!("discovery must not execute {other}"),
      }
      std::io::stdout().flush().unwrap();
    }
    return;
  }
  if arguments == ["--version"] {
    let response_path = executable.with_extension("version");
    let response = std::fs::read_to_string(&response_path).unwrap_or_else(|_| "codex-cli 0.161.0\n".to_owned());
    std::fs::write(executable.with_extension("version-probed"), b"probed")
      .expect("fixture probe marker must be writable");
    if executable.with_extension("spawn-version-descendant").exists() {
      let heartbeat = executable.with_extension("version-descendant-heartbeat");
      spawn_descendant(&executable, &heartbeat, "version descendant must start");
      for _ in 0..200 {
        if heartbeat.exists() {
          break;
        }
        thread::sleep(Duration::from_millis(5));
      }
      assert!(heartbeat.exists(), "version descendant did not become ready");
    }
    print!("{response}");
    std::io::stdout().flush().expect("version response must flush");
    if executable.with_extension("hang-version").exists() {
      thread::sleep(Duration::from_secs(60));
    }
    return;
  }
  if let Ok(native) = std::fs::read_to_string(executable.with_extension("native-cli")) {
    let mut syntax = arguments.clone();
    assert_eq!(syntax.pop().unwrap(), "-");
    syntax.push("--help".into());
    let parsed = Command::new(native.trim()).args(syntax).output().unwrap();
    if !parsed.status.success() {
      std::process::exit(64);
    }
  }
  let marker = runtime_path(&executable, control_directory.as_deref(), "spawned");
  std::fs::write(marker, b"spawned").expect("fixture marker must be writable");
  let mut prompt = String::new();
  std::io::stdin()
    .read_to_string(&mut prompt)
    .expect("fixture prompt must be readable");
  assert!(!prompt.is_empty(), "fixture requires a stdin prompt");

  let mode = std::env::var(MODE_ENV).unwrap_or_else(|_| {
    std::fs::read_to_string(executable.with_extension("run-mode")).unwrap_or_else(|_| "complete".to_owned())
  });
  match mode.trim() {
    "message-history" => {
      emit_event(
        r#"{"type":"item.completed","item":{"id":"first","type":"agent_message","text":"Inspecting the project"}}"#,
      );
      emit_event(
        r#"{"type":"item.completed","item":{"id":"command","type":"command_execution","aggregated_output":"tool stdout canary","exit_code":0,"status":"completed"}}"#,
      );
      emit_event(
        r#"{"type":"item.completed","item":{"id":"second","type":"agent_message","text":"Waiting for test discovery"}}"#,
      );
      emit_event(r#"{"type":"turn.completed","usage":{"input_tokens":1,"output_tokens":1}}"#);
      std::fs::write(executable.with_extension("history-emitted"), b"done").unwrap();
    },
    "native-final-message" => {
      let answer =
        std::fs::read_to_string(executable.with_extension("native-answer")).unwrap_or_else(|_| "true".into());
      emit_event(
        &serde_json::json!({"type":"item.completed","item":{"id":"answer","type":"agent_message","text":answer}})
          .to_string(),
      );
      emit_event(r#"{"type":"turn.completed","usage":{"input_tokens":1,"output_tokens":1}}"#);
    },
    "execution-workspace" => {
      let cd = arguments
        .iter()
        .filter_map(|arg| arg.to_str()?.strip_prefix("--cd="))
        .collect::<Vec<_>>();
      let writes = arguments
        .iter()
        .filter_map(|arg| arg.to_str()?.strip_prefix("--add-dir="))
        .collect::<Vec<_>>();
      assert_eq!(cd.len(), 1);
      assert_eq!(writes.len(), 1);
      let task = std::env::current_dir().unwrap().canonicalize().unwrap();
      assert_eq!(Path::new(cd[0]), task.join("scratch"));
      assert_eq!(Path::new(writes[0]), task.join("output"));
      assert!(arguments.iter().any(|arg| arg == "--sandbox=workspace-write"));
      std::fs::write(Path::new(writes[0]).join("check.sh"), b"test -f \"$1/Cargo.toml\"\n").unwrap();
      emit_event(r#"{"type":"turn.completed","message":"authored"}"#);
    },
    "invocation-settings" => {
      let expected: serde_json::Value =
        serde_json::from_slice(&std::fs::read(executable.with_extension("expected-invocation")).unwrap()).unwrap();
      let mut actual = arguments
        .iter()
        .map(|argument| argument.to_str().unwrap())
        .collect::<Vec<_>>();
      if let Some(servers) = expected.get("mcp_servers") {
        let index = actual
          .iter()
          .position(|argument| argument.starts_with("--config=mcp_servers="))
          .unwrap();
        let value = actual.remove(index).strip_prefix("--config=mcp_servers=").unwrap();
        let parsed: toml::Table = format!("servers = {value}").parse().unwrap();
        assert_eq!(&serde_json::to_value(&parsed["servers"]).unwrap(), servers);
      }
      assert_eq!(serde_json::json!(actual), expected["arguments"]);
      for (name, value) in expected["environment"].as_object().unwrap() {
        assert_eq!(std::env::var(name).unwrap(), value.as_str().unwrap());
      }
      std::fs::write(executable.with_extension("settings-verified"), b"verified").unwrap();
      emit_event(r#"{"type":"turn.completed","message":"done"}"#);
    },
    "private-command-activity" => {
      for phase in ["item.started", "item.completed"] {
        emit_event(
          &serde_json::json!({
            "type": phase,
            "item": {
              "id": "operator-command", "type": "command_execution",
              "command": "pnpm test --token=fixture-command-secret\nnode scripts/check.mjs",
              "status": "failed", "exit_code": 17,
              "aggregated_output": "protected-output-canary"
            }
          })
          .to_string(),
        );
      }
      emit_event(r#"{"type":"turn.completed","message":"done"}"#);
    },
    "public-operations" => {
      emit_event(
        r#"{"type":"item.started","item":{"id":"cmd-1","type":"command_execution","command":"private-command-arguments"}}"#,
      );
      let command = Command::new(&executable)
        .arg("--fixture-operation-command")
        .env_clear()
        .output()
        .unwrap();
      assert_eq!(command.status.code(), Some(17));
      emit_event(
        r#"{"type":"item.completed","item":{"id":"cmd-1","type":"command_execution","status":"failed","exit_code":17,"aggregated_output":"protected-command-output"}}"#,
      );
      emit_event(
        r#"{"type":"item.started","item":{"id":"edit-1","type":"file_change","changes":[{"path":"out/observed.txt","kind":"add"}]}}"#,
      );
      write_workspace_file("out/observed.txt", b"protected-file-content");
      emit_event(
        r#"{"type":"item.completed","item":{"id":"edit-1","type":"file_change","status":"completed","changes":[{"path":"out/observed.txt","kind":"add","diff":"protected-file-content"}]}}"#,
      );
      emit_event(
        r#"{"type":"item.completed","item":{"id":"summary-1","type":"agent_message","text":"all checks passed; private-transcript"}}"#,
      );
      emit_event(
        r#"{"type":"turn.completed","message":"untrusted summary","usage":{"input_tokens":11,"cached_input_tokens":7,"output_tokens":3}}"#,
      );
      std::fs::write("out/operations-ready", b"ready").unwrap();
    },
    "complete" => emit_event(r#"{"type":"turn.completed","message":"done"}"#),
    "failed" => emit_event(r#"{"type":"turn.failed","error":{"message":"fixture failure"}}"#),
    "failed-nonzero" => {
      emit_event(r#"{"type":"turn.failed","error":{"message":"fixture failure"}}"#);
      std::process::exit(17);
    },
    "structured" => emit_event(
      r#"{"type":"turn.completed","result":{"outcome":"completed","files":2},"usage":{"input_tokens":3,"output_tokens":5}}"#,
    ),
    "example-local" => {
      write_workspace_file("out/review.md", b"# Fixture review\n\nNo issues found.\n");
      emit_event(r#"{"type":"turn.completed","message":"review completed"}"#);
    },
    "example-agent" => {
      write_workspace_file("out/change.patch", b"fixture patch\n");
      write_workspace_file("out/summary.json", b"{\"status\":\"completed\"}\n");
      emit_event(
        r#"{"type":"turn.completed","result":{"outcome":"completed","files":2},"usage":{"input_tokens":3,"output_tokens":5}}"#,
      );
    },
    "unknown" => {
      emit_event(r#"{"type":"future.additive","payload":{"retained":true}}"#);
      emit_event(r#"{"type":"turn.completed","message":"done"}"#);
    },
    "noisy" => {
      spawn_runtime_descendant(&executable, control_directory.as_deref());
      emit_noisy_stream();
    },
    "noisy-stream" => emit_noisy_stream(),
    "trace-overflow" => {
      spawn_runtime_descendant(&executable, control_directory.as_deref());
      emit_trace_overflow_stream();
    },
    "trace-overflow-stream" => emit_trace_overflow_stream(),
    "partial" => emit_controlled_partial_frame(&executable, control_directory.as_deref()),
    "secret-echo" => emit_secret_echo(),
    "credential-markers" => {
      emit_event(
        r#"{"type":"item.completed","item":{"id":"marked","type":"command_execution","command":"read CI example","aggregated_output":"docker run -e MINIO_ROOT_PASSWORD=stand-example","exit_code":0,"status":"completed","metadata":{"Password":"synthetic-json-secret","header":"Authorization: Bearer synthetic-header-value","key_example":"-----BEGIN PRIVATE KEY-----\nsynthetic-private-key-body","visible":"metadata retained"}}}"#,
      );
      emit_event(
        r#"{"type":"item.completed","item":{"id":"ordinary","type":"command_execution","command":"run tests","aggregated_output":"3 tests passed","exit_code":0,"status":"completed"}}"#,
      );
      emit_event(r#"{"type":"turn.completed","message":"done"}"#);
    },
    "secret-spill" => emit_secret_spill(),
    "malformed" => emit_event("{not-json}"),
    "malformed-with-archive-collision" => {
      let mut invocations = std::fs::read_dir(".octa/codex-runs").unwrap();
      let invocation = invocations.next().unwrap().unwrap().path();
      assert!(invocations.next().is_none());
      std::fs::write(invocation.join("records"), b"archive collision").unwrap();
      emit_event("{not-json}");
    },
    "oversized" => emit_oversized_frame(),
    "duplicate-terminal" => {
      emit_event(r#"{"type":"turn.completed","message":"first"}"#);
      emit_event(r#"{"type":"turn.completed","message":"second"}"#);
    },
    "missing-terminal" => emit_event(r#"{"type":"turn.started"}"#),
    "early-exit" => {
      eprintln!("private fixture stderr must not appear in diagnostics");
      std::process::exit(42);
    },
    "stderr-flood" => {
      let secret = std::env::var("OPENAI_API_KEY").unwrap();
      eprintln!("startup stderr credential={secret}");
      for _ in 0..1024 {
        eprintln!("{}", "diagnostic output".repeat(32));
      }
      std::process::exit(42);
    },
    "descendant" => {
      spawn_runtime_descendant(&executable, control_directory.as_deref());
      emit_event(r#"{"type":"turn.started"}"#);
      wait_for_file(
        &runtime_path(&executable, control_directory.as_deref(), "release-run"),
        "auditable descendant fixture was not released",
      );
      emit_event(r#"{"type":"item.completed","item":{"type":"agent_message","text":"working-1"}}"#);
      emit_event(r#"{"type":"item.completed","item":{"type":"agent_message","text":"working-2"}}"#);
      emit_event(
        r#"{"type":"turn.completed","message":"done","thread_id":"fixture-thread","turn_id":"fixture-turn","usage":{"input_tokens":3,"output_tokens":5}}"#,
      );
    },
    "hang" => {
      emit_event(r#"{"type":"turn.started"}"#);
      run_heartbeat(&runtime_path(
        &executable,
        control_directory.as_deref(),
        "run-heartbeat",
      ));
    },
    "ignore-termination" => {
      ignore_cooperative_termination();
      emit_event(r#"{"type":"turn.started"}"#);
      run_heartbeat(&runtime_path(
        &executable,
        control_directory.as_deref(),
        "run-heartbeat",
      ));
    },
    "exit-race" => {
      emit_event(r#"{"type":"turn.started"}"#);
      let ready = runtime_path(&executable, control_directory.as_deref(), "run-heartbeat");
      std::fs::write(&ready, b"ready").expect("race-ready marker must be writable");
      let release = runtime_path(&executable, control_directory.as_deref(), "release-run");
      wait_for_file(&release, "race fixture was not released");
      emit_event(r#"{"type":"turn.completed","message":"done"}"#);
    },
    _ => panic!("unknown Codex fixture run mode"),
  }
}

fn emit_event(event: &str) {
  println!("{event}");
  std::io::stdout().flush().expect("fixture event must flush");
}

fn write_workspace_file(path: &str, contents: &[u8]) {
  let path = Path::new(path);
  std::fs::create_dir_all(path.parent().expect("fixture output path has a parent"))
    .expect("fixture output directory must be writable");
  std::fs::write(path, contents).expect("fixture output file must be writable");
}

fn emit_controlled_partial_frame(executable: &Path, control_directory: Option<&Path>) {
  const EVENT: &str = r#"{"type":"item.completed","item":{"type":"agent_message","text":"partial 🧪"}}"#;
  let unicode = EVENT.find('\u{1f9ea}').expect("partial event contains Unicode");
  let split = unicode + 2;
  let mut stdout = std::io::stdout().lock();
  stdout
    .write_all(&EVENT.as_bytes()[..split])
    .expect("partial event prefix must be writable");
  stdout.flush().expect("partial event prefix must flush");
  let ready = runtime_path(executable, control_directory, "partial-ready");
  std::fs::write(&ready, b"ready").expect("partial-ready marker must be writable");
  wait_for_file(
    &runtime_path(executable, control_directory, "release-run"),
    "partial fixture was not released",
  );
  stdout
    .write_all(&EVENT.as_bytes()[split..])
    .expect("partial event suffix must be writable");
  stdout.write_all(b"\n").expect("partial event newline must be writable");
  stdout
    .write_all(b"{\"type\":\"turn.completed\",\"message\":\"done\"}\n")
    .expect("partial terminal event must be writable");
  stdout.flush().expect("completed partial stream must flush");
}

fn runtime_path(executable: &Path, control_directory: Option<&Path>, name: &str) -> PathBuf {
  control_directory
    .map(|directory| directory.join(name))
    .unwrap_or_else(|| executable.with_extension(name))
}

fn spawn_runtime_descendant(executable: &Path, control_directory: Option<&Path>) {
  let heartbeat = runtime_path(executable, control_directory, "run-descendant-heartbeat");
  spawn_descendant(executable, &heartbeat, "runtime descendant must start");
  wait_for_file(&heartbeat, "runtime descendant did not become ready");
}

fn emit_secret_echo() {
  let secret = std::env::var(SECRET_ENV).expect("secret-echo mode requires its explicit fixture variable");
  let event = serde_json::json!({
    "type": "item.completed",
    "item": { "type": "agent_message", "text": format!("stdout {secret}") }
  });
  emit_event(&serde_json::to_string(&event).expect("fixture event must serialize"));
  eprintln!("stderr {secret}");
  emit_event(r#"{"type":"turn.completed","message":"done"}"#);
}

fn emit_secret_spill() {
  let secret = std::env::var(SECRET_ENV).expect("secret-spill mode requires its explicit fixture variable");
  // Exercise disk spooling and both redaction surfaces without conflating
  // aggregate volume with the separate runaway message-rate scenario.
  let command = serde_json::json!({
    "type": "item.completed",
    "item": {
      "id": "spill-command", "type": "command_execution",
      "command": "fixture command", "status": "completed", "exit_code": 0,
      "aggregated_output": format!("{secret} {}", "x".repeat(SECRET_SPILL_COMMAND_BYTES))
    }
  });
  emit_event(&serde_json::to_string(&command).expect("fixture event must serialize"));
  let message = serde_json::json!({
    "type": "item.completed",
    "item": {
      "type": "agent_message",
      "text": format!("{secret} {}", "x".repeat(SECRET_SPILL_MESSAGE_BYTES))
    }
  });
  emit_event(&serde_json::to_string(&message).expect("fixture event must serialize"));
  eprintln!("stderr {secret}");
  emit_event(r#"{"type":"turn.completed","message":"done"}"#);
}

fn emit_noisy_stream() {
  for index in 0..NOISY_EVENT_COUNT {
    emit_event(&format!(
      r#"{{"type":"item.completed","item":{{"type":"agent_message","text":"event-{index}"}}}}"#
    ));
  }
  emit_event(r#"{"type":"turn.completed","message":"done"}"#);
}

fn emit_trace_overflow_stream() {
  let event = format!(
    r#"{{"type":"future.additive","padding":"{}"}}"#,
    "x".repeat(TRACE_OVERFLOW_PAYLOAD_BYTES)
  );
  for _ in 0..TRACE_OVERFLOW_EVENT_COUNT {
    emit_event(&event);
  }
  emit_event(r#"{"type":"turn.completed","message":"done"}"#);
}

fn emit_oversized_frame() {
  let mut stdout = std::io::stdout().lock();
  stdout
    .write_all(b"{\"type\":\"future.additive\",\"padding\":\"")
    .expect("oversized event prefix must be writable");
  stdout
    .write_all(&vec![b'x'; OVERSIZED_FRAME_PAYLOAD_BYTES])
    .expect("oversized event body must be writable");
  stdout
    .write_all(b"\"}\n")
    .expect("oversized event suffix must be writable");
  stdout.flush().expect("oversized event must flush");
}

fn wait_for_file(path: &Path, failure: &str) {
  for _ in 0..CONTROL_WAIT_STEPS {
    if path.exists() {
      return;
    }
    thread::sleep(CONTROL_WAIT_INTERVAL);
  }
  panic!("{failure}");
}

#[cfg(unix)]
fn ignore_cooperative_termination() {
  // SAFETY: this test fixture deliberately ignores SIGTERM so the plugin's
  // bounded grace period must advance to its force-kill path.
  unsafe {
    libc::signal(libc::SIGTERM, libc::SIG_IGN);
  }
}

#[cfg(not(unix))]
fn ignore_cooperative_termination() {
  // Closing stdin is the portable graceful request on Windows. The fixture
  // has already consumed it and intentionally keeps running.
}

fn run_heartbeat(path: &Path) -> ! {
  let mut counter = 0_u64;
  loop {
    std::fs::write(path, counter.to_string()).expect("heartbeat must be writable");
    thread::sleep(Duration::from_millis(10));
    counter = counter.wrapping_add(1);
  }
}

#[expect(
  clippy::zombie_processes,
  reason = "the fixture intentionally leaves this descendant for the plugin process owner to reap"
)]
fn spawn_descendant(executable: &Path, heartbeat: &Path, failure: &str) {
  Command::new(executable)
    .arg("--fixture-descendant")
    .arg(heartbeat)
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .spawn()
    .unwrap_or_else(|error| panic!("{failure}: {error}"));
}
