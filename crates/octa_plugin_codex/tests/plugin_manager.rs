use std::{
  collections::HashMap,
  fs,
  path::{Path, PathBuf},
  sync::Arc,
  time::Duration,
};

use async_trait::async_trait;
use octa_plugin::protocol::PluginResponse;
use octa_plugin_manager::{
  plugin_client::{PluginExecution, PluginExecutionRequest},
  plugin_manager::PluginManager,
  plugin_process::{LocalPluginLauncher, PluginLaunchError, PluginLaunchRequest, PluginLauncher, PluginProcess},
};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

mod support;

use support::{configured_process_fixture, install_process_fixture};

fn plugin_artifact() -> (&'static Path, String) {
  let executable = Path::new(env!("CARGO_BIN_EXE_octa_plugin_codex"));
  let directory = executable.parent().expect("plugin executable must have a parent");
  let name = executable
    .file_name()
    .expect("plugin executable must have a file name")
    .to_string_lossy()
    .into_owned();
  (directory, name)
}

fn plugin_manager(workspace: &Path) -> (PluginManager, String) {
  let (directory, name) = plugin_artifact();
  (PluginManager::with_workspace(directory, workspace), name)
}

struct OperatorEnvironmentLauncher {
  codex_executable: PathBuf,
}

#[async_trait]
impl PluginLauncher for OperatorEnvironmentLauncher {
  async fn launch(&self, mut request: PluginLaunchRequest) -> Result<PluginProcess, PluginLaunchError> {
    request.environment.insert(
      "OCTA_CODEX_EXECUTABLE".to_owned(),
      self.codex_executable.to_string_lossy().into_owned(),
    );
    LocalPluginLauncher.launch(request).await
  }
}

fn plugin_manager_with_codex(workspace: &Path, codex_executable: PathBuf) -> (PluginManager, String) {
  let (directory, name) = plugin_artifact();
  let launcher = Arc::new(OperatorEnvironmentLauncher { codex_executable });
  (PluginManager::with_launcher(directory, workspace, launcher), name)
}

fn dry_run_request(workspace: &Path, fixture_directory: &Path) -> PluginExecutionRequest {
  PluginExecutionRequest {
    params: json!({
      "prompt_file": "missing/prompt.md",
      "environment": { "secret": { "OPENAI_API_KEY": "credential" } }
    }),
    dry: true,
    args: Vec::new(),
    dir: workspace.to_owned(),
    vars: HashMap::from([("credential".to_owned(), json!("must-not-appear"))]),
    envs: HashMap::from([("PATH".to_owned(), fixture_directory.display().to_string())]),
    secret_vars: vec!["credential".to_owned()],
    redact_params: true,
    raw: false,
  }
}

fn compatibility_request(workspace: &Path, path_directory: &Path) -> PluginExecutionRequest {
  PluginExecutionRequest {
    params: json!({ "prompt_file": "must-not-be-read.md" }),
    dry: false,
    args: Vec::new(),
    dir: workspace.to_owned(),
    vars: HashMap::new(),
    envs: HashMap::from([("PATH".to_owned(), path_directory.display().to_string())]),
    secret_vars: Vec::new(),
    redact_params: true,
    raw: false,
  }
}

fn lifecycle_request(workspace: &Path) -> PluginExecutionRequest {
  PluginExecutionRequest {
    params: json!({ "prompt": "perform the fixture task" }),
    dry: false,
    args: Vec::new(),
    dir: workspace.to_owned(),
    vars: HashMap::new(),
    envs: HashMap::new(),
    secret_vars: Vec::new(),
    redact_params: true,
    raw: false,
  }
}

#[tokio::test]
async fn native_workspace_rejects_escape_missing_and_linked_directories_before_execution() {
  let workspace = tempfile::tempdir().unwrap();
  let installation = tempfile::tempdir().unwrap();
  fs::create_dir(workspace.path().join("scratch")).unwrap();
  fs::write(workspace.path().join("regular-file"), b"not a directory").unwrap();
  let fixture = configured_process_fixture(installation.path(), "complete");
  let (manager, name) = plugin_manager_with_codex(workspace.path(), fixture.clone());
  manager.start_plugin(&name).await.unwrap();
  let client = manager.get_client("codex").await.unwrap();
  let paths = [
    "../outside",
    "/tmp",
    "scratch/../outside",
    "missing",
    "regular-file",
    "redirect",
  ];
  #[cfg(unix)]
  {
    std::os::unix::fs::symlink(installation.path(), workspace.path().join("redirect")).unwrap();
  }
  for path in paths {
    let mut request = lifecycle_request(workspace.path());
    request.params["execution_workspace"] = json!({"working_directory":"scratch", "writable_directories":[path]});
    let mut execution = client.start_execution(request, CancellationToken::new()).await.unwrap();
    assert!(
      matches!(receive_terminal(&mut execution).await, PluginResponse::Error { .. }),
      "accepted {path}"
    );
    assert!(!fixture.with_extension("spawned").exists());
  }
  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
}

/// Native workspace selection must not relocate plugin-owned records/resources.
#[tokio::test]
async fn native_workspace_writes_declared_output_and_keeps_task_resource_paths() {
  let workspace = tempfile::tempdir().unwrap();
  let installation = tempfile::tempdir().unwrap();
  fs::create_dir(workspace.path().join("scratch")).unwrap();
  fs::create_dir(workspace.path().join("output")).unwrap();
  let fixture = configured_process_fixture(installation.path(), "execution-workspace");
  let (manager, name) = plugin_manager_with_codex(workspace.path(), fixture);
  manager.start_plugin(&name).await.unwrap();
  let client = manager.get_client("codex").await.unwrap();
  let mut request = lifecycle_request(workspace.path());
  request.params["execution_workspace"] = json!({
    "working_directory": "scratch", "writable_directories": ["output"]
  });
  request.params["run_records"] = json!("output/records");
  request.params["deliverables"] = json!([{
    "kind":"artifact", "name":"authored-test", "path":"output/check.sh"
  }]);
  let mut execution = client.start_execution(request, CancellationToken::new()).await.unwrap();
  let responses = receive_through_terminal(&mut execution).await;
  let Some(PluginResponse::Completed { code: 0, outputs, .. }) = responses.last() else {
    panic!("native workspace rejected: {:?}", responses.last());
  };
  assert_eq!(
    fs::read_to_string(workspace.path().join("output/check.sh")).unwrap(),
    "test -f \"$1/Cargo.toml\"\n"
  );
  assert!(responses.iter().any(|response| matches!(response,
    PluginResponse::RegisterArtifact { artifact, .. } if artifact.name == "authored-test")));
  let records = outputs["record_paths"]["provenance"].as_str().unwrap();
  assert!(records.starts_with("output/records/"));
  assert!(workspace.path().join(records).is_file());
  assert!(!workspace.path().join("scratch/output").exists());
  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
}

#[tokio::test]
async fn completed_agent_text_has_a_distinct_durable_progress_identity() {
  let workspace = tempfile::tempdir().unwrap();
  let fixture = configured_process_fixture(workspace.path(), "native-final-message");
  let (manager, name) = plugin_manager_with_codex(workspace.path(), fixture);
  manager.start_plugin(&name).await.unwrap();
  let client = manager.get_client("codex").await.unwrap();
  let mut execution = client
    .start_execution(lifecycle_request(workspace.path()), CancellationToken::new())
    .await
    .unwrap();
  let responses = receive_through_terminal(&mut execution).await;
  let messages: Vec<Value> = responses
    .iter()
    .map(|r| serde_json::to_value(r).unwrap())
    .filter(|r| r["type"] == "Progress" && r["payload"]["progress"]["message_id"].is_string())
    .collect();
  assert_eq!(
    messages.len(),
    1,
    "agent text must be distinguishable from command stdout"
  );
  assert_eq!(messages[0]["payload"]["progress"]["message"], "true");
  assert_eq!(
    messages[0]["payload"]["progress"]["message_id"].as_str().unwrap().len(),
    64
  );
  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
}

