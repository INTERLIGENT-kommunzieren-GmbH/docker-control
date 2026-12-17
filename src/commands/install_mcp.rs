//! `install-mcp` — registers `docker-control mcp` as an MCP server with Claude Code by
//! running `claude mcp add`.

use crate::ui;
use anyhow::{Context, Result, anyhow, bail};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Where Claude Code stores the registration — the values of `claude mcp add --scope`.
#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpScope {
    /// Every project of the current user (~/.claude.json)
    User,
    /// This project only, shared with the team through a committed .mcp.json
    Project,
    /// This project only, for the current user
    Local,
}

impl McpScope {
    fn as_str(self) -> &'static str {
        match self {
            McpScope::User => "user",
            McpScope::Project => "project",
            McpScope::Local => "local",
        }
    }
}

const BINARY_NAME: &str = "docker-control";

pub fn execute(project_dir: &Path, scope: McpScope, name: &str) -> Result<()> {
    let claude = find_on_path("claude").ok_or_else(|| {
        anyhow!("Claude Code (`claude`) was not found on PATH. Install it with `dc2 install-claude` first.")
    })?;

    let server_command = server_command(scope)?;
    ui::info(format!(
        "Registering MCP server '{}' ({} scope): {} mcp",
        name,
        scope.as_str(),
        server_command
    ));

    // `claude mcp add` refuses a name that already exists in the scope, so remove any
    // earlier registration first. That makes re-running the command the way to repair
    // a registration pointing at an old path. A failure here just means there was none.
    let _ = Command::new(&claude)
        .args(["mcp", "remove", "--scope", scope.as_str(), name])
        .current_dir(project_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    let status = Command::new(&claude)
        .args(["mcp", "add", "--scope", scope.as_str(), name, "--"])
        .arg(&server_command)
        .arg("mcp")
        // `project` scope writes `.mcp.json` into the working directory.
        .current_dir(project_dir)
        .status()
        .context("Failed to run `claude mcp add`")?;

    if !status.success() {
        bail!("`claude mcp add` failed with status {}", status);
    }

    ui::success(format!(
        "MCP server '{}' installed. Restart Claude Code (or run /mcp) to use it.",
        name
    ));
    if scope == McpScope::Project {
        ui::info(
            "Commit .mcp.json to share it; Claude Code asks each teammate to approve it once.",
        );
    }
    Ok(())
}

/// The command Claude Code should start.
///
/// For `project` scope it is the bare binary name: `.mcp.json` is committed, and an
/// absolute path from this machine would be wrong on every other one.
///
/// Otherwise it is the PATH entry when that is this very binary, e.g. Homebrew's
/// `bin/docker-control`. `current_exe()` resolves to the versioned keg
/// (`Cellar/docker-control/2.9.1/bin/…`), which `brew upgrade` deletes along with the
/// registration's target. A binary that is not the one on PATH (a `cargo run` build) is
/// registered by its own path, since that is the one being installed.
fn server_command(scope: McpScope) -> Result<String> {
    if scope == McpScope::Project {
        return Ok(BINARY_NAME.to_string());
    }
    let exe = std::env::current_exe().context("Could not determine docker-control's path")?;
    let chosen = match find_on_path(BINARY_NAME) {
        Some(on_path) if same_file(&on_path, &exe) => on_path,
        _ => exe,
    };
    Ok(chosen.to_string_lossy().into_owned())
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn find_on_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_scope_uses_the_portable_name() {
        assert_eq!(server_command(McpScope::Project).unwrap(), BINARY_NAME);
    }

    #[test]
    fn other_scopes_use_an_absolute_path() {
        let cmd = server_command(McpScope::User).unwrap();
        assert!(Path::new(&cmd).is_absolute(), "{}", cmd);
    }
}
