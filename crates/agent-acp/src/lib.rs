//! Minimal ACP (Agent Client Protocol) client over a child process's stdio.
//!
//! Messages are newline-delimited JSON-RPC 2.0. Payloads stay as raw `serde_json::Value` so the
//! app can store agent updates exactly as they arrive, including agent-specific extensions.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, anyhow};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, mpsc, oneshot};

/// How to start an agent process.
#[derive(Clone, Debug)]
pub struct AgentConfig {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
}

/// Something the agent sent that is not a response to one of our requests.
#[derive(Debug)]
pub enum AgentEvent {
    /// JSON-RPC notification, e.g. `session/update`.
    Notification { method: String, params: Value },
    /// JSON-RPC request from the agent, e.g. `session/request_permission`. Must be answered.
    Request { id: Value, method: String, params: Value },
    /// A line on stderr.
    Stderr(String),
    /// The process exited. No more events follow.
    Exited { code: Option<i32> },
}

#[derive(Debug)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "JSON-RPC error {}: {}", self.code, self.message)?;
        if let Some(data) = &self.data {
            write!(f, " ({data})")?;
        }
        Ok(())
    }
}
impl std::error::Error for RpcError {}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, RpcError>>>>>;

/// A running agent process and its JSON-RPC connection.
pub struct AgentConnection {
    stdin: Mutex<Option<ChildStdin>>,
    pending: Pending,
    next_id: AtomicU64,
    pid: Option<u32>,
}

impl AgentConnection {
    /// Start the agent and return the connection plus a stream of agent-initiated events.
    pub async fn spawn(config: &AgentConfig) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<AgentEvent>)> {
        Self::spawn_inner(config, false).await
    }

    /// The Codex bridge owns its app-server tree and can signal its group when ACP stdin closes.
    pub async fn spawn_grouped(config: &AgentConfig) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<AgentEvent>)> {
        Self::spawn_inner(config, true).await
    }

    async fn spawn_inner(config: &AgentConfig, _grouped: bool) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<AgentEvent>)> {
        let mut cmd = Command::new(&config.program);
        cmd.args(&config.args)
            .current_dir(&config.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for (k, v) in &config.env {
            cmd.env(k, v);
        }
        #[cfg(unix)]
        if _grouped {
            cmd.process_group(0);
        }
        #[cfg(windows)]
        {
            // CREATE_NO_WINDOW: no console window flashes for the agent.
            cmd.creation_flags(0x0800_0000);
        }
        let mut child: Child = cmd
            .spawn()
            .with_context(|| format!("failed to start agent {:?}", config.program))?;
        let pid = child.id();
        let stdin = child.stdin.take().context("agent stdin")?;
        let stdout = child.stdout.take().context("agent stdout")?;
        let stderr = child.stderr.take().context("agent stderr")?;

        let (tx, rx) = mpsc::unbounded_channel();
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let conn = Arc::new(Self {
            stdin: Mutex::new(Some(stdin)),
            pending: pending.clone(),
            next_id: AtomicU64::new(1),
            pid,
        });

        // stdout reader: route responses to waiters, everything else to the event channel.
        let reader_tx = tx.clone();
        let reader_pending = pending.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let msg: Value = match serde_json::from_str(line) {
                    Ok(v) => v,
                    Err(_) => {
                        tracing::warn!(target: "acp", "non-JSON line from agent: {}", truncate(line, 200));
                        continue;
                    }
                };
                route_message(msg, &reader_pending, &reader_tx).await;
            }
        });

        let stderr_tx = tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let _ = stderr_tx.send(AgentEvent::Stderr(line));
            }
        });

        // Exit watcher: fail every pending request so no caller waits forever.
        let exit_pending = pending.clone();
        tokio::spawn(async move {
            let status = child.wait().await;
            let code = status.ok().and_then(|s| s.code());
            let mut map = exit_pending.lock().await;
            for (_, waiter) in map.drain() {
                let _ = waiter.send(Err(RpcError {
                    code: -32000,
                    message: "agent process exited".into(),
                    data: None,
                }));
            }
            let _ = tx.send(AgentEvent::Exited { code });
        });

        Ok((conn, rx))
    }

    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    async fn write(&self, msg: &Value) -> Result<()> {
        let mut guard = self.stdin.lock().await;
        let stdin = guard.as_mut().ok_or_else(|| anyhow!("agent stdin closed"))?;
        let mut line = serde_json::to_vec(msg)?;
        line.push(b'\n');
        stdin.write_all(&line).await?;
        stdin.flush().await?;
        Ok(())
    }

    /// Send a request and wait for its response.
    pub async fn request(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);
        let msg = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        if let Err(e) = self.write(&msg).await {
            self.pending.lock().await.remove(&id);
            return Err(e);
        }
        match rx.await {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(e)) => Err(e.into()),
            Err(_) => Err(anyhow!("agent connection closed")),
        }
    }

    pub async fn notify(&self, method: &str, params: Value) -> Result<()> {
        self.write(&json!({ "jsonrpc": "2.0", "method": method, "params": params })).await
    }

    pub async fn respond(&self, id: Value, result: Value) -> Result<()> {
        self.write(&json!({ "jsonrpc": "2.0", "id": id, "result": result })).await
    }

    pub async fn respond_error(&self, id: Value, code: i64, message: &str) -> Result<()> {
        self.write(&json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }))
            .await
    }

    /// Stop the agent and every process it started.
    pub async fn kill(&self) {
        self.stdin.lock().await.take();
        if let Some(pid) = self.pid {
            kill_tree(pid).await;
        }
    }
}