#[tokio::test]
async fn delayed_consumer_keeps_every_agent_message_without_relabeling_command_stdout() {
  let workspace = tempfile::tempdir().unwrap();
  let fixture = configured_process_fixture(workspace.path(), "message-history");
  let marker = fixture.with_extension("history-emitted");
  let (manager, name) = plugin_manager_with_codex(workspace.path(), fixture);
  manager.start_plugin(&name).await.unwrap();
  let client = manager.get_client("codex").await.unwrap();
  let mut execution = client
    .start_execution(lifecycle_request(workspace.path()), CancellationToken::new())
    .await
    .unwrap();
  wait_for_file(&marker).await;
  let responses = receive_through_terminal(&mut execution).await;
  let messages: Vec<_> = responses
    .iter()
    .filter_map(|r| match r {
      PluginResponse::Progress { progress, .. } if progress.message_id.is_some() => Some(progress),
      _ => None,
    })
    .collect();
  assert_eq!(
    messages.iter().map(|p| p.message.as_str()).collect::<Vec<_>>(),
    ["Inspecting the project", "Waiting for test discovery"]
  );
  assert_ne!(messages[0].message_id, messages[1].message_id);
  assert!(responses
    .iter()
    .any(|r| matches!(r, PluginResponse::Stdout { line, .. } if line == "tool stdout canary")));
  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
}

#[tokio::test]
async fn native_completed_agent_message_supplies_plain_and_schema_validated_results() {
  for schema in [None, Some(json!({"type":"boolean"}))] {
    let workspace = tempfile::tempdir().unwrap();
    let fixture = configured_process_fixture(workspace.path(), "native-final-message");
    let (manager, name) = plugin_manager_with_codex(workspace.path(), fixture);
    manager.start_plugin(&name).await.unwrap();
    let client = manager.get_client("codex").await.unwrap();
    let mut request = lifecycle_request(workspace.path());
    if let Some(schema) = &schema {
      request.params["result_schema"] = schema.clone();
    }
    let mut execution = client.start_execution(request, CancellationToken::new()).await.unwrap();
    let terminal = receive_terminal(&mut execution).await;
    let PluginResponse::Completed { code: 0, outputs, .. } = terminal else {
      panic!("native completion rejected: {terminal:?}");
    };
    if schema.is_some() {
      assert_eq!(outputs["structured_result"], true);
    } else {
      assert_eq!(outputs["final_message"], "true");
    }
    assert_eq!(outputs["usage"], json!({"input_tokens":1,"output_tokens":1}));
    let trace = fs::read_to_string(
      workspace
        .path()
        .join(outputs["record_paths"]["trace"].as_str().unwrap()),
    )
    .unwrap();
    let provenance: Value = serde_json::from_slice(
      &fs::read(
        workspace
          .path()
          .join(outputs["record_paths"]["provenance"].as_str().unwrap()),
      )
      .unwrap(),
    )
    .unwrap();
    for line in trace.lines() {
      let record: Value = serde_json::from_str(line).unwrap();
      let observed = record["observed_at_unix_millis"]
        .as_u64()
        .expect("native evidence requires an observed time");
      assert!(observed >= provenance["timing"]["started_unix_millis"].as_u64().unwrap());
      assert!(observed <= provenance["timing"]["finished_unix_millis"].as_u64().unwrap());
    }
    assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
  }
}

#[tokio::test]
async fn native_structured_answer_keeps_safe_fields_when_a_diagnostic_is_redacted() {
  let workspace = tempfile::tempdir().unwrap();
  let fixture = configured_process_fixture(workspace.path(), "native-final-message");
  fs::write(
    fixture.with_extension("native-answer"),
    r#"{"passed":true,"diagnostic":"printed PASSWORD=example-answer-value"}"#,
  )
  .unwrap();
  let (manager, name) = plugin_manager_with_codex(workspace.path(), fixture);
  manager.start_plugin(&name).await.unwrap();
  let client = manager.get_client("codex").await.unwrap();
  let mut request = lifecycle_request(workspace.path());
  request.params["result_schema"] = json!({
    "type": "object",
    "required": ["passed", "diagnostic"],
    "properties": {"passed": {"type": "boolean"}, "diagnostic": {"type": "string"}}
  });
  let mut execution = client.start_execution(request, CancellationToken::new()).await.unwrap();
  let responses = receive_through_terminal(&mut execution).await;
  assert!(!serde_json::to_string(&responses)
    .unwrap()
    .contains("example-answer-value"));
  let Some(PluginResponse::Completed { code: 0, outputs, .. }) = responses.last() else {
    panic!("redacting a diagnostic must preserve the JSON answer");
  };
  assert_eq!(
    outputs["structured_result"],
    json!({"passed": true, "diagnostic":"*****"})
  );
  let trace = fs::read_to_string(
    workspace
      .path()
      .join(outputs["record_paths"]["trace"].as_str().unwrap()),
  )
  .unwrap();
  assert!(!trace.contains("example-answer-value"));
  assert!(!trace.contains("PASSWORD="));
  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
}

#[tokio::test]
async fn native_completed_answers_reject_invalid_or_oversized_results_without_leaking_secrets() {
  let canary = "private-native-answer-canary";
  for (answer, schema) in [
    (canary.to_owned(), Some(json!({"type":"boolean"}))),
    ("true".to_owned(), Some(json!({"type":"string"}))),
    ("x".repeat(256 * 1024 + 1), None),
  ] {
    let workspace = tempfile::tempdir().unwrap();
    let fixture = configured_process_fixture(workspace.path(), "native-final-message");
    fs::write(fixture.with_extension("native-answer"), answer).unwrap();
    let (manager, name) = plugin_manager_with_codex(workspace.path(), fixture);
    manager.start_plugin(&name).await.unwrap();
    let client = manager.get_client("codex").await.unwrap();
    let mut request = lifecycle_request(workspace.path());
    request.vars.insert("private_value".into(), json!(canary));
    request.secret_vars.push("private_value".into());
    if let Some(schema) = schema {
      request.params["result_schema"] = schema;
    }
    let mut execution = client.start_execution(request, CancellationToken::new()).await.unwrap();
    let responses = receive_through_terminal(&mut execution).await;
    let Some(PluginResponse::Error { message, .. }) = responses.last() else {
      panic!("invalid native answer must fail");
    };
    assert!(message.len() < 192, "native input must not become a decoder diagnostic");
    assert!(!serde_json::to_string(&responses).unwrap().contains(canary));
    let artifacts = responses
      .iter()
      .filter_map(|response| match response {
        PluginResponse::RegisterArtifact { artifact, .. } => Some(artifact.name.as_str()),
        _ => None,
      })
      .collect::<Vec<_>>();
    assert_eq!(artifacts, ["codex-run-trace", "codex-run-provenance"]);
    assert!(!responses
      .iter()
      .any(|response| matches!(response, PluginResponse::RegisterReport { .. })));
    assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
  }
}

