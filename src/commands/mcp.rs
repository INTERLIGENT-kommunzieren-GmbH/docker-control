//! `docker-control mcp` — a Model Context Protocol server on stdio, so an MCP client such
//! as Claude Code can drive docker-control as tools.
//!
//! Every tool call runs **this same binary as a subprocess** with the matching CLI
//! arguments, instead of calling the command functions in-process. Three things make
//! that the only workable design:
//!
//! * stdout is the JSON-RPC channel. The commands report through `ui::*`, which prints to
//!   stdout, and spawn `docker`/`composer`/`git` children that inherit it; one stray line
//!   in-process would corrupt the protocol stream.
//! * Many commands call `std::process::exit` (`check_managed`, `console -- <cmd>`), which
//!   would take the whole server down with them.
//! * The subprocess gets stdin from `/dev/null` and its own session (`setsid`), so it has
//!   no controlling terminal. Every `inquire` prompt then fails instead of waiting for
//!   input nobody can give, and neither `sudo` nor `ssh` can open `/dev/tty` and ask for a
//!   password on top of the client's own terminal UI.
//!
//! Commands that cannot run without a person at the keyboard (`init`, `add-deploy-config`,
//! the interactive `console` shell, …) are deliberately not exposed. The ones that are get
//! their questions answered by flags: `deploy --yes`, `update --yes`, `release --bump`,
//! `merge --yes`, and so on.

