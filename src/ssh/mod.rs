use anyhow::{Result, anyhow};
use std::process::Command;

pub fn exec_ssh(user: &str, domain: &str, command: &str) -> Result<()> {
    // ssh -o LogLevel=QUIET -o StrictHostKeyChecking=accept-new -tA "$USER"@"$DOMAIN" -- "$COMMAND"
    let status = Command::new("ssh")
        .arg("-o")
        .arg("LogLevel=QUIET")
        .arg("-o")
        .arg("StrictHostKeyChecking=accept-new")
        .arg("-tA")
        .arg(format!("{}@{}", user, domain))
        .arg("--")
        .arg(command)
        .status()?;

    if !status.success() {
        return Err(anyhow!("SSH command failed with status {}", status));
    }

    Ok(())
}

/// Runs `command` on the server and returns its stdout. Without a tty, so the output
/// comes back as the command wrote it.
pub fn output_ssh(user: &str, domain: &str, command: &str) -> Result<String> {
    let output = Command::new("ssh")
        .arg("-o")
        .arg("LogLevel=QUIET")
        .arg("-o")
        .arg("StrictHostKeyChecking=accept-new")
        .arg("-A")
        .arg(format!("{}@{}", user, domain))
        .arg("--")
        .arg(command)
        .output()?;

    if !output.status.success() {
        return Err(anyhow!("SSH command failed with status {}", output.status));
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub fn copy_ssh(user: &str, domain: &str, src: &std::path::Path, dest: &str) -> Result<()> {
    // Place destination after -- to prevent option injection (defense-in-depth)
    let status = Command::new("scp")
        .arg("-o")
        .arg("StrictHostKeyChecking=accept-new")
        .arg("-A")
        .arg("--")
        .arg(src)
        .arg(format!("{}@{}:{}", user, domain, dest))
        .status()?;

    if !status.success() {
        return Err(anyhow!("SCP copy failed with status {}", status));
    }

    Ok(())
}