#[tokio::test]
async fn retained_capture_identifies_complete_cancelled_and_failed_native_streams() {
  for (mode, status, terminal_observed) in [
    ("native-final-message", "complete", true),
    ("hang", "cancelled", false),
    ("malformed", "failed", false),
  ] {
    let workspace = tempfile::tempdir().unwrap();
    let fixture = configured_process_fixture(workspace.path(), mode);
    let heartbeat = fixture.with_extension("run-heartbeat");
    let (manager, mut execution) = start_lifecycle_execution(workspace.path(), fixture).await;
    if mode == "hang" {
      wait_for_file(&heartbeat).await;
      execution.cancel_and_wait().await.unwrap();
    }
    let responses = receive_through_terminal(&mut execution).await;
    if mode == "malformed" {
      let diagnostics: Vec<_> = responses
        .iter()
        .filter(|response| matches!(response, PluginResponse::Diagnostic { .. }))
        .map(|response| serde_json::to_value(response).unwrap())
        .collect();
      assert!(
        diagnostics
          .iter()
          .any(|response| { response["payload"]["failure_code"] == "codex_output_malformed_json" }),
        "the malformed-frame cause must cross the plugin protocol: {diagnostics:?}; terminal: {:?}",
        responses.last()
      );
      assert!(!serde_json::to_string(&responses).unwrap().contains("{not-json}"));
    }
    let artifact_bytes = |name| {
      let path = responses
        .iter()
        .find_map(|response| match response {
          PluginResponse::RegisterArtifact { artifact, .. } if artifact.name == name => Some(&artifact.path),
          _ => None,
        })
        .expect("native capture must publish its existing Artifact");
      fs::read(workspace.path().join(path)).unwrap()
    };
    let trace = artifact_bytes("codex-run-trace");
    let provenance: Value = serde_json::from_slice(&artifact_bytes("codex-run-provenance")).unwrap();
    let capture = &provenance["capture"];
    assert_eq!(capture["status"], status);
    assert_eq!(capture["terminal_observed"], terminal_observed);
    assert_eq!(capture["coverage"], "emitted_native_events");
    assert_eq!(
      capture["record_count"],
      std::str::from_utf8(&trace).unwrap().lines().count()
    );
    assert_eq!(capture["trace_digest"]["algorithm"], "blake3");
    assert_eq!(capture["trace_digest"]["value"], blake3::hash(&trace).to_hex().as_str());
    if status != "complete" {
      assert_eq!(provenance["usage"], json!({}), "missing measurements stay unknown");
      assert!(!responses
        .iter()
        .any(|response| matches!(response, PluginResponse::RegisterReport { .. })));
    }
    assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
  }
}

#[tokio::test]
async fn retained_trace_redacts_credential_markers_without_dropping_command_events() {
  let workspace = tempfile::tempdir().unwrap();
  let fixture = configured_process_fixture(workspace.path(), "credential-markers");
  let (manager, mut execution) = start_lifecycle_execution(workspace.path(), fixture).await;
  let responses = receive_through_terminal(&mut execution).await;
  assert!(matches!(
    responses.last(),
    Some(PluginResponse::Completed { code: 0, .. })
  ));
  let artifact = |name| {
    let path = responses.iter().find_map(|response| match response {
      PluginResponse::RegisterArtifact { artifact, .. } if artifact.name == name => {
        Some(workspace.path().join(&artifact.path))
      },
      _ => None,
    });
    fs::read_to_string(path.expect("native record was registered")).unwrap()
  };
  let trace = artifact("codex-run-trace");
  let provenance: Value = serde_json::from_str(&artifact("codex-run-provenance")).unwrap();
  let events = trace
    .lines()
    .map(|line| serde_json::from_str::<Value>(line).unwrap())
    .collect::<Vec<_>>();
  assert_eq!(events[0]["event"]["item"]["command"], "read CI example");
  assert_eq!(events[0]["event"]["item"]["exit_code"], 0);
  assert_eq!(events[0]["event"]["item"]["aggregated_output"], "*****");
  assert_eq!(
    events[0]["event"]["item"]["metadata"],
    json!({"header":"*****","key_example":"*****","visible":"metadata retained"})
  );
  assert_eq!(events[1]["event"]["item"]["aggregated_output"], "3 tests passed");
  assert_eq!(events[2]["event"]["type"], "turn.completed");
  assert_eq!(
    provenance["capture"]["trace_digest"]["value"],
    blake3::hash(trace.as_bytes()).to_hex().as_str()
  );
  let protocol = serde_json::to_string(&responses).unwrap();
  for value in [
    "stand-example",
    "synthetic-header-value",
    "synthetic-private-key-body",
    "synthetic-json-secret",
  ] {
    assert!(!trace.contains(value));
    assert!(!protocol.contains(value));
  }
  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
}

#[tokio::test]
async fn early_exit_reports_the_natural_process_status_without_stderr() {
  let workspace = tempfile::tempdir().unwrap();
  let fixture = configured_process_fixture(workspace.path(), "early-exit");
  let (manager, mut execution) = start_lifecycle_execution(workspace.path(), fixture).await;
  let responses = receive_through_terminal(&mut execution).await;

  assert!(
    responses.iter().any(|response| matches!(
      response,
      PluginResponse::Diagnostic { message, .. }
        if message.contains("Codex process exited with code 42 before reporting a terminal event")
    )),
    "{responses:?}"
  );
  assert!(!serde_json::to_string(&responses)
    .unwrap()
    .contains("private fixture stderr"));
  assert!(matches!(responses.last(), Some(PluginResponse::Error { .. })));
  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
}

#[tokio::test]
async fn early_exit_retains_bounded_redacted_stderr_in_private_records() {
  let workspace = tempfile::tempdir().unwrap();
  let fixture = configured_process_fixture(workspace.path(), "stderr-flood");
  let (manager, plugin) = plugin_manager_with_codex(workspace.path(), fixture);
  manager.start_plugin(&plugin).await.unwrap();
  let client = manager.get_client("codex").await.unwrap();
  let mut request = lifecycle_request(workspace.path());
  request.params["environment"] = json!({"secret": {"OPENAI_API_KEY": "credential"}});
  request
    .vars
    .insert("credential".to_owned(), json!("fixture-private-secret"));
  request.secret_vars.push("credential".to_owned());
  let mut execution = client.start_execution(request, CancellationToken::new()).await.unwrap();
  let responses = receive_through_terminal(&mut execution).await;
  let trace = responses
    .iter()
    .find_map(|response| match response {
      PluginResponse::RegisterArtifact { artifact, .. } if artifact.name == "codex-run-trace" => {
        Some(workspace.path().join(&artifact.path))
      },
      _ => None,
    })
    .expect("an early exit retains the native records");
  let stderr_path = trace.with_file_name("stderr.log");
  let stderr = fs::read_to_string(&stderr_path).expect("native records include the private stderr file");
  assert!(stderr.starts_with("startup stderr credential=*****\n"), "{stderr:.80}");
  assert!(!stderr.contains("fixture-private-secret"));
  assert!(stderr.len() <= 64 * 1024);
  assert!(stderr.ends_with("[Codex stderr truncated]\n"));
  #[cfg(unix)]
  {
    use std::os::unix::fs::PermissionsExt as _;
    assert_eq!(fs::metadata(stderr_path).unwrap().permissions().mode() & 0o777, 0o600);
  }
  let protocol = serde_json::to_string(&responses).unwrap();
  assert!(!protocol.contains("startup stderr credential"));
  assert!(!protocol.contains("stderr.log"));
  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
}

#[tokio::test]
async fn malformed_frame_cause_survives_interrupted_archive_commit_failure() {
  let workspace = tempfile::tempdir().unwrap();
  let fixture = configured_process_fixture(workspace.path(), "malformed-with-archive-collision");
  let (manager, mut execution) = start_lifecycle_execution(workspace.path(), fixture).await;
  let responses = receive_through_terminal(&mut execution).await;

  assert!(
    matches!(
      responses.last(),
      Some(PluginResponse::Error { message, .. }) if message.contains("publish")
    ),
    "the archive commit must fail: {:?}",
    responses.last()
  );
  assert!(
    responses.iter().any(|response| matches!(
      response,
      PluginResponse::Diagnostic { failure_code: Some(code), .. }
        if serde_json::to_value(code).unwrap() == "codex_output_malformed_json"
    )),
    "the decoder cause must reach the plugin client"
  );
  assert!(responses.iter().all(|response| !matches!(
    response,
    PluginResponse::RegisterArtifact { .. } | PluginResponse::RegisterReport { .. }
  )));
  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
}