async fn route_message(msg: Value, pending: &Pending, tx: &mpsc::UnboundedSender<AgentEvent>) {
    let method = msg.get("method").and_then(Value::as_str).map(str::to_owned);
    let id = msg.get("id").cloned();
    match (method, id) {
        (Some(method), Some(id)) => {
            let params = msg.get("params").cloned().unwrap_or(Value::Null);
            let _ = tx.send(AgentEvent::Request { id, method, params });
        }
        (Some(method), None) => {
            let params = msg.get("params").cloned().unwrap_or(Value::Null);
            let _ = tx.send(AgentEvent::Notification { method, params });
        }
        (None, Some(id)) => {
            let Some(id) = id.as_u64() else { return };
            let Some(waiter) = pending.lock().await.remove(&id) else { return };
            let result = if let Some(err) = msg.get("error") {
                Err(RpcError {
                    code: err.get("code").and_then(Value::as_i64).unwrap_or(-32000),
                    message: err.get("message").and_then(Value::as_str).unwrap_or("").to_owned(),
                    data: err.get("data").cloned(),
                })
            } else {
                Ok(msg.get("result").cloned().unwrap_or(Value::Null))
            };
            let _ = waiter.send(result);
        }
        (None, None) => {}
    }
}

#[cfg(windows)]
/// Stop a process launched by labdesk and the processes it started.
pub async fn kill_tree(pid: u32) {
    // `omp.exe` is a launcher that starts Bun, so the whole tree must go.
    let _ = Command::new("taskkill")
        .args(["/T", "/F", "/PID", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .status()
        .await;
}

#[cfg(not(windows))]
/// Stop a process group started by labdesk, identified by its leader's PID.
pub async fn kill_tree(pid: u32) {
    let _ = Command::new("kill").args(["-KILL", "--", &format!("-{pid}")]).status().await;
}

/// The job `contain_child_processes` made. It stays open for the life of the process.
#[cfg(windows)]
static JOB: std::sync::OnceLock<win32job::Job> = std::sync::OnceLock::new();

/// Put the current process in a kill-on-close job object. Every child process started later
/// inherits it, so nothing survives the app, even if the app crashes.
#[cfg(windows)]
pub fn contain_child_processes() -> Result<()> {
    let job = win32job::Job::create().map_err(|e| anyhow!("job create: {e:?}"))?;
    let mut info = job.query_extended_limit_info().map_err(|e| anyhow!("job query: {e:?}"))?;
    info.limit_kill_on_job_close();
    job.set_extended_limit_info(&info).map_err(|e| anyhow!("job set: {e:?}"))?;
    job.assign_current_process().map_err(|e| anyhow!("job assign: {e:?}"))?;
    let _ = JOB.set(job);
    Ok(())
}

/// Let `cmd` start a process that lives on after this one (an update starts the new labdesk).
/// Only called right before that start: until then no child can leave the job.
#[cfg(windows)]
pub fn leave_job(cmd: &mut std::process::Command) -> Result<()> {
    use std::os::windows::process::CommandExt;
    let Some(job) = JOB.get() else { return Ok(()) };
    let mut info = job.query_extended_limit_info().map_err(|e| anyhow!("job query: {e:?}"))?;
    info.limit_kill_on_job_close().limit_breakaway_ok();
    job.set_extended_limit_info(&info).map_err(|e| anyhow!("job set: {e:?}"))?;
    cmd.creation_flags(0x0100_0000); // CREATE_BREAKAWAY_FROM_JOB
    Ok(())
}

#[cfg(not(windows))]
pub fn contain_child_processes() -> Result<()> {
    Ok(())
}

fn truncate(s: &str, n: usize) -> &str {
    match s.char_indices().nth(n) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// High-level ACP calls used by the app.
pub struct AcpClient {
    pub conn: Arc<AgentConnection>,
}

impl AcpClient {
    pub async fn initialize(&self) -> Result<Value> {
        self.conn
            .request(
                "initialize",
                json!({
                    "protocolVersion": 1,
                    // Advertise only what this client implements.
                    "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false }
                }),
            )
            .await
    }

    pub async fn new_session(&self, cwd: &std::path::Path, mcp_servers: Value) -> Result<Value> {
        self.conn
            .request("session/new", json!({ "cwd": cwd, "mcpServers": mcp_servers }))
            .await
    }

    pub async fn set_config_option(&self, session_id: &str, config_id: &str, value: &str) -> Result<Value> {
        self.conn
            .request(
                "session/set_config_option",
                json!({ "sessionId": session_id, "configId": config_id, "value": value }),
            )
            .await
    }

    /// Send a prompt. Resolves when the turn ends, with the agent's `PromptResponse`.
    pub async fn prompt_text(&self, session_id: &str, text: &str) -> Result<Value> {
        self.conn
            .request(
                "session/prompt",
                json!({ "sessionId": session_id, "prompt": [{ "type": "text", "text": text }] }),
            )
            .await
    }

    pub async fn cancel(&self, session_id: &str) -> Result<()> {
        self.conn.notify("session/cancel", json!({ "sessionId": session_id })).await
    }
}