use anyhow::{Result, anyhow};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::io::{BufRead, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::commands::custom;
use crate::docker;

/// The newest protocol revision this server implements; offered when the client asks for
/// one we don't know.
const LATEST_PROTOCOL_VERSION: &str = "2025-06-18";
const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18"];

/// Output beyond this is cut from the *front*: the end of a build or a failed deploy is
/// where the answer is.
const MAX_OUTPUT_BYTES: usize = 60_000;

/// How long a tool call may run before its process group is killed. `exec` gets a shorter
/// default (it is where a long-running consumer or a `tail -f` ends up); every tool takes
/// `timeout_seconds` to override it.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const DEFAULT_EXEC_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// After the command exits, how long to keep reading output that a leftover background
/// process may still be holding the pipe open for.
const DRAIN_GRACE: Duration = Duration::from_secs(2);

const INSTRUCTIONS: &str = "Controls docker-control (dc2) projects: Docker-based PHP stacks \
with an `htdocs/` application repo, a shared ingress proxy, releases, merges and deploys. \
Every tool works on the project directory the server was started in unless `dir` is given. \
Tools run non-interactively: anything that would prompt either takes its answer as a \
parameter or fails with an error that lists the choices. Use `exec` to run commands \
(composer, bin/console, phpunit, …) inside the project's containers.";

/// Runs the server until the client closes stdin.
///
/// `tools/call` requests run on their own thread, so a slow build or a hung command never
/// holds up `ping`, cancellation or other calls; everything else is answered inline.
pub fn serve(project_dir: &Path) -> Result<()> {
    let server = Arc::new(Server::new(
        std::env::current_exe()?,
        project_dir.to_path_buf(),
    ));
    let out = Arc::new(Mutex::new(std::io::stdout()));

    let mut stdin = std::io::stdin().lock();
    let mut buf = Vec::new();
    loop {
        buf.clear();
        if stdin.read_until(b'\n', &mut buf)? == 0 {
            break;
        }
        // Invalid UTF-8 is not worth dropping the connection over: it turns into U+FFFD
        // and, wherever it lands, a parse error or a garbled argument for that one call.
        let line = String::from_utf8_lossy(&buf);
        let line = line.trim();
        if line.is_empty() {
            continue;
        }

        if let Some(call) = tool_call_request(line) {
            let server = Arc::clone(&server);
            let out = Arc::clone(&out);
            std::thread::spawn(move || {
                if let Some(response) = server.handle_message(call) {
                    let _ = write_message(&out, &response);
                }
            });
        } else if let Some(response) = server.handle_line(line) {
            write_message(&out, &response)?;
        }
    }
    Ok(())
}

/// A single `tools/call` request (not a batch, not a notification), parsed.
fn tool_call_request(line: &str) -> Option<Value> {
    let message: Value = serde_json::from_str(line).ok()?;
    (message.get("method").and_then(Value::as_str) == Some("tools/call")
        && message.get("id").is_some())
    .then_some(message)
}

fn write_message(out: &Mutex<std::io::Stdout>, message: &Value) -> Result<()> {
    let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
    writeln!(out, "{}", message)?;
    out.flush()?;
    Ok(())
}

struct Server {
    exe: PathBuf,
    project_dir: PathBuf,
    /// Tool calls in flight, by request id (as JSON text), for `notifications/cancelled`.
    calls: Mutex<HashMap<String, Arc<CallState>>>,
}

/// What a cancellation needs to reach a running call.
#[derive(Default)]
struct CallState {
    cancelled: AtomicBool,
    /// The child's pid, which is also its process group (it runs `setsid`).
    pid: Mutex<Option<i32>>,
}

impl CallState {
    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Some(pid) = *self.pid.lock().unwrap_or_else(|e| e.into_inner()) {
            kill_group(pid);
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

/// Kills the whole process group: dc2, and the docker/composer/git children it started.
fn kill_group(pid: i32) {
    // SAFETY: plain syscall; a stale group at worst hits nothing (ESRCH).
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
    }
}

impl Server {
    fn new(exe: PathBuf, project_dir: PathBuf) -> Self {
        Self {
            exe,
            project_dir,
            calls: Mutex::new(HashMap::new()),
        }
    }

    /// One line of input is one JSON-RPC message (or a batch). Returns the line to write
    /// back, or `None` for a notification.
    fn handle_line(&self, line: &str) -> Option<Value> {
        let message: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => return Some(error_response(Value::Null, -32700, &e.to_string())),
        };
        match message {
            Value::Array(batch) => {
                let responses: Vec<Value> = batch
                    .into_iter()
                    .filter_map(|m| self.handle_message(m))
                    .collect();
                (!responses.is_empty()).then_some(Value::Array(responses))
            }
            other => self.handle_message(other),
        }
    }

    fn handle_message(&self, message: Value) -> Option<Value> {
        let id = message.get("id").cloned();
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            // A response to a request we never sent, or garbage: nothing to answer.
            return id.map(|id| error_response(id, -32600, "Invalid request"));
        };
        let params = message.get("params").cloned().unwrap_or(Value::Null);

        if method == "notifications/cancelled" {
            if let Some(request) = params.get("requestId") {
                let state = self
                    .calls
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&request.to_string())
                    .cloned();
                if let Some(state) = state {
                    state.cancel();
                }
            }
            return None;
        }

        // Notifications (no id) never get a response.
        let id = id?;

        let result = match method {
            "initialize" => Ok(initialize_result(&params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tool_definitions() })),
            "tools/call" => {
                let key = id.to_string();
                let state = Arc::new(CallState::default());
                self.calls
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(key.clone(), Arc::clone(&state));
                let result = self.call_tool(&params, &state);
                self.calls
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&key);
                // A cancelled request gets no response.
                if state.is_cancelled() {
                    return None;
                }
                Ok(result)
            }
            "resources/list" => Ok(json!({ "resources": [] })),
            "prompts/list" => Ok(json!({ "prompts": [] })),
            _ => Err((-32601, format!("Method not found: {}", method))),
        };

        Some(match result {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err((code, msg)) => error_response(id, code, &msg),
        })
    }

    /// A failing tool is reported as a tool result with `isError`, not as a JSON-RPC error:
    /// the model gets to read why, and can correct the call.
    fn call_tool(&self, params: &Value, state: &CallState) -> Value {
        let name = params.get("name").and_then(Value::as_str).unwrap_or("");
        let empty = Map::new();
        let args = params
            .get("arguments")
            .and_then(Value::as_object)
            .unwrap_or(&empty);

        let outcome = self
            .resolve_dir(args)
            .and_then(|dir| plan(name, args).map(|action| (dir, action)))
            .and_then(|(dir, action)| {
                let timeout = match opt_u64(args, "timeout_seconds")? {
                    Some(secs) => Duration::from_secs(secs.max(1)),
                    None if name == "exec" => DEFAULT_EXEC_TIMEOUT,
                    None => DEFAULT_TIMEOUT,
                };
                self.run(&dir, action, &Limits { state, timeout })
            });

        match outcome {
            Ok((text, ok)) => tool_result(text, !ok),
            Err(e) => tool_result(format!("Error: {:#}", e), true),
        }
    }

    fn resolve_dir(&self, args: &Map<String, Value>) -> Result<PathBuf> {
        let dir = match opt_str(args, "dir")? {
            Some(d) => self.project_dir.join(d),
            None => self.project_dir.clone(),
        };
        if !dir.is_dir() {
            return Err(anyhow!("Project directory {:?} does not exist", dir));
        }
        Ok(dir.canonicalize().unwrap_or(dir))
    }

    fn run(&self, dir: &Path, action: Action, limits: &Limits) -> Result<(String, bool)> {
        match action {
            Action::Dc2(args) => {
                let mut cmd = Command::new(&self.exe);
                cmd.arg("--dir").arg(dir).args(&args);
                let header = format!("$ dc2 {}", shell_words(&args));
                run_captured(cmd, dir, &header, limits)
            }
            Action::Custom(args) => {
                let name = &args[0];
                if custom::find_script_path(dir, name).is_none() {
                    let known: Vec<String> = custom::get_custom_commands(dir)
                        .into_iter()
                        .map(|c| c.name)
                        .collect();
                    return Err(anyhow!(
                        "'{}' is not a custom command of this project. Available: {}",
                        name,
                        if known.is_empty() {
                            "none".to_string()
                        } else {
                            known.join(", ")
                        }
                    ));
                }
                let mut cmd = Command::new(&self.exe);
                cmd.arg("--dir")
                    .arg(dir)
                    .args(&args)
                    // A script named like a built-in would otherwise ask which to run, and
                    // with no terminal the built-in wins.
                    .env(custom::RUN_CUSTOM_ENV, name);
                let header = format!("$ dc2 {}", shell_words(&args));
                run_captured(cmd, dir, &header, limits)
            }
            Action::Logs {
                service,
                tail,
                since,
            } => {
                let mut cmd = Command::new("docker");
                cmd.arg("compose")
                    .arg("--project-directory")
                    .arg(dir)
                    .args(["logs", "--no-color", "--timestamps", "--tail"])
                    .arg(tail.to_string());
                if let Some(since) = &since {
                    cmd.arg("--since").arg(since);
                }
                if let Some(service) = &service {
                    cmd.arg(service);
                }
                docker::pass_www_data_ids(&mut cmd);
                run_captured(cmd, dir, "$ docker compose logs", limits)
            }
            Action::ListCustom => {
                let commands = custom::get_custom_commands(dir);
                if commands.is_empty() {
                    return Ok(("No custom commands in this project.".to_string(), true));
                }
                let text = commands
                    .iter()
                    .map(|c| format!("{} — {}", c.name, c.description))
                    .collect::<Vec<_>>()
                    .join("\n");
                Ok((text, true))
            }
        }
    }
}

/// The bounds a tool call runs within.
struct Limits<'a> {
    state: &'a CallState,
    timeout: Duration,
}

/// What a tool call turns into.
#[derive(Debug, PartialEq)]
enum Action {
    /// Run this binary with these arguments (after `--dir <project>`).
    Dc2(Vec<String>),
    /// A project control script: the name, then its arguments.
    Custom(Vec<String>),
    /// `docker compose logs`, which no dc2 command exposes on its own.
    Logs {
        service: Option<String>,
        tail: u64,
        since: Option<String>,
    },
    ListCustom,
}