#[tokio::test]
#[ignore = "requires the explicitly selected pinned native Codex executable"]
async fn native_cli_accepts_global_approval_policy_before_the_exec_subcommand() {
  let native = PathBuf::from(std::env::var_os("OCTA_TEST_CODEX_NATIVE").expect("select pinned Codex explicitly"));
  let workspace = tempfile::tempdir().unwrap();
  let fixture = configured_process_fixture(workspace.path(), "complete");
  fs::write(fixture.with_extension("native-cli"), native.to_str().unwrap()).unwrap();
  let (manager, name) = plugin_manager_with_codex(workspace.path(), fixture);
  manager.start_plugin(&name).await.unwrap();
  let client = manager.get_client("codex").await.unwrap();
  let mut execution = client
    .start_execution(lifecycle_request(workspace.path()), CancellationToken::new())
    .await
    .unwrap();
  let terminal = receive_terminal(&mut execution).await;
  assert!(
    matches!(terminal, PluginResponse::Completed { code: 0, .. }),
    "pinned native CLI rejected generated arguments: {terminal:?}"
  );
  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
}

fn authorized_lifecycle_request(workspace: &Path) -> PluginExecutionRequest {
  let mut request = lifecycle_request(workspace);
  request.params["tool_authorization"] = json!("required");
  request
}

async fn start_lifecycle_execution(workspace: &Path, fixture: PathBuf) -> (PluginManager, PluginExecution) {
  let (manager, plugin_name) = plugin_manager_with_codex(workspace, fixture);
  manager.start_plugin(&plugin_name).await.unwrap();
  let client = manager.get_client("codex").await.unwrap();
  let execution = client
    .start_execution(lifecycle_request(workspace), CancellationToken::new())
    .await
    .unwrap();
  (manager, execution)
}

async fn receive_terminal(execution: &mut PluginExecution) -> PluginResponse {
  receive_through_terminal(execution)
    .await
    .pop()
    .expect("a terminal response was collected")
}

async fn receive_through_terminal(execution: &mut PluginExecution) -> Vec<PluginResponse> {
  tokio::time::timeout(Duration::from_secs(10), async {
    let mut responses = Vec::new();
    loop {
      match execution.receive_output(&CancellationToken::new()).await.unwrap() {
        Some(response) => {
          let terminal = matches!(
            response,
            PluginResponse::Completed { .. } | PluginResponse::Error { .. }
          );
          responses.push(response);
          if terminal {
            return responses;
          }
        },
        None => panic!("plugin response stream closed before a terminal response"),
      }
    }
  })
  .await
  .expect("Codex execution timed out")
}

async fn assert_response_stream_closed(execution: &mut PluginExecution) {
  let response = tokio::time::timeout(
    Duration::from_secs(1),
    execution.receive_output(&CancellationToken::new()),
  )
  .await
  .expect("plugin response route remained open after its terminal response")
  .expect("plugin response route failed after its terminal response");
  assert!(
    response.is_none(),
    "plugin emitted a second response after terminal: {response:?}"
  );
}

async fn wait_for_file(path: &Path) {
  tokio::time::timeout(Duration::from_secs(5), async {
    while !path.exists() {
      tokio::time::sleep(Duration::from_millis(10)).await;
    }
  })
  .await
  .unwrap_or_else(|_| panic!("fixture did not create {}", path.display()));
}

async fn assert_heartbeat_stopped(path: &Path) {
  let before = fs::read_to_string(path).unwrap();
  tokio::time::sleep(Duration::from_millis(100)).await;
  let after = fs::read_to_string(path).unwrap();
  assert_eq!(before, after, "fixture process survived lifecycle teardown");
}

async fn compatibility_response(workspace: &Path, selected: PathBuf, path_directory: &Path) -> PluginResponse {
  compatibility_response_with_cancellation(workspace, selected, path_directory, CancellationToken::new()).await
}

async fn compatibility_response_with_cancellation(
  workspace: &Path,
  selected: PathBuf,
  path_directory: &Path,
  cancellation: CancellationToken,
) -> PluginResponse {
  let (manager, plugin_name) = plugin_manager_with_codex(workspace, selected);
  manager.start_plugin(&plugin_name).await.unwrap();
  let client = manager.get_client("codex").await.unwrap();
  let mut execution = client
    .start_execution(compatibility_request(workspace, path_directory), cancellation)
    .await
    .unwrap();
  let response = tokio::time::timeout(Duration::from_secs(10), async {
    loop {
      match execution.receive_output(&CancellationToken::new()).await.unwrap() {
        Some(response @ (PluginResponse::Completed { .. } | PluginResponse::Error { .. })) => return response,
        Some(_) => {},
        None => panic!("plugin response stream closed before a terminal response"),
      }
    }
  })
  .await
  .expect("compatibility execution timed out");
  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
  response
}

async fn compatibility_error(workspace: &Path, selected: PathBuf, path_directory: &Path) -> String {
  let response = compatibility_response(workspace, selected, path_directory).await;
  let PluginResponse::Error { message, .. } = response else {
    panic!("unexpected compatibility response: {response:?}");
  };
  message
}

#[tokio::test]
async fn dry_run_uses_the_registered_contract_without_spawning_codex() {
  let workspace = tempfile::tempdir().unwrap();
  let fixture_directory = tempfile::tempdir().unwrap();
  let fixture = install_process_fixture(fixture_directory.path());
  let marker = fixture.with_file_name("spawned");
  let (manager, plugin_name) = plugin_manager(workspace.path());

  manager.start_plugin(&plugin_name).await.unwrap();
  let registration = manager.resolve_key("codex").await.unwrap();
  let client = manager.get_client("codex").await.unwrap();
  let mut execution = client
    .start_execution(
      dry_run_request(workspace.path(), fixture_directory.path()),
      CancellationToken::new(),
    )
    .await
    .unwrap();

  let response = execution.receive_output(&CancellationToken::new()).await.unwrap();
  let Some(PluginResponse::Completed { code: 0, outputs, .. }) = response else {
    panic!("unexpected dry-run response: {response:?}");
  };
  registration.validate_outputs(&Value::Object(outputs.clone())).unwrap();
  assert_eq!(outputs, json!({ "outcome": "completed" }).as_object().unwrap().clone());
  assert!(!marker.exists(), "dry run spawned the selected Codex fixture");
  assert!(fs::read_dir(workspace.path()).unwrap().next().is_none());

  let normal_output = json!({
    "outcome": "blocked",
    "final_message": "credential unavailable",
    "harness_identifiers": {},
    "usage": {},
    "record_paths": {
      "trace": ".octa/codex-runs/run/trace.jsonl",
      "result": ".octa/codex-runs/run/result.json",
      "provenance": ".octa/codex-runs/run/provenance.json"
    }
  });
  registration.validate_outputs(&normal_output).unwrap();

  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
}

#[tokio::test]
async fn explicit_cli_settings_reach_the_process_without_replacing_protected_arguments() {
  let workspace = tempfile::tempdir().unwrap();
  let installation = tempfile::tempdir().unwrap();
  let fixture = configured_process_fixture(installation.path(), "invocation-settings");
  fs::write(
    fixture.with_extension("expected-invocation"),
    json!({
      "arguments": ["--ask-for-approval=never", "exec", "--json", "--sandbox=workspace-write",
        "--model=selected-model", "--config=model_reasoning_effort=\"high\"", "--ephemeral", "--color=never", "-"],
      "environment": {}
    })
    .to_string(),
  )
  .unwrap();
  let (manager, name) = plugin_manager_with_codex(workspace.path(), fixture.clone());
  manager.start_plugin(&name).await.unwrap();
  let client = manager.get_client("codex").await.unwrap();
  let mut request = lifecycle_request(workspace.path());
  request.params["model"] = json!("selected-model");
  request.params["reasoning_effort"] = json!("high");
  request.params["cli_arguments"] = json!(["--ephemeral", "--color=never"]);
  let mut execution = client.start_execution(request, CancellationToken::new()).await.unwrap();
  let response = receive_terminal(&mut execution).await;
  assert!(
    matches!(response, PluginResponse::Completed { code: 0, .. }),
    "{response:?}"
  );
  assert!(fixture.with_extension("settings-verified").exists());
  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
}

