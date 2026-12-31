use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Command, Output, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tempfile::TempDir;

enum MockResponse {
    Sse(String),
    Hang,
}

struct MockServer {
    base_url: String,
    requests: Arc<Mutex<Vec<Value>>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl MockServer {
    fn start(responses: Vec<MockResponse>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let server_requests = Arc::clone(&requests);
        let handle = thread::spawn(move || {
            for response in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let Ok(request) = read_request(&mut stream) else {
                    return;
                };
                if let Ok(body) = serde_json::from_slice(&request) {
                    server_requests.lock().unwrap().push(body);
                }
                match response {
                    MockResponse::Sse(body) => {
                        let headers = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        if stream.write_all(headers.as_bytes()).is_err()
                            || stream.write_all(body.as_bytes()).is_err()
                        {
                            return;
                        }
                        let _ = stream.flush();
                    }
                    MockResponse::Hang => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                        let mut buffer = [0; 1024];
                        while matches!(stream.read(&mut buffer), Ok(read) if read > 0) {}
                    }
                }
            }
        });
        Self {
            base_url,
            requests,
            thread: Some(handle),
        }
    }

    fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }

    fn wait_for_requests(&self, count: usize) {
        let started = Instant::now();
        while self.requests.lock().unwrap().len() < count {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "mock server did not receive {count} requests"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn read_request(stream: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut received = Vec::new();
    let mut buffer = [0; 4096];
    let mut expected_len = None;
    loop {
        let read = stream.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        received.extend_from_slice(&buffer[..read]);
        if expected_len.is_none()
            && let Some(headers_end) = received.windows(4).position(|part| part == b"\r\n\r\n")
        {
            let headers_end = headers_end + 4;
            let headers = String::from_utf8_lossy(&received[..headers_end]);
            let content_len = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            expected_len = Some(headers_end + content_len);
        }
        if expected_len.is_some_and(|expected| received.len() >= expected) {
            break;
        }
    }
    let headers_end = received
        .windows(4)
        .position(|part| part == b"\r\n\r\n")
        .map(|position| position + 4)
        .unwrap_or(0);
    Ok(received[headers_end..].to_vec())
}

fn sse(body: Value) -> String {
    format!("data: {body}\n\n")
}

fn text_response(chunks: &[&str]) -> MockResponse {
    let mut body = chunks
        .iter()
        .map(|text| {
            sse(json!({
                "choices": [{
                    "delta": {"content": text},
                    "finish_reason": null
                }]
            }))
        })
        .collect::<String>();
    body.push_str(&sse(json!({
        "choices": [],
        "usage": {"prompt_tokens": 1, "completion_tokens": 2, "total_tokens": 3}
    })));
    body.push_str("data: [DONE]\n\n");
    MockResponse::Sse(body)
}

fn read_tool_response(path: &str) -> MockResponse {
    let arguments = serde_json::to_string(&json!({"path": path})).unwrap();
    let body = format!(
        "{}data: [DONE]\n\n",
        sse(json!({
            "choices": [{
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "id": "read-1",
                        "type": "function",
                        "function": {"name": "read", "arguments": arguments}
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        }))
    );
    MockResponse::Sse(body)
}

fn command(root: &Path, base_url: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_windy"));
    command
        .current_dir(root)
        .env("HOME", root)
        .env("XDG_CONFIG_HOME", root.join("config-home"))
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .env_remove("OPENAI_API_KEY")
        .args([
            "--provider",
            "apfel",
            "--base-url",
            base_url,
            "--request-timeout-secs",
            "10",
        ]);
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("WINDY_") {
            command.env_remove(name);
        }
    }
    for name in [
        "OPENAI_BASE_URL",
        "OPENAI_MODEL",
        "APFEL_BASE_URL",
        "APFEL_MODEL",
    ] {
        command.env_remove(name);
    }
    command
}

fn run(command: &mut Command) -> Output {
    command.output().expect("windy should run")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn argument_prompt_prints_final_text_and_keeps_analytics_on_stderr() {
    let root = TempDir::new().unwrap();
    let server = MockServer::start(vec![text_response(&["hel", "lo"])]);
    let mut command = command(root.path(), &server.base_url);
    command.args(["--analytics", "-p", "hello", "world"]);

    let output = run(&mut command);

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(output.stdout, b"hello\n");
    assert!(stderr(&output).contains("[analytics] summary"));
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["messages"][1]["content"], "hello world");
}

#[test]
fn omitted_prompt_reads_stdin_and_streams_each_delta_once() {
    let root = TempDir::new().unwrap();
    let server = MockServer::start(vec![text_response(&["streamed", " response"])]);
    let mut child = command(root.path(), &server.base_url)
        .arg("--stream")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"prompt from stdin")
        .unwrap();

    let output = child.wait_with_output().unwrap();

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(output.stdout, b"streamed response\n");
    assert!(output.stderr.is_empty());
    assert_eq!(
        server.requests()[0]["messages"][1]["content"],
        "prompt from stdin"
    );
}

#[test]
fn jsonl_runs_tools_and_emits_ordered_events_with_usage() {
    let root = TempDir::new().unwrap();
    std::fs::write(root.path().join("note.txt"), "note contents\n").unwrap();
    let server = MockServer::start(vec![
        read_tool_response("note.txt"),
        text_response(&["done"]),
    ]);
    let mut command = command(root.path(), &server.base_url);
    command.args(["--output-format", "jsonl", "-p", "read the note"]);

    let output = run(&mut command);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(output.stderr.is_empty());
    let events = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert!(events.len() >= 8);
    for (index, event) in events.iter().enumerate() {
        assert_eq!(event["sequence"], (index + 1) as u64);
        assert!(event["agent_id"].is_string());
        assert!(event["session_id"].is_string());
    }
    assert!(events.iter().any(|event| {
        event["type"] == "tool_call_started" && event["data"]["call"]["id"] == "read-1"
    }));
    assert!(events.iter().any(|event| {
        event["type"] == "tool_call_finished"
            && event["data"]["result"]["content"]
                .as_str()
                .is_some_and(|content| content.contains("note contents"))
    }));
    assert!(events.iter().any(|event| {
        event["type"] == "model_response_completed" && event["data"]["usage"]["total_tokens"] == 3
    }));
    assert_eq!(events.last().unwrap()["type"], "agent_completed");
    assert_eq!(events.last().unwrap()["data"]["response"], "done");
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let tool_message = requests[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "tool")
        .unwrap();
    assert_eq!(tool_message["tool_call_id"], "read-1");
}

#[test]
fn invalid_input_and_configuration_have_distinct_exit_codes() {
    let root = TempDir::new().unwrap();
    let mut incompatible = command(root.path(), "http://127.0.0.1:1/v1");
    incompatible.args(["--stream", "--output-format", "jsonl", "-p", "hello"]);
    assert_eq!(run(&mut incompatible).status.code(), Some(2));

    let mut empty = command(root.path(), "http://127.0.0.1:1/v1");
    empty.args(["-p", " "]);
    assert_eq!(run(&mut empty).status.code(), Some(2));

    let mut missing_key = Command::new(env!("CARGO_BIN_EXE_windy"));
    missing_key
        .current_dir(root.path())
        .env("HOME", root.path())
        .env("XDG_CONFIG_HOME", root.path().join("config-home"))
        .env_remove("OPENAI_API_KEY")
        .args(["-p", "hello"]);
    let output = run(&mut missing_key);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(stderr(&output).contains("OPENAI_API_KEY"));
}

#[test]
fn agent_deadline_cancels_a_pending_provider_request() {
    let root = TempDir::new().unwrap();
    let server = MockServer::start(vec![MockResponse::Hang]);
    let mut command = command(root.path(), &server.base_url);
    command.args(["--agent-timeout-secs", "1", "-p", "wait"]);

    let started = Instant::now();
    let output = run(&mut command);

    assert_eq!(output.status.code(), Some(1));
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(output.stdout.is_empty());
    assert!(stderr(&output).contains("deadline of 1 seconds"));
    server.wait_for_requests(1);
}

#[cfg(unix)]
#[test]
fn sigint_and_sigterm_cancel_agent_and_emit_jsonl_failure() {
    for (signal, signal_name, exit_code) in [
        (libc::SIGINT, "SIGINT", 130),
        (libc::SIGTERM, "SIGTERM", 143),
    ] {
        let root = TempDir::new().unwrap();
        let server = MockServer::start(vec![MockResponse::Hang]);
        let child = command(root.path(), &server.base_url)
            .args(["--output-format", "jsonl", "-p", "wait"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        server.wait_for_requests(1);
        unsafe {
            libc::kill(child.id() as i32, signal);
        }
        let output = child.wait_with_output().unwrap();

        assert_eq!(output.status.code(), Some(exit_code));
        assert!(stderr(&output).contains(signal_name));
        let events = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(events.last().unwrap()["type"], "agent_failed");
        assert!(
            events.last().unwrap()["data"]["error"]
                .as_str()
                .unwrap()
                .contains(signal_name)
        );
    }
}

fn tool_response(id: &str, name: &str, arguments: Value) -> MockResponse {
    let arguments = serde_json::to_string(&arguments).unwrap();
    let body = format!(
        "{}data: [DONE]\n\n",
        sse(json!({
            "choices": [{
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "id": id,
                        "type": "function",
                        "function": {"name": name, "arguments": arguments}
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        }))
    );
    MockResponse::Sse(body)
}

fn output_events(output: &Output) -> Vec<Value> {
    String::from_utf8(output.stdout.clone())
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn cli_edits_code_runs_tests_and_reports_usage_and_process_metrics() {
    let root = TempDir::new().unwrap();
    std::fs::create_dir(root.path().join("src")).unwrap();
    std::fs::write(
        root.path().join("Cargo.toml"),
        "[package]\nname = \"windy-e2e-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("src/lib.rs"),
        "pub fn answer() -> u32 { 0 }\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn answers() {\n        assert_eq!(answer(), 42);\n    }\n}\n",
    )
    .unwrap();
    let server = MockServer::start(vec![
        tool_response(
            "edit-1",
            "edit",
            json!({
                "path": "src/lib.rs",
                "old_string": "pub fn answer() -> u32 { 0 }",
                "new_string": "pub fn answer() -> u32 { 42 }"
            }),
        ),
        tool_response("bash-1", "bash", json!({"command": "cargo test"})),
        text_response(&["fixed and tested"]),
    ]);
    let mut command = command(root.path(), &server.base_url);
    command
        .env("CARGO_TARGET_DIR", root.path().join("target"))
        .args([
            "--bash-allow",
            "cargo test",
            "--output-format",
            "jsonl",
            "--analytics",
            "-p",
            "fix the code and run its tests",
        ]);

    let output = run(&mut command);

    assert!(output.status.success(), "{}", stderr(&output));
    let source = std::fs::read_to_string(root.path().join("src/lib.rs")).unwrap();
    assert!(source.contains("pub fn answer() -> u32 { 42 }"));
    let events = output_events(&output);
    for (index, event) in events.iter().enumerate() {
        assert_eq!(event["sequence"], (index + 1) as u64);
    }
    assert!(events.iter().any(|event| {
        event["type"] == "tool_call_finished"
            && event["data"]["call_id"] == "edit-1"
            && event["data"]["result"]["is_error"] == false
            && event["data"]["result"]["content"]
                .as_str()
                .is_some_and(|content| content.contains("+pub fn answer() -> u32 { 42 }"))
    }));
    assert!(events.iter().any(|event| {
        event["type"] == "tool_call_finished"
            && event["data"]["call_id"] == "bash-1"
            && event["data"]["result"]["is_error"] == false
            && event["data"]["result"]["content"]
                .as_str()
                .is_some_and(|content| content.contains("exit_code: 0"))
    }));
    assert_eq!(events.last().unwrap()["type"], "agent_completed");
    assert_eq!(
        events.last().unwrap()["data"]["response"],
        "fixed and tested"
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    let tool_messages = requests[2]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .count();
    assert_eq!(tool_messages, 2);

    let diagnostics = stderr(&output);
    assert!(diagnostics.contains(
        "[analytics] usage responses=1 prompt_tokens=1 completion_tokens=2 total_tokens=3"
    ));
    let process = diagnostics
        .lines()
        .find(|line| line.starts_with("[analytics] process "))
        .unwrap();
    let startup = process
        .split_whitespace()
        .find_map(|field| field.strip_prefix("startup_ms="))
        .unwrap()
        .parse::<f64>()
        .unwrap();
    assert!(startup >= 0.0);
    #[cfg(unix)]
    {
        let peak_rss = process
            .split_whitespace()
            .find_map(|field| field.strip_prefix("peak_rss_bytes="))
            .unwrap()
            .parse::<u64>()
            .unwrap();
        assert!(peak_rss > 0);
    }
}

#[cfg(unix)]
fn wait_for_children(root: &Path) {
    let started = Instant::now();
    loop {
        let pids = ["shell.pid", "child.pid"].map(|name| {
            std::fs::read_to_string(root.join(name))
                .ok()
                .and_then(|pid| pid.trim().parse::<i32>().ok())
        });
        if pids.iter().all(Option::is_some) {
            return;
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "bash child processes did not start"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(unix)]
fn assert_process_stopped(pid: &str) {
    for attempt in 0..100 {
        let status = Command::new("ps")
            .args(["-p", pid, "-o", "stat="])
            .output()
            .unwrap();
        let state = String::from_utf8_lossy(&status.stdout);
        if !status.status.success() || state.trim().is_empty() || state.starts_with('Z') {
            return;
        }
        assert!(attempt < 99, "process {pid} is still running: {state}");
        thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(unix)]
fn assert_children_stopped(root: &Path) {
    for name in ["shell.pid", "child.pid"] {
        let pid = std::fs::read_to_string(root.join(name)).unwrap();
        assert_process_stopped(pid.trim());
    }
}

#[cfg(unix)]
#[test]
fn deadline_and_signals_cancel_active_bash_and_leave_no_running_children() {
    for (timeout_secs, signal, error, exit_code) in [
        (1, None, "deadline", 1),
        (30, Some(libc::SIGINT), "SIGINT", 130),
        (30, Some(libc::SIGTERM), "SIGTERM", 143),
    ] {
        let root = TempDir::new().unwrap();
        let bash = format!(
            "echo $$ > '{}'; sleep 30 & echo $! > '{}'; wait",
            root.path().join("shell.pid").display(),
            root.path().join("child.pid").display()
        );
        let server = MockServer::start(vec![tool_response(
            "bash-1",
            "bash",
            json!({"command": bash}),
        )]);
        let timeout = timeout_secs.to_string();
        let child = command(root.path(), &server.base_url)
            .args([
                "--agent-timeout-secs",
                &timeout,
                "--bash-allow",
                &bash,
                "--output-format",
                "jsonl",
                "-p",
                "wait",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        server.wait_for_requests(1);
        wait_for_children(root.path());
        if let Some(signal) = signal {
            unsafe {
                libc::kill(child.id() as i32, signal);
            }
        }

        let output = child.wait_with_output().unwrap();

        assert_eq!(output.status.code(), Some(exit_code), "{}", stderr(&output));
        assert!(stderr(&output).contains(error));
        let events = output_events(&output);
        assert_eq!(events.last().unwrap()["type"], "agent_failed");
        assert!(
            events.last().unwrap()["data"]["error"]
                .as_str()
                .unwrap()
                .contains(error)
        );
        assert_children_stopped(root.path());
    }
}