/// Maps a tool call to the command it runs. Kept separate from running it so the mapping
/// can be tested without Docker.
fn plan(name: &str, args: &Map<String, Value>) -> Result<Action> {
    let dc2 = |parts: &[&str]| Action::Dc2(parts.iter().map(|s| s.to_string()).collect());

    Ok(match name {
        "status" => dc2(&["status"]),
        "show_running" => dc2(&["show-running"]),
        "start" => dc2(&["start"]),
        "stop" => dc2(&["stop"]),
        "restart" => dc2(&["restart"]),
        "pull" => dc2(&["pull"]),
        "build" => {
            let mut v = vec!["build".to_string()];
            extend_after_separator(&mut v, opt_str_array(args, "args")?);
            Action::Dc2(v)
        }
        "start_ingress" => dc2(&["start-ingress"]),
        "stop_ingress" => dc2(&["stop-ingress"]),
        "restart_ingress" => dc2(&["restart-ingress"]),
        "status_ingress" => dc2(&["status-ingress"]),
        "pull_ingress" => dc2(&["pull-ingress"]),
        "exec" => {
            let command = opt_str_array(args, "command")?;
            if command.is_empty() {
                return Err(anyhow!("`command` must name the program to run"));
            }
            let mut v = vec!["console".to_string()];
            if let Some(container) = opt_positional(args, "container")? {
                v.push(container);
            }
            v.push("--".to_string());
            v.extend(command);
            Action::Dc2(v)
        }
        "logs" => Action::Logs {
            service: opt_positional(args, "service")?,
            tail: opt_u64(args, "tail")?.unwrap_or(200),
            since: opt_positional(args, "since")?,
        },
        "doctor" => {
            let mut v = vec!["doctor".to_string()];
            if opt_bool(args, "fix")? {
                v.push("--fix".to_string());
            }
            Action::Dc2(v)
        }
        "update" => {
            let mut v = vec!["update".to_string()];
            if opt_bool(args, "apply")? {
                v.push("--yes".to_string());
                if opt_bool(args, "force_template")? {
                    v.push("--force-template".to_string());
                }
            } else {
                v.push("--check".to_string());
            }
            Action::Dc2(v)
        }
        "cleanup_backups" => {
            let mut v = vec!["cleanup-backups".to_string(), "--yes".to_string()];
            if let Some(keep) = opt_u64(args, "keep")? {
                v.extend(["--keep".to_string(), keep.to_string()]);
            }
            if let Some(days) = opt_u64(args, "older_than_days")? {
                v.extend(["--older-than".to_string(), days.to_string()]);
            }
            if opt_bool(args, "all")? {
                v.push("--all".to_string());
            }
            if opt_bool(args, "dry_run")? {
                v.push("--dry-run".to_string());
            }
            Action::Dc2(v)
        }
        "release" => {
            let mut v = vec!["release".to_string()];
            if let Some(module) = opt_positional(args, "module")? {
                v.push(module);
            }
            v.extend(["--bump".to_string(), req_str(args, "bump")?]);
            if let Some(branch) = opt_str(args, "branch")? {
                v.extend(["--branch".to_string(), branch]);
            }
            Action::Dc2(v)
        }
        "merge" => {
            let mut v = vec!["merge".to_string()];
            if let Some(module) = opt_positional(args, "module")? {
                v.push(module);
            }
            match req_str(args, "direction")?.as_str() {
                "up" => v.push("--up".to_string()),
                "down" => v.push("--down".to_string()),
                other => return Err(anyhow!("direction must be 'up' or 'down', not '{}'", other)),
            }
            if let Some(branch) = opt_str(args, "branch")? {
                v.extend(["--branch".to_string(), branch]);
            }
            let commits = opt_str_array(args, "commits")?;
            if !commits.is_empty() {
                v.push("--commits".to_string());
                v.push(commits.join(","));
            }
            if !opt_bool_default(args, "push", true)? {
                v.push("--no-push".to_string());
            }
            v.push("--yes".to_string());
            Action::Dc2(v)
        }
        "deploy" => {
            let mut v = vec![
                "deploy".to_string(),
                req_positional(args, "env")?,
                "--release".to_string(),
                req_str(args, "release")?,
                "--yes".to_string(),
            ];
            if let Some(mode) = opt_str(args, "maintenance_mode")? {
                v.extend(["--maintenance-mode".to_string(), mode]);
            }
            Action::Dc2(v)
        }
        "module_list" => dc2(&["module", "list"]),
        "module_link" => {
            let mut v = vec![
                "module".to_string(),
                "link".to_string(),
                req_positional(args, "module")?,
                "--yes".to_string(),
            ];
            if let Some(version) = opt_str(args, "version")? {
                v.extend(["--version".to_string(), version]);
            }
            extend_after_separator(&mut v, opt_str_array(args, "composer_args")?);
            Action::Dc2(v)
        }
        "module_unlink" => {
            let mut v = vec![
                "module".to_string(),
                "unlink".to_string(),
                req_positional(args, "module")?,
                "--yes".to_string(),
            ];
            if opt_bool(args, "purge")? {
                v.push("--purge".to_string());
            }
            Action::Dc2(v)
        }
        "module_create" => {
            let mut v = vec![
                "module".to_string(),
                "create".to_string(),
                req_positional(args, "module")?,
                "--yes".to_string(),
            ];
            if let Some(kind) = opt_str(args, "type")? {
                v.extend(["--type".to_string(), kind]);
            }
            extend_after_separator(&mut v, opt_str_array(args, "composer_args")?);
            Action::Dc2(v)
        }
        "module_purge" => Action::Dc2(vec![
            "module".to_string(),
            "purge".to_string(),
            req_positional(args, "module")?,
            "--yes".to_string(),
        ]),
        "list_custom_commands" => Action::ListCustom,
        "run_custom_command" => {
            let name = req_positional(args, "name")?;
            crate::utils::sanitize_command_name(&name)?;
            let mut v = vec![name];
            v.extend(opt_str_array(args, "args")?);
            Action::Custom(v)
        }
        _ => return Err(anyhow!("Unknown tool: {}", name)),
    })
}