#[tokio::test]
async fn explicit_mcp_connection_uses_mapped_credentials_without_exposing_them_in_arguments_or_records() {
  let workspace = tempfile::tempdir().unwrap();
  let installation = tempfile::tempdir().unwrap();
  let fixture = configured_process_fixture(installation.path(), "invocation-settings");
  fs::write(fixture.with_extension("expected-invocation"), json!({
    "arguments": ["--ask-for-approval=never", "exec", "--json", "--sandbox=workspace-write", "--ignore-user-config", "-"],
    "mcp_servers": {"tickets": {"url": "https://tickets.example/mcp", "bearer_token_env_var": "TICKET_TOKEN", "required": true}},
    "environment": {"TICKET_TOKEN": "managed-connection-private-canary"}
  }).to_string()).unwrap();
  let (manager, name) = plugin_manager_with_codex(workspace.path(), fixture.clone());
  manager.start_plugin(&name).await.unwrap();
  let client = manager.get_client("codex").await.unwrap();
  let mut request = lifecycle_request(workspace.path());
  request.params["mcp_servers"] = json!({"tickets": {"transport": "http", "url": "https://tickets.example/mcp", "bearer_token_env_var": "TICKET_TOKEN"}});
  request.params["environment"] = json!({"secret": {"TICKET_TOKEN": "ticket_credential"}});
  request
    .vars
    .insert("ticket_credential".into(), json!("managed-connection-private-canary"));
  request.secret_vars.push("ticket_credential".into());
  let mut execution = client.start_execution(request, CancellationToken::new()).await.unwrap();
  let responses = receive_through_terminal(&mut execution).await;
  assert!(
    matches!(responses.last(), Some(PluginResponse::Completed { code: 0, .. })),
    "{responses:?}"
  );
  assert!(fixture.with_extension("settings-verified").exists());
  for entry in fs::read_dir(workspace.path().join(".octa/codex-runs")).unwrap() {
    for name in ["trace.jsonl", "result.json", "provenance.json"] {
      let record = fs::read_to_string(entry.as_ref().unwrap().path().join("records").join(name)).unwrap();
      assert!(!record.contains("managed-connection-private-canary"));
    }
  }
  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
}

#[tokio::test]
async fn explicit_stdio_mcp_preserves_arguments_selected_tools_and_only_mapped_environment() {
  let workspace = tempfile::tempdir().unwrap();
  let installation = tempfile::tempdir().unwrap();
  let fixture = configured_process_fixture(installation.path(), "invocation-settings");
  fs::write(
    fixture.with_extension("expected-invocation"),
    json!({
      "arguments": ["--ask-for-approval=never", "exec", "--json", "--sandbox=workspace-write", "--ignore-user-config", "-"],
      "mcp_servers": {"local": {"command": fixture, "args": ["--tenant", "$(not-a-shell)"],
        "env_vars": ["WORKSPACE_MODE"], "enabled_tools": ["read_issue"], "required": true}},
      "environment": {"WORKSPACE_MODE": "review"}
    })
    .to_string(),
  )
  .unwrap();
  let (manager, name) = plugin_manager_with_codex(workspace.path(), fixture.clone());
  manager.start_plugin(&name).await.unwrap();
  let client = manager.get_client("codex").await.unwrap();
  let mut request = lifecycle_request(workspace.path());
  request.params["mcp_servers"] = json!({"local": {"transport": "stdio", "command": fixture,
    "args": ["--tenant", "$(not-a-shell)"], "env_vars": ["WORKSPACE_MODE"], "enabled_tools": ["read_issue"]}});
  request.params["environment"] = json!({"public": {"WORKSPACE_MODE": "mode"}});
  request.vars.insert("mode".into(), json!("review"));
  let mut execution = client.start_execution(request, CancellationToken::new()).await.unwrap();
  let response = receive_terminal(&mut execution).await;
  assert!(
    matches!(response, PluginResponse::Completed { code: 0, .. }),
    "{response:?}"
  );
  assert!(fixture.with_extension("settings-verified").exists());
  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
}

#[tokio::test]
async fn compatibility_probe_fails_closed_without_path_or_shell_fallback() {
  let workspace = tempfile::tempdir().unwrap();
  let path_directory = tempfile::tempdir().unwrap();
  let fallback = install_process_fixture(path_directory.path());

  let missing = workspace
    .path()
    .join(format!("missing-codex{}", std::env::consts::EXE_SUFFIX));
  let message = compatibility_error(workspace.path(), missing, path_directory.path()).await;
  assert!(message.contains("does not exist"), "unexpected error: {message}");
  assert!(message.len() < 512, "unbounded compatibility error: {message}");
  assert!(
    !fallback.with_extension("version-probed").exists(),
    "missing selection fell back to a Codex executable from PATH"
  );

  let selected_directory = tempfile::tempdir().unwrap();
  let message = compatibility_error(
    workspace.path(),
    selected_directory.path().to_owned(),
    path_directory.path(),
  )
  .await;
  assert!(message.contains("regular file"), "unexpected error: {message}");
  assert!(message.len() < 512, "unbounded compatibility error: {message}");

  let non_executable = workspace.path().join(if cfg!(windows) {
    "codex-not-executable.txt"
  } else {
    "codex-not-executable"
  });
  fs::copy(Path::new(env!("CARGO_BIN_EXE_codex-test-fixture")), &non_executable).unwrap();
  #[cfg(unix)]
  {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&non_executable, fs::Permissions::from_mode(0o644)).unwrap();
  }
  let message = compatibility_error(workspace.path(), non_executable, path_directory.path()).await;
  assert!(
    message.contains("executable") || message.contains("native .exe"),
    "unexpected error: {message}"
  );
  assert!(message.len() < 512, "unbounded compatibility error: {message}");

  let oversized_response = "x".repeat(4 * 1024 + 1);
  for (response, expected) in [
    ("not a version\n", "malformed Codex version output"),
    ("codex-cli 99.0.0\n", "version 99.0.0 is not supported"),
    (oversized_response.as_str(), "output exceeded"),
  ] {
    let directory = tempfile::tempdir().unwrap();
    let selected = install_process_fixture(directory.path());
    fs::write(selected.with_extension("version"), response).unwrap();
    let message = compatibility_error(workspace.path(), selected, path_directory.path()).await;
    assert!(
      message.contains(expected),
      "expected {expected:?}, unexpected error: {message}"
    );
    assert!(message.len() < 512, "unbounded compatibility error: {message}");
  }

  let supported_directory = tempfile::tempdir().unwrap();
  let supported = install_process_fixture(supported_directory.path());
  let response = compatibility_response(workspace.path(), supported.clone(), path_directory.path()).await;
  let PluginResponse::Error { message, .. } = response else {
    panic!("supported compatibility probe returned an unexpected response: {response:?}");
  };
  assert!(message.contains("prompt_file"), "unexpected error: {message}");
  assert!(supported.with_extension("version-probed").exists());

  assert!(fs::read_dir(workspace.path()).unwrap().all(|entry| {
    let name = entry.unwrap().file_name();
    name.to_string_lossy().starts_with("codex-not-executable")
  }));
}

#[tokio::test]
async fn compatibility_probe_owns_descendants_and_honors_cancellation() {
  let workspace = tempfile::tempdir().unwrap();
  let path_directory = tempfile::tempdir().unwrap();

  let descendant_directory = tempfile::tempdir().unwrap();
  let with_descendant = install_process_fixture(descendant_directory.path());
  fs::write(with_descendant.with_extension("spawn-version-descendant"), b"").unwrap();
  let response = compatibility_response(workspace.path(), with_descendant.clone(), path_directory.path()).await;
  assert!(matches!(response, PluginResponse::Error { message, .. } if message.contains("prompt_file")));
  let heartbeat = with_descendant.with_extension("version-descendant-heartbeat");
  let before = fs::read_to_string(&heartbeat).unwrap();
  tokio::time::sleep(Duration::from_millis(100)).await;
  let after = fs::read_to_string(&heartbeat).unwrap();
  assert_eq!(before, after, "version-probe descendant survived its leader");

  let cancelled_directory = tempfile::tempdir().unwrap();
  let cancelled = install_process_fixture(cancelled_directory.path());
  fs::write(cancelled.with_extension("hang-version"), b"").unwrap();
  let (manager, plugin_name) = plugin_manager_with_codex(workspace.path(), cancelled.clone());
  manager.start_plugin(&plugin_name).await.unwrap();
  let client = manager.get_client("codex").await.unwrap();
  let mut execution = client
    .start_execution(
      compatibility_request(workspace.path(), path_directory.path()),
      CancellationToken::new(),
    )
    .await
    .unwrap();
  for _ in 0..200 {
    if cancelled.with_extension("version-probed").exists() {
      break;
    }
    tokio::time::sleep(Duration::from_millis(5)).await;
  }
  assert!(cancelled.with_extension("version-probed").exists());
  tokio::time::timeout(Duration::from_secs(1), execution.cancel_and_wait())
    .await
    .expect("cancelled version probe did not terminate promptly")
    .unwrap();
  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
}

#[tokio::test]
async fn required_tool_authorization_fails_before_task_material_without_an_operator_helper() {
  let workspace = tempfile::tempdir().unwrap();
  let fixture_directory = tempfile::tempdir().unwrap();
  let fixture = install_process_fixture(fixture_directory.path());
  let (manager, plugin_name) = plugin_manager_with_codex(workspace.path(), fixture);
  manager.start_plugin(&plugin_name).await.unwrap();
  let client = manager.get_client("codex").await.unwrap();
  let mut execution = client
    .start_execution(authorized_lifecycle_request(workspace.path()), CancellationToken::new())
    .await
    .unwrap();

  let response = receive_terminal(&mut execution).await;
  assert!(matches!(
    response,
    PluginResponse::Error { message, .. }
      if message.contains("OCTA_CODEX_TOOL_AUTHORIZER") && !message.contains("perform the fixture task")
  ));
  assert!(fs::read_dir(workspace.path()).unwrap().next().is_none());
  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
}

#[tokio::test]
async fn cancellation_during_output_stops_the_tree_and_returns_one_terminal_response() {
  let workspace = tempfile::tempdir().unwrap();
  let fixture_directory = tempfile::tempdir().unwrap();
  let fixture = configured_process_fixture(fixture_directory.path(), "hang");
  let heartbeat = fixture.with_extension("run-heartbeat");
  let (manager, mut execution) = start_lifecycle_execution(workspace.path(), fixture).await;
  wait_for_file(&heartbeat).await;

  tokio::time::timeout(Duration::from_secs(5), execution.cancel_and_wait())
    .await
    .expect("cancellation did not complete")
    .unwrap();
  let response = receive_terminal(&mut execution).await;
  assert!(matches!(response, PluginResponse::Completed { code: -1, .. }));
  assert_response_stream_closed(&mut execution).await;
  assert_heartbeat_stopped(&heartbeat).await;
  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
}

#[tokio::test]
async fn exit_racing_with_cancellation_produces_one_terminal_response() {
  let workspace = tempfile::tempdir().unwrap();
  let fixture_directory = tempfile::tempdir().unwrap();
  let fixture = configured_process_fixture(fixture_directory.path(), "exit-race");
  let ready = fixture.with_extension("run-heartbeat");
  let release = fixture.with_extension("release-run");
  let (manager, mut execution) = start_lifecycle_execution(workspace.path(), fixture).await;
  wait_for_file(&ready).await;

  fs::write(release, b"release").unwrap();
  tokio::time::timeout(Duration::from_secs(5), execution.cancel_and_wait())
    .await
    .expect("exit-versus-cancel race did not settle")
    .unwrap();
  let terminal = receive_terminal(&mut execution).await;
  // Releasing the fixture and cancelling are intentionally concurrent. A
  // fully observed semantic completion may win before the cancellation token;
  // otherwise the plugin reports cancellation (or a bounded transport error).
  assert!(matches!(
    terminal,
    PluginResponse::Completed { code: -1 | 0, .. } | PluginResponse::Error { .. }
  ));
  assert_response_stream_closed(&mut execution).await;
  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
}

#[tokio::test]
async fn cancellation_timeout_forces_an_uncooperative_process_tree_down() {
  let workspace = tempfile::tempdir().unwrap();
  let fixture_directory = tempfile::tempdir().unwrap();
  let fixture = configured_process_fixture(fixture_directory.path(), "ignore-termination");
  let heartbeat = fixture.with_extension("run-heartbeat");
  let (manager, mut execution) = start_lifecycle_execution(workspace.path(), fixture).await;
  wait_for_file(&heartbeat).await;

  let started = std::time::Instant::now();
  tokio::time::timeout(Duration::from_secs(5), execution.cancel_and_wait())
    .await
    .expect("forced cancellation did not complete")
    .unwrap();
  assert!(
    started.elapsed() >= Duration::from_millis(1500),
    "uncooperative fixture did not exercise the graceful timeout"
  );
  let response = receive_terminal(&mut execution).await;
  assert!(matches!(response, PluginResponse::Completed { code: -1, .. }));
  assert_heartbeat_stopped(&heartbeat).await;
  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
}

#[tokio::test]
async fn plugin_shutdown_cancels_the_active_command_and_stops_its_tree() {
  let workspace = tempfile::tempdir().unwrap();
  let fixture_directory = tempfile::tempdir().unwrap();
  let fixture = configured_process_fixture(fixture_directory.path(), "hang");
  let heartbeat = fixture.with_extension("run-heartbeat");
  let (manager, _execution) = start_lifecycle_execution(workspace.path(), fixture).await;
  wait_for_file(&heartbeat).await;

  let results = tokio::time::timeout(Duration::from_secs(5), manager.shutdown_all())
    .await
    .expect("plugin shutdown did not complete");
  assert!(results.into_iter().all(|result| result.is_ok()));
  assert_heartbeat_stopped(&heartbeat).await;
}