/// Extra arguments for a command that forwards them (to `docker compose build`, to
/// Composer). Behind `--`, so `--no-cache` or `-W` reach that command rather than dc2's
/// own parser.
fn extend_after_separator(v: &mut Vec<String>, extra: Vec<String>) {
    if !extra.is_empty() {
        v.push("--".to_string());
        v.extend(extra);
    }
}

/// Runs `cmd` detached from any terminal, with stdout and stderr interleaved into one
/// pipe so the output reads in the order it happened. Returns the text and whether the
/// command succeeded.
///
/// The call ends early, with its whole process group killed, when it is cancelled or runs
/// past `limits.timeout`.
fn run_captured(
    mut cmd: Command,
    dir: &Path,
    header: &str,
    limits: &Limits,
) -> Result<(String, bool)> {
    let (mut reader, writer) = std::io::pipe()?;
    cmd.current_dir(dir)
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer)
        // Plain text for the model: no ANSI colours from us, docker or composer.
        .env("NO_COLOR", "1")
        .env("CLICOLOR", "0")
        .env("COMPOSER_NO_INTERACTION", "1")
        // Keep git and ssh from asking for anything they could only ask a terminal for.
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_EDITOR", "true");
    // SAFETY: `setsid` is async-signal-safe, and nothing else runs between fork and exec.
    // A new session has no controlling terminal, so nothing in the child can open
    // `/dev/tty` and prompt over the MCP client's own terminal UI.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }

    if limits.state.is_cancelled() {
        return Err(anyhow!("Cancelled"));
    }
    let mut child = cmd.spawn()?;
    let pid = child.id() as i32;
    *limits.state.pid.lock().unwrap_or_else(|e| e.into_inner()) = Some(pid);
    // A cancel that arrived between the check above and recording the pid.
    if limits.state.is_cancelled() {
        kill_group(pid);
    }
    // The `Command` still owns copies of the pipe's write end; until they are closed the
    // reader never sees EOF.
    drop(cmd);

    // Read on a thread into a shared buffer, so this one can watch the clock, and can stop
    // waiting for an EOF that a leftover background process would hold off forever.
    let raw = Arc::new(Mutex::new(Vec::new()));
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    {
        let raw = Arc::clone(&raw);
        std::thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            while let Ok(n) = reader.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                raw.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .extend_from_slice(&chunk[..n]);
            }
            let _ = done_tx.send(());
        });
    }

    let deadline = Instant::now() + limits.timeout;
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if !timed_out && Instant::now() >= deadline {
            timed_out = true;
            kill_group(pid);
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    if done_rx.recv_timeout(DRAIN_GRACE).is_err() {
        // Something in the group still holds the pipe (a backgrounded child): stop it,
        // and take what has been read.
        kill_group(pid);
        let _ = done_rx.recv_timeout(DRAIN_GRACE);
    }
    *limits.state.pid.lock().unwrap_or_else(|e| e.into_inner()) = None;

    let raw = std::mem::take(&mut *raw.lock().unwrap_or_else(|e| e.into_inner()));
    let output = strip_ansi(&String::from_utf8_lossy(&raw));
    let output = truncate_front(output.trim_end(), MAX_OUTPUT_BYTES);
    let code = if timed_out {
        format!(
            "timed out after {}s and was killed (raise `timeout_seconds` if it needs longer)",
            limits.timeout.as_secs()
        )
    } else {
        status
            .code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "killed by a signal".to_string())
    };

    let text = if output.is_empty() {
        format!("{}\n[exit code: {}]", header, code)
    } else {
        format!("{}\n{}\n[exit code: {}]", header, output, code)
    };
    Ok((text, status.success() && !timed_out))
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    // A bare carriage return is a progress-bar redraw: the next visible character on the
    // same line overwrites it, so only the last frame survives. One at the end of a line
    // (or of the output) redraws nothing and must not erase the line.
    let mut pending_cr = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // CSI: parameters and intermediates until a final byte in @..~
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC, DCS, APC, PM, SOS: a string until BEL or ESC \
                Some(']' | 'P' | '_' | '^' | 'X') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' {
                            break;
                        }
                        if c == '\u{1b}' {
                            chars.next();
                            break;
                        }
                    }
                }
                // Charset designation and the like: ESC, an intermediate byte, a final
                // byte (`ESC ( B` from tput).
                Some(' '..='/') => {
                    chars.next();
                }
                // Any other two-character escape (ESC 7, ESC =, …) is already consumed.
                _ => {}
            },
            '\r' if chars.peek() == Some(&'\n') => out.push(c),
            '\r' => pending_cr = true,
            '\n' => {
                pending_cr = false;
                out.push(c);
            }
            _ => {
                if pending_cr {
                    pending_cr = false;
                    match out.rfind('\n') {
                        Some(start) => out.truncate(start + 1),
                        None => out.clear(),
                    }
                }
                out.push(c);
            }
        }
    }
    out
}

fn truncate_front(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut start = s.len() - max;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    // Start on a whole line where there is one.
    if let Some(nl) = s[start..].find('\n') {
        start += nl + 1;
    }
    format!(
        "[… {} bytes of earlier output omitted …]\n{}",
        start,
        &s[start..]
    )
}

fn shell_words(args: &[String]) -> String {
    args.iter()
        .map(|a| {
            if !a.is_empty()
                && a.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_./=:,@%+".contains(c))
            {
                a.clone()
            } else {
                format!("'{}'", a.replace('\'', r"'\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn tool_result(text: String, is_error: bool) -> Value {
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": is_error,
    })
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    })
}

fn initialize_result(params: &Value) -> Value {
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or(LATEST_PROTOCOL_VERSION);
    let version = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) {
        requested
    } else {
        LATEST_PROTOCOL_VERSION
    };
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": { "listChanged": false } },
        "serverInfo": {
            "name": "docker-control",
            "title": "docker-control (dc2)",
            "version": env!("CARGO_PKG_VERSION"),
        },
        "instructions": INSTRUCTIONS,
    })
}