#[tokio::test]
async fn plugin_host_streams_an_auditable_completion_and_stops_its_runtime_descendant() {
  let workspace = tempfile::tempdir().unwrap();
  let fixture_directory = tempfile::tempdir().unwrap();
  let fixture = configured_process_fixture(fixture_directory.path(), "descendant");
  let heartbeat = fixture.with_extension("run-descendant-heartbeat");
  let release = fixture.with_extension("release-run");
  let (manager, mut execution) = start_lifecycle_execution(workspace.path(), fixture).await;
  wait_for_file(&heartbeat).await;

  let first = tokio::time::timeout(
    Duration::from_secs(5),
    execution.receive_output(&CancellationToken::new()),
  )
  .await
  .expect("fixture progress was not observed")
  .unwrap()
  .expect("plugin response stream closed before fixture progress");
  fs::write(release, b"release").unwrap();
  let mut responses = vec![first];
  responses.extend(receive_through_terminal(&mut execution).await);
  let [PluginResponse::Progress { id, progress }, PluginResponse::Stdout {
    id: first_stdout_id,
    line: first_line,
  }, PluginResponse::Progress {
    id: first_message_id,
    progress: first_message,
  }, PluginResponse::Stdout {
    id: second_stdout_id,
    line: second_line,
  }, PluginResponse::Progress {
    id: second_message_id,
    progress: second_message,
  }, PluginResponse::RegisterArtifact {
    id: trace_id,
    artifact: trace,
  }, PluginResponse::RegisterArtifact {
    id: provenance_id,
    artifact: provenance,
  }, PluginResponse::RegisterReport { id: report_id, report }, PluginResponse::Completed {
    id: terminal_id,
    code: 0,
    outputs,
  }] = responses.as_slice()
  else {
    panic!("unexpected ordered plugin-host responses: {responses:?}");
  };

  assert_eq!(progress.message, "Codex turn started");
  assert_eq!(first_line, "working-1");
  assert_eq!(second_line, "working-2");
  assert_eq!(first_message.message, "working-1");
  assert_eq!(second_message.message, "working-2");
  assert!(first_message.message_id.is_some());
  assert_ne!(first_message.message_id, second_message.message_id);
  for response_id in [
    first_message_id,
    second_message_id,
    first_stdout_id,
    second_stdout_id,
    trace_id,
    provenance_id,
    report_id,
    terminal_id,
  ] {
    assert_eq!(response_id, id, "one invocation must retain one response id");
  }
  assert_eq!(outputs["outcome"], "completed");
  assert_eq!(outputs["final_message"], "done");
  assert_eq!(
    outputs["harness_identifiers"],
    json!({ "thread_id": "fixture-thread", "turn_id": "fixture-turn" })
  );
  assert_eq!(outputs["usage"], json!({ "input_tokens": 3, "output_tokens": 5 }));

  let trace_path = outputs["record_paths"]["trace"].as_str().unwrap();
  let result_path = outputs["record_paths"]["result"].as_str().unwrap();
  let provenance_path = outputs["record_paths"]["provenance"].as_str().unwrap();
  assert_eq!(trace.name, "codex-run-trace");
  assert_eq!(trace.path, Path::new(trace_path));
  assert_eq!(trace.content_type.as_deref(), Some("application/x-ndjson"));
  assert_eq!(provenance.name, "codex-run-provenance");
  assert_eq!(provenance.path, Path::new(provenance_path));
  assert_eq!(provenance.content_type.as_deref(), Some("application/json"));
  assert_eq!(report.name, "codex-run-result");
  assert_eq!(report.path, Path::new(result_path));
  assert_eq!(report.format, "octa.codex.result.v1");

  for name in ["trace", "result", "provenance"] {
    let path = outputs["record_paths"][name].as_str().unwrap();
    assert!(workspace.path().join(path).is_file(), "missing {name} run record");
  }
  let result: Value = serde_json::from_slice(&fs::read(workspace.path().join(result_path)).unwrap()).unwrap();
  assert_eq!(result["format_version"], 1);
  assert_eq!(
    responses
      .iter()
      .filter(|response| matches!(
        response,
        PluginResponse::Completed { .. } | PluginResponse::Error { .. }
      ))
      .count(),
    1
  );
  assert_response_stream_closed(&mut execution).await;
  assert_heartbeat_stopped(&heartbeat).await;
  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
}

#[tokio::test]
async fn semantic_failure_remains_auditable_when_the_harness_exits_nonzero() {
  let workspace = tempfile::tempdir().unwrap();
  let fixture_directory = tempfile::tempdir().unwrap();
  let fixture = configured_process_fixture(fixture_directory.path(), "failed-nonzero");
  let (manager, mut execution) = start_lifecycle_execution(workspace.path(), fixture).await;

  let responses = receive_through_terminal(&mut execution).await;
  let Some(PluginResponse::Completed { code, outputs, .. }) = responses.last() else {
    panic!("semantic failure was not retained as a completion: {responses:?}");
  };
  assert_eq!(*code, 0);
  assert_eq!(outputs["outcome"], "failed");
  assert_eq!(outputs["final_message"], "fixture failure");
  assert_eq!(
    responses
      .iter()
      .filter(|response| matches!(
        response,
        PluginResponse::RegisterArtifact { .. } | PluginResponse::RegisterReport { .. }
      ))
      .count(),
    3,
    "an auditable semantic failure must retain all run records"
  );
  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
}

#[tokio::test]
async fn a_missing_required_deliverable_publishes_no_resources() {
  let workspace = tempfile::tempdir().unwrap();
  let fixture_directory = tempfile::tempdir().unwrap();
  let fixture = configured_process_fixture(fixture_directory.path(), "complete");
  let (manager, plugin_name) = plugin_manager_with_codex(workspace.path(), fixture);
  manager.start_plugin(&plugin_name).await.unwrap();
  let client = manager.get_client("codex").await.unwrap();
  let mut request = lifecycle_request(workspace.path());
  request.params = json!({
    "prompt": "perform the fixture task",
    "deliverables": [{
      "kind": "artifact",
      "name": "required-output",
      "path": "missing/output"
    }]
  });
  let mut execution = client.start_execution(request, CancellationToken::new()).await.unwrap();
  let responses = receive_through_terminal(&mut execution).await;

  assert!(matches!(
    responses.last(),
    Some(PluginResponse::Error { message, .. }) if message.contains("missing or inaccessible")
  ));
  assert!(responses.iter().all(|response| !matches!(
    response,
    PluginResponse::RegisterArtifact { .. } | PluginResponse::RegisterReport { .. }
  )));
  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
}

#[tokio::test]
async fn real_codex_process_retains_every_public_operation_and_reported_usage() {
  let workspace = tempfile::tempdir().unwrap();
  let fixture_directory = tempfile::tempdir().unwrap();
  let fixture = configured_process_fixture(fixture_directory.path(), "public-operations");
  let (manager, mut execution) = start_lifecycle_execution(workspace.path(), fixture).await;
  wait_for_file(&workspace.path().join("out/operations-ready")).await;
  // Deliberately pause consumption: durable observations must not share the
  // lossy latest-progress slot, even when a short child has already finished.
  tokio::time::sleep(Duration::from_millis(100)).await;
  let responses = receive_through_terminal(&mut execution).await;
  let observations = responses
    .iter()
    .filter_map(|response| {
      let value = serde_json::to_value(response).unwrap();
      value["payload"]["progress"]["observation"].as_object().cloned()
    })
    .collect::<Vec<_>>();
  assert_eq!(
    observations.len(),
    4,
    "start and completion of both real operations survive delayed consumption"
  );
  assert_eq!(observations[0]["phase"], "started");
  assert_eq!(observations[1]["operation"]["exit_code"], 17);
  assert_eq!(observations[2]["operation"]["path"], "out/observed.txt");
  assert_eq!(observations[3]["phase"], "completed");
  assert_eq!(
    fs::read(workspace.path().join("out/observed.txt")).unwrap(),
    b"protected-file-content"
  );
  let encoded = serde_json::to_string(&observations).unwrap();
  for private in [
    "private-command",
    "protected-command-output",
    "protected-file-content",
    "private-transcript",
    "untrusted summary",
  ] {
    assert!(!encoded.contains(private));
  }
  let Some(PluginResponse::Completed { outputs, code: 0, .. }) = responses.last() else {
    panic!("semantic completion missing");
  };
  assert_eq!(
    outputs["usage"],
    json!({"input_tokens":11,"cached_input_tokens":7,"output_tokens":3})
  );
  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
}

#[tokio::test]
async fn additive_process_activity_and_missing_usage_remain_unreported() {
  let workspace = tempfile::tempdir().unwrap();
  let fixture_directory = tempfile::tempdir().unwrap();
  let fixture = configured_process_fixture(fixture_directory.path(), "unknown");
  let (manager, mut execution) = start_lifecycle_execution(workspace.path(), fixture).await;
  let responses = receive_through_terminal(&mut execution).await;
  assert!(responses
    .iter()
    .all(|r| !matches!(r, PluginResponse::Progress { progress, .. } if progress.observation.is_some())));
  let Some(PluginResponse::Completed { outputs, code: 0, .. }) = responses.last() else {
    panic!("completion missing");
  };
  assert_eq!(
    outputs["usage"],
    json!({}),
    "absent measurements cannot become zero counters or cost estimates"
  );
  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
}

#[tokio::test]
async fn discovers_and_refreshes_runtime_models_without_running_a_task() {
  let workspace = tempfile::tempdir().unwrap();
  let executable = install_process_fixture(workspace.path());
  let catalog_path = executable.with_extension("models");
  fs::write(&catalog_path, json!({"data":[{"model":"Vendor/future:preview", "displayName":"Future preview", "supportedReasoningEfforts":[{"reasoningEffort":"low"},{"reasoningEffort":"high"}]}],"nextCursor":null}).to_string()).unwrap();
  let (manager, plugin) = plugin_manager_with_codex(workspace.path(), executable.clone());
  manager.start_plugin(&plugin).await.unwrap();
  let client = manager.get_client("codex").await.unwrap();
  let first = client.model_catalog().await.unwrap();
  assert!(first.available);
  assert_eq!(first.models[0].id, "Vendor/future:preview");
  assert_eq!(
    first.models[0].parameters["properties"]["reasoning_effort"]["enum"],
    json!(["low", "high"])
  );
  fs::write(&catalog_path, json!({"data":[{"model":"next-model", "displayName":"Next model", "supportedReasoningEfforts":[]}],"nextCursor":null}).to_string()).unwrap();
  let refreshed = client.model_catalog().await.unwrap();
  assert_eq!(refreshed.models[0].id, "next-model");
  assert_eq!(first.models[0].id, "Vendor/future:preview");
  assert!(
    !workspace.path().join(".octa").exists(),
    "discovery must not produce a model invocation"
  );
  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
}

#[test]
fn standalone_model_discovery_uses_the_same_plugin_contract() {
  let workspace = tempfile::tempdir().unwrap();
  let executable = install_process_fixture(workspace.path());
  fs::write(
    executable.with_extension("models"),
    json!({"data":[],"nextCursor":null}).to_string(),
  )
  .unwrap();
  let result = std::process::Command::new(env!("CARGO_BIN_EXE_octa_plugin_codex"))
    .arg("--describe-models")
    .env("OCTA_CODEX_EXECUTABLE", executable)
    .output()
    .unwrap();
  assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
  let catalog: octa_plugin::protocol::ModelCatalog = serde_json::from_slice(&result.stdout).unwrap();
  assert!(catalog.available && catalog.manual_model && catalog.models.is_empty());
}

#[tokio::test]
async fn invalid_runtime_catalogs_are_unavailable_without_publishing_partial_suggestions() {
  let workspace = tempfile::tempdir().unwrap();
  let executable = install_process_fixture(workspace.path());
  let catalog_path = executable.with_extension("models");
  let (manager, plugin) = plugin_manager_with_codex(workspace.path(), executable);
  manager.start_plugin(&plugin).await.unwrap();
  let client = manager.get_client("codex").await.unwrap();
  let entry = json!({"model":"future-model","displayName":"Future model","supportedReasoningEfforts":[]});
  for page in [
    json!({"data":"invalid","nextCursor":null}),
    json!({"data":[entry.clone(),entry],"nextCursor":null}),
    json!({"data":[],"nextCursor":"repeated"}),
    json!({"data":[],"nextCursor":7}),
    json!({"data":[],"nextCursor":null,"padding":"x".repeat(256 * 1024)}),
  ] {
    fs::write(&catalog_path, page.to_string()).unwrap();
    let catalog = client.model_catalog().await.unwrap();
    assert!(
      !catalog.available,
      "invalid discovery must remain distinguishable from an empty list"
    );
    assert!(catalog.manual_model && catalog.models.is_empty());
  }
  fs::write(
    &catalog_path,
    json!({"data":[{"hidden":true}],"nextCursor":null}).to_string(),
  )
  .unwrap();
  let hidden_only = client.model_catalog().await.unwrap();
  assert!(hidden_only.available && hidden_only.models.is_empty());
  assert!(!workspace.path().join(".octa").exists());
  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
}

#[cfg(unix)]
#[tokio::test]
async fn model_discovery_deadline_includes_runtime_qualification_and_reaps_the_runtime() {
  use std::os::unix::fs::PermissionsExt;
  let workspace = tempfile::tempdir().unwrap();
  let executable = workspace.path().join("codex");
  let pid_path = executable.with_extension("pid");
  fs::write(&executable, "#!/bin/sh\nif [ \"$1\" = '--version' ]; then\n /bin/sleep 4\n printf 'codex-cli 0.161.0\\n'\n exit 0\nfi\nprintf '%s' \"$$\" > \"$0.pid\"\nexec /bin/sleep 60\n").unwrap();
  fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
  let (manager, plugin) = plugin_manager_with_codex(workspace.path(), executable);
  manager.start_plugin(&plugin).await.unwrap();
  let client = manager.get_client("codex").await.unwrap();
  let started = std::time::Instant::now();
  let result = client.model_catalog().await;
  let elapsed = started.elapsed();
  let shutdown = manager.shutdown_all().await;
  let pid: i32 = fs::read_to_string(pid_path).unwrap().parse().unwrap();
  let exited = tokio::time::timeout(Duration::from_secs(2), async {
    while unsafe { libc::kill(pid, 0) } == 0 {
      tokio::time::sleep(Duration::from_millis(10)).await;
    }
  })
  .await
  .is_ok();
  if !exited {
    // Cleanup belongs to this fixture's owned runtime process group, including on Red.
    unsafe {
      libc::kill(-pid, libc::SIGKILL);
    }
  }
  let catalog = result.unwrap();
  assert!(!catalog.available && catalog.manual_model && catalog.models.is_empty());
  assert!(shutdown.into_iter().all(|result| result.is_ok()));
  assert!(exited, "discovery left its runtime alive");
  assert!(
    elapsed < Duration::from_secs(13),
    "qualification and discovery exceeded the single deadline: {elapsed:?}"
  );
}

#[tokio::test]
async fn command_activity_masks_credential_bearing_invocations_without_expanding_public_facts() {
  let workspace = tempfile::tempdir().unwrap();
  let fixture_directory = tempfile::tempdir().unwrap();
  let fixture = configured_process_fixture(fixture_directory.path(), "private-command-activity");
  let (manager, name) = plugin_manager_with_codex(workspace.path(), fixture);
  manager.start_plugin(&name).await.unwrap();
  let client = manager.get_client("codex").await.unwrap();
  let mut request = lifecycle_request(workspace.path());
  request
    .vars
    .insert("credential".to_owned(), json!("fixture-command-secret"));
  request.secret_vars.push("credential".to_owned());
  let mut execution = client.start_execution(request, CancellationToken::new()).await.unwrap();
  tokio::time::sleep(Duration::from_millis(100)).await;
  let responses = receive_through_terminal(&mut execution).await;
  let operations = responses
    .iter()
    .filter_map(|response| match response {
      PluginResponse::Progress { progress, .. } if progress.observation.is_some() => Some(progress),
      _ => None,
    })
    .collect::<Vec<_>>();
  assert_eq!(operations.len(), 2);
  assert!(
    !responses.iter().any(|response| matches!(response,
    PluginResponse::Progress { progress, .. } if progress.message == "Codex is running a command")),
    "one reported start must not add an anonymous duplicate status"
  );
  for progress in &operations {
    assert_eq!(progress.message, "*****");
    assert_eq!(progress.message_id.as_ref().unwrap().len(), 64);
    let public = serde_json::to_string(progress.observation.as_ref().unwrap()).unwrap();
    for private in ["pnpm", "token", "fixture-command-secret", "protected-output-canary"] {
      assert!(!public.contains(private));
    }
  }
  assert_ne!(operations[0].message_id, operations[1].message_id);
  assert_eq!(
    operations[0].observation.as_ref().unwrap().operation_id,
    operations[1].observation.as_ref().unwrap().operation_id
  );
  assert!(!serde_json::to_string(&responses)
    .unwrap()
    .contains("fixture-command-secret"));
  let trace = responses
    .iter()
    .find_map(|response| match response {
      PluginResponse::RegisterArtifact { artifact, .. } if artifact.name == "codex-run-trace" => {
        Some(workspace.path().join(&artifact.path))
      },
      _ => None,
    })
    .expect("the sanitized execution registers its trace");
  assert!(!fs::read_to_string(trace).unwrap().contains("--token="));
  assert!(manager.shutdown_all().await.into_iter().all(|result| result.is_ok()));
}