// ---------------------------------------------------------------------------------------
// Argument helpers. A wrong type is an error, never silently ignored: a `fix: "yes"` that
// quietly ran without `--fix` would report success for something that never happened.
// ---------------------------------------------------------------------------------------

fn opt_str(args: &Map<String, Value>, key: &str) -> Result<Option<String>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.trim().is_empty() => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(other) => Err(anyhow!("`{}` must be a string, got {}", key, other)),
    }
}

/// A value that lands in a positional slot of the command line. One starting with `-`
/// would be parsed as an option instead (`service: "--follow"` would make `logs` stream
/// forever), so it is refused.
fn opt_positional(args: &Map<String, Value>, key: &str) -> Result<Option<String>> {
    let value = opt_str(args, key)?;
    if let Some(v) = &value
        && v.starts_with('-')
    {
        return Err(anyhow!("`{}` must not start with '-': '{}'", key, v));
    }
    Ok(value)
}

fn req_positional(args: &Map<String, Value>, key: &str) -> Result<String> {
    opt_positional(args, key)?.ok_or_else(|| anyhow!("`{}` is required", key))
}

fn req_str(args: &Map<String, Value>, key: &str) -> Result<String> {
    opt_str(args, key)?.ok_or_else(|| anyhow!("`{}` is required", key))
}

fn opt_bool(args: &Map<String, Value>, key: &str) -> Result<bool> {
    opt_bool_default(args, key, false)
}

fn opt_bool_default(args: &Map<String, Value>, key: &str, default: bool) -> Result<bool> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        Some(other) => Err(anyhow!("`{}` must be a boolean, got {}", key, other)),
    }
}

fn opt_u64(args: &Map<String, Value>, key: &str) -> Result<Option<u64>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .map(Some)
            .ok_or_else(|| anyhow!("`{}` must be a non-negative integer, got {}", key, v)),
    }
}

fn opt_str_array(args: &Map<String, Value>, key: &str) -> Result<Vec<String>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| {
                v.as_str()
                    .map(String::from)
                    .ok_or_else(|| anyhow!("`{}` must be an array of strings", key))
            })
            .collect(),
        Some(other) => Err(anyhow!(
            "`{}` must be an array of strings, got {}",
            key,
            other
        )),
    }
}

// ---------------------------------------------------------------------------------------
// Tool definitions
// ---------------------------------------------------------------------------------------

/// Hints for the client's permission UI. `read_only` tools change nothing; `destructive`
/// ones can lose work or affect other people (a deploy, a purge, stopping the proxy every
/// project shares).
#[derive(Clone, Copy)]
enum Kind {
    ReadOnly,
    Mutating,
    Destructive,
}

fn tool(name: &str, title: &str, description: &str, kind: Kind, properties: Value) -> Value {
    tool_with_required(name, title, description, kind, properties, &[])
}

fn tool_with_required(
    name: &str,
    title: &str,
    description: &str,
    kind: Kind,
    properties: Value,
    required: &[&str],
) -> Value {
    let mut props = properties.as_object().cloned().unwrap_or_default();
    props.insert(
        "dir".to_string(),
        json!({
            "type": "string",
            "description": "Project directory, absolute or relative to the server's working directory. Defaults to the server's working directory.",
        }),
    );
    if name != "list_custom_commands" {
        props.insert(
            "timeout_seconds".to_string(),
            json!({
                "type": "integer",
                "minimum": 1,
                "description": "Kill the command after this many seconds. Default 600 for exec, 3600 otherwise.",
            }),
        );
    }
    let (read_only, destructive) = match kind {
        Kind::ReadOnly => (true, false),
        Kind::Mutating => (false, false),
        Kind::Destructive => (false, true),
    };
    json!({
        "name": name,
        "title": title,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": props,
            "required": required,
            "additionalProperties": false,
        },
        "annotations": {
            "title": title,
            "readOnlyHint": read_only,
            "destructiveHint": destructive,
            "openWorldHint": true,
        },
    })
}

fn tool_definitions() -> Vec<Value> {
    let module_prop =
        json!({ "type": "string", "description": "Vendor module as <vendor>/<name>." });
    let opt_module_prop = json!({
        "type": "string",
        "description": "Vendor module (directory under htdocs/vendor/) to act on instead of the main project. Omit for the main project.",
    });
    let composer_args = json!({
        "type": "array",
        "items": { "type": "string" },
        "description": "Extra arguments for Composer, e.g. [\"-W\"].",
    });

    vec![
        // --- project lifecycle ------------------------------------------------------
        tool(
            "status",
            "Project status",
            "Show the project's status (managed, running, template sync) and `docker compose ps`.",
            Kind::ReadOnly,
            json!({}),
        ),
        tool(
            "show_running",
            "Running projects",
            "List every running project on this host that docker-control manages.",
            Kind::ReadOnly,
            json!({}),
        ),
        tool(
            "start",
            "Start project",
            "Start the project's containers (`docker compose up -d`) and verify the www-data remap.",
            Kind::Mutating,
            json!({}),
        ),
        tool(
            "stop",
            "Stop project",
            "Stop and remove the project's containers (`docker compose down --remove-orphans`). Volumes are kept.",
            Kind::Mutating,
            json!({}),
        ),
        tool(
            "restart",
            "Restart project",
            "Recreate the project's containers (down, then up -d).",
            Kind::Mutating,
            json!({}),
        ),
        tool(
            "pull",
            "Pull images",
            "Pull the latest images for the project's services. Running containers keep the old image until a restart.",
            Kind::Mutating,
            json!({}),
        ),
        tool(
            "build",
            "Build images",
            "Build the project's images (`docker compose build`).",
            Kind::Mutating,
            json!({
                "args": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Extra arguments for `docker compose build`, e.g. [\"--no-cache\", \"php\"].",
                },
            }),
        ),
        // --- working inside the stack ----------------------------------------------
        tool_with_required(
            "exec",
            "Run in container",
            "Run a command inside a project container (`dc2 console <container> -- <command>`). In the php container it runs as www-data in /var/www/html (htdocs/) with the project's Composer setup, so use it for composer, bin/console, phpunit, etc. The command is passed as argv without a shell; for pipes or redirects use [\"bash\", \"-lc\", \"...\"]. Non-interactive: no TTY, no stdin.",
            Kind::Mutating,
            json!({
                "command": {
                    "type": "array",
                    "items": { "type": "string" },
                    "minItems": 1,
                    "description": "Program and arguments, e.g. [\"composer\", \"install\"].",
                },
                "container": {
                    "type": "string",
                    "description": "Compose service to run in. Defaults to php.",
                },
            }),
            &["command"],
        ),
        tool(
            "logs",
            "Container logs",
            "Show recent logs of the project's containers (`docker compose logs`).",
            Kind::ReadOnly,
            json!({
                "service": { "type": "string", "description": "Only this compose service (e.g. php, db). Omit for all." },
                "tail": { "type": "integer", "minimum": 0, "description": "Lines per container, default 200." },
                "since": { "type": "string", "description": "Only newer logs: a timestamp or a duration like 10m or 2h." },
            }),
        ),
        tool(
            "doctor",
            "Doctor",
            "Check that the container's www-data runs as the host user and that the host user owns the project files. `fix` re-owns files with sudo, which works here only if sudo needs no password.",
            Kind::Mutating,
            json!({
                "fix": { "type": "boolean", "description": "Re-own foreign-owned files (sudo chown -R). Default false." },
            }),
        ),
        tool(
            "update",
            "Template update",
            "Compare the project with the current docker-control template. By default only reports pending changes (exit code non-zero when there are some). With `apply`, applies them; files changed both locally and upstream are not overwritten unless `force_template` is set.",
            Kind::Mutating,
            json!({
                "apply": { "type": "boolean", "description": "Apply the changes instead of just reporting them. Default false." },
                "force_template": { "type": "boolean", "description": "With apply: overwrite every template-owned file, discarding local edits." },
            }),
        ),
        tool(
            "cleanup_backups",
            "Clean up backups",
            "Delete old backup_* folders that update/migrate left in the project. Keeps the 5 most recent unless told otherwise. Use dry_run to see what would go.",
            Kind::Destructive,
            json!({
                "keep": { "type": "integer", "minimum": 0, "description": "Keep this many most recent backups." },
                "older_than_days": { "type": "integer", "minimum": 0, "description": "Delete backups older than this many days." },
                "all": { "type": "boolean", "description": "Delete every backup." },
                "dry_run": { "type": "boolean", "description": "Only list what would be deleted." },
            }),
        ),
        // --- ingress ---------------------------------------------------------------
        tool(
            "status_ingress",
            "Ingress status",
            "Show the shared ingress (reverse proxy) containers.",
            Kind::ReadOnly,
            json!({}),
        ),
        tool(
            "start_ingress",
            "Start ingress",
            "Start the shared ingress (reverse proxy) that serves every project on this host.",
            Kind::Mutating,
            json!({}),
        ),
        tool(
            "stop_ingress",
            "Stop ingress",
            "Stop the shared ingress. Every project on this host loses HTTPS until it is started again.",
            Kind::Destructive,
            json!({}),
        ),
        tool(
            "restart_ingress",
            "Restart ingress",
            "Restart the shared ingress. Briefly drops HTTPS for every project on this host.",
            Kind::Mutating,
            json!({}),
        ),
        tool(
            "pull_ingress",
            "Pull ingress images",
            "Pull the latest ingress images.",
            Kind::Mutating,
            json!({}),
        ),
        // --- modules ---------------------------------------------------------------
        tool(
            "module_list",
            "List modules",
            "List the application's vendor modules and which are linked for development.",
            Kind::ReadOnly,
            json!({}),
        ),
        tool_with_required(
            "module_link",
            "Link module",
            "Move a vendor module from htdocs/vendor/ to htdocs/modules/ and symlink it back via a Composer path repository, so it can be developed in place.",
            Kind::Mutating,
            json!({
                "module": module_prop.clone(),
                "version": { "type": "string", "description": "Version to pin in the path repository. Default: the version in composer.lock." },
                "composer_args": composer_args.clone(),
            }),
            &["module"],
        ),
        tool_with_required(
            "module_unlink",
            "Unlink module",
            "Restore a linked module to a normal Composer install under vendor/. The checkout stays in htdocs/modules/ unless `purge` is set.",
            Kind::Destructive,
            json!({
                "module": module_prop.clone(),
                "purge": { "type": "boolean", "description": "Also delete the development checkout, including uncommitted or unpushed work." },
            }),
            &["module"],
        ),
        tool_with_required(
            "module_create",
            "Create module",
            "Scaffold a new module in htdocs/modules/ (git repo on main, composer.json, src/), require it, and link it for development.",
            Kind::Mutating,
            json!({
                "module": module_prop.clone(),
                "type": { "type": "string", "description": "Composer package type. Default: library." },
                "composer_args": composer_args,
            }),
            &["module"],
        ),
        tool_with_required(
            "module_purge",
            "Purge module checkout",
            "Delete a development checkout an earlier unlink left in htdocs/modules/, including uncommitted or unpushed work.",
            Kind::Destructive,
            json!({ "module": module_prop }),
            &["module"],
        ),
        // --- release & deploy ------------------------------------------------------
        tool_with_required(
            "release",
            "Create release",
            "Create a release of the main project or a vendor module and push it. major/minor (or the first release) cut a new X.Y.x branch; patch tags X.Y.Z on an existing X.Y.x branch. Pushes to the remote.",
            Kind::Destructive,
            json!({
                "bump": { "type": "string", "enum": ["major", "minor", "patch"], "description": "Kind of release." },
                "branch": { "type": "string", "description": "For patch: the X.Y.x branch to release. Required when there is more than one." },
                "module": opt_module_prop.clone(),
            }),
            &["bump"],
        ),
        tool_with_required(
            "merge",
            "Merge release branch",
            "Cherry-pick between a release branch and the primary branch onto a merge branch and push it for a PR. `up` brings every commit of the release branch into primary (skipping release: commits); `down` backports the chosen `commits` from primary into the release branch. Called for `down` without `commits`, it fails with the list of candidates to choose from. A cherry-pick conflict aborts the merge.",
            Kind::Destructive,
            json!({
                "direction": { "type": "string", "enum": ["up", "down"] },
                "branch": { "type": "string", "description": "The X.Y.x release branch. Required when there is more than one." },
                "commits": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "For down: hashes (at least 4 characters) of the commits to backport.",
                },
                "push": { "type": "boolean", "description": "Push the merge branch. Default true; false keeps it in a local worktree under releases/." },
                "module": opt_module_prop,
            }),
            &["direction"],
        ),
        tool_with_required(
            "deploy",
            "Deploy release",
            "Deploy a release tag to an environment from .deploy.json over SSH: build, upload, migrate, switch the live symlink. Affects a live server.",
            Kind::Destructive,
            json!({
                "env": { "type": "string", "description": "Environment name from .deploy.json, e.g. production, staging." },
                "release": { "type": "string", "description": "Release tag to deploy, e.g. 2.4.1." },
                "maintenance_mode": { "type": "string", "enum": ["hard", "soft"], "description": "Maintenance mode during the switch. Default hard." },
            }),
            &["env", "release"],
        ),
        // --- custom scripts --------------------------------------------------------
        tool(
            "list_custom_commands",
            "List custom commands",
            "List the project's custom control scripts (control-scripts/ and htdocs/.docker-control/control-scripts/).",
            Kind::ReadOnly,
            json!({}),
        ),
        tool_with_required(
            "run_custom_command",
            "Run custom command",
            "Run one of the project's custom control scripts (only those; see list_custom_commands). A script named like a built-in command runs the script.",
            Kind::Mutating,
            json!({
                "name": { "type": "string", "description": "Script name." },
                "args": { "type": "array", "items": { "type": "string" }, "description": "Arguments for the script." },
            }),
            &["name"],
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap()
    }

    fn dc2(parts: &[&str]) -> Action {
        Action::Dc2(parts.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn every_listed_tool_has_a_plan_and_vice_versa() {
        for def in tool_definitions() {
            let name = def["name"].as_str().unwrap();
            // Fill every required field with something plausible; the point is only
            // that the name is known to `plan`.
            let mut a = Map::new();
            for req in def["inputSchema"]["required"].as_array().unwrap() {
                let key = req.as_str().unwrap();
                let schema = &def["inputSchema"]["properties"][key];
                let value = match schema["type"].as_str() {
                    Some("array") => json!(["x"]),
                    _ => match schema["enum"].as_array() {
                        Some(e) => e[0].clone(),
                        None => json!("x"),
                    },
                };
                a.insert(key.to_string(), value);
            }
            assert!(plan(name, &a).is_ok(), "tool {} has no plan", name);
        }
        assert!(plan("nope", &Map::new()).is_err());
    }

    #[test]
    fn exec_maps_to_console_after_separator() {
        assert_eq!(
            plan("exec", &args(json!({ "command": ["php", "--version"] }))).unwrap(),
            dc2(&["console", "--", "php", "--version"])
        );
        assert_eq!(
            plan(
                "exec",
                &args(json!({ "command": ["mysql", "-e", "select 1"], "container": "db" }))
            )
            .unwrap(),
            dc2(&["console", "db", "--", "mysql", "-e", "select 1"])
        );
        assert!(plan("exec", &args(json!({ "command": [] }))).is_err());
    }

    #[test]
    fn update_only_checks_unless_asked_to_apply() {
        assert_eq!(
            plan("update", &Map::new()).unwrap(),
            dc2(&["update", "--check"])
        );
        assert_eq!(
            plan("update", &args(json!({ "apply": true }))).unwrap(),
            dc2(&["update", "--yes"])
        );
    }

    #[test]
    fn merge_and_release_are_unattended() {
        assert_eq!(
            plan(
                "merge",
                &args(json!({ "direction": "down", "branch": "2.8.x", "commits": ["abcd123", "ef01234"] }))
            )
            .unwrap(),
            dc2(&[
                "merge",
                "--down",
                "--branch",
                "2.8.x",
                "--commits",
                "abcd123,ef01234",
                "--yes"
            ])
        );
        assert!(plan("merge", &args(json!({ "direction": "sideways" }))).is_err());
        assert_eq!(
            plan(
                "release",
                &args(json!({ "bump": "patch", "branch": "2.8.x" }))
            )
            .unwrap(),
            dc2(&["release", "--bump", "patch", "--branch", "2.8.x"])
        );
    }

    #[test]
    fn deploy_requires_env_and_release() {
        assert!(plan("deploy", &args(json!({ "env": "staging" }))).is_err());
        assert_eq!(
            plan(
                "deploy",
                &args(json!({ "env": "staging", "release": "1.2.3" }))
            )
            .unwrap(),
            dc2(&["deploy", "staging", "--release", "1.2.3", "--yes"])
        );
    }

    #[test]
    fn wrong_argument_types_are_errors() {
        assert!(plan("doctor", &args(json!({ "fix": "yes" }))).is_err());
        assert!(plan("logs", &args(json!({ "tail": -1 }))).is_err());
    }

    #[test]
    fn custom_command_names_are_sanitized() {
        assert!(plan("run_custom_command", &args(json!({ "name": "../evil" }))).is_err());
        assert!(
            plan(
                "run_custom_command",
                &args(json!({ "name": "--stop-ssh-agent" }))
            )
            .is_err()
        );
        assert_eq!(
            plan(
                "run_custom_command",
                &args(json!({ "name": "sync", "args": ["mcp"] }))
            )
            .unwrap(),
            Action::Custom(vec!["sync".to_string(), "mcp".to_string()])
        );
    }

    #[test]
    fn only_existing_scripts_run_as_custom_commands() {
        let dir = tempfile::tempdir().unwrap();
        let server = Server::new(PathBuf::from("/bin/true"), dir.path().to_path_buf());
        let state = CallState::default();
        let limits = Limits {
            state: &state,
            timeout: Duration::from_secs(30),
        };
        let err = server
            .run(
                dir.path(),
                Action::Custom(vec!["upgrade".to_string()]),
                &limits,
            )
            .unwrap_err();
        assert!(err.to_string().contains("not a custom command"), "{}", err);
    }

    #[test]
    fn option_like_positionals_are_refused() {
        assert!(plan("logs", &args(json!({ "service": "--follow" }))).is_err());
        assert!(plan("logs", &args(json!({ "since": "-f" }))).is_err());
        assert!(
            plan(
                "exec",
                &args(json!({ "container": "--help", "command": ["ls"] }))
            )
            .is_err()
        );
        assert!(plan("deploy", &args(json!({ "env": "-x", "release": "1.0.0" }))).is_err());
    }

    #[test]
    fn forwarded_arguments_go_behind_a_separator() {
        assert_eq!(
            plan("build", &args(json!({ "args": ["--no-cache", "php"] }))).unwrap(),
            dc2(&["build", "--", "--no-cache", "php"])
        );
        assert_eq!(
            plan(
                "module_link",
                &args(json!({ "module": "a/b", "composer_args": ["-W"] }))
            )
            .unwrap(),
            dc2(&["module", "link", "a/b", "--yes", "--", "-W"])
        );
        assert_eq!(plan("build", &Map::new()).unwrap(), dc2(&["build"]));
    }

    #[test]
    fn a_command_past_its_timeout_is_killed() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "echo started; sleep 30"]);
        let state = CallState::default();
        let limits = Limits {
            state: &state,
            timeout: Duration::from_millis(300),
        };
        let started = Instant::now();
        let (text, ok) = run_captured(cmd, &std::env::temp_dir(), "$ test", &limits).unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(!ok);
        assert!(text.contains("started"), "{}", text);
        assert!(text.contains("timed out"), "{}", text);
    }

    #[test]
    fn a_cancelled_call_is_killed() {
        let state = Arc::new(CallState::default());
        let canceller = Arc::clone(&state);
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            canceller.cancel();
        });
        let mut cmd = Command::new("sleep");
        cmd.arg("30");
        let limits = Limits {
            state: &state,
            timeout: Duration::from_secs(60),
        };
        let started = Instant::now();
        let (_, ok) = run_captured(cmd, &std::env::temp_dir(), "$ test", &limits).unwrap();
        handle.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(!ok);
    }

    #[test]
    fn a_leftover_background_process_does_not_hang_the_call() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30 & echo parent done"]);
        let state = CallState::default();
        let limits = Limits {
            state: &state,
            timeout: Duration::from_secs(60),
        };
        let started = Instant::now();
        let (text, ok) = run_captured(cmd, &std::env::temp_dir(), "$ test", &limits).unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(ok, "{}", text);
        assert!(text.contains("parent done"), "{}", text);
    }

    #[test]
    fn protocol_handshake_and_errors() {
        let server = Server::new(PathBuf::from("/bin/false"), std::env::temp_dir());
        let init = server
            .handle_line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#)
            .unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init["result"]["serverInfo"]["name"], "docker-control");

        assert!(
            server
                .handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
                .is_none()
        );

        let list = server
            .handle_line(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)
            .unwrap();
        assert!(list["result"]["tools"].as_array().unwrap().len() > 20);

        let missing = server
            .handle_line(r#"{"jsonrpc":"2.0","id":3,"method":"nope"}"#)
            .unwrap();
        assert_eq!(missing["error"]["code"], -32601);

        let parse = server.handle_line("{not json").unwrap();
        assert_eq!(parse["error"]["code"], -32700);

        let bad_call = server
            .handle_line(r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"deploy","arguments":{}}}"#)
            .unwrap();
        assert_eq!(bad_call["result"]["isError"], true);
    }

    #[test]
    fn ansi_and_progress_redraws_are_stripped() {
        assert_eq!(strip_ansi("\u{1b}[1;34mhello\u{1b}[0m"), "hello");
        assert_eq!(strip_ansi("a\n10%\r50%\r100%\nb"), "a\n100%\nb");
        assert_eq!(strip_ansi("line\r\nnext"), "line\r\nnext");
        // A trailing redraw erases nothing.
        assert_eq!(strip_ansi("a\nDone 100%\r"), "a\nDone 100%");
        assert_eq!(strip_ansi("Done\r\u{1b}[K\nnext"), "Done\nnext");
        // Charset designation leaves no stray byte.
        assert_eq!(strip_ansi("\u{1b}(Bfoo"), "foo");
    }

    #[test]
    fn long_output_keeps_the_end() {
        let s = format!("{}\nTHE END", "x".repeat(100));
        let t = truncate_front(&s, 20);
        assert!(t.ends_with("THE END"));
        assert!(t.starts_with("[…"));
    }

    #[test]
    fn captured_output_interleaves_and_reports_exit_code() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "echo out; echo err >&2; exit 3"]);
        let state = CallState::default();
        let limits = Limits {
            state: &state,
            timeout: Duration::from_secs(30),
        };
        let (text, ok) = run_captured(cmd, &std::env::temp_dir(), "$ test", &limits).unwrap();
        assert!(!ok);
        assert!(text.contains("out\nerr"), "{}", text);
        assert!(text.ends_with("[exit code: 3]"));
    }
}
