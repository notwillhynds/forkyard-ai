//! Short-lived CLI queries and shutdown of owned processes.
use crate::LaunchPlan;
use anyhow::{Context, Result, bail, ensure};
use std::{
    io::Read,
    process::Stdio,
    sync::mpsc,
    time::{Duration, Instant},
};

/// Capture a CLI's answer with a deadline. A child may write more than a pipe
/// can buffer, or leave the pipe open in a descendant after exiting.
pub(crate) fn query(plan: &LaunchPlan, asked: &str, timeout: Duration) -> Result<Vec<u8>> {
    let mut child = plan
        .command()?
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("Run {asked}"))?;
    let output = child.stdout.take().context("Open output")?;
    let (sender, answer) = mpsc::sync_channel(1);
    const MAX_BYTES: u64 = 16 * 1024 * 1024;
    std::thread::spawn(move || {
        let mut bytes = vec![];
        let result = output.take(MAX_BYTES + 1).read_to_end(&mut bytes);
        let _ = sender.send(result.map(|_| bytes));
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            #[cfg(windows)]
            terminate_tree(child.id());
            let _ = child.kill();
            let _ = child.wait();
            bail!("No answer to {asked}");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    ensure!(status.success(), "{asked} failed");
    let bytes = answer
        .recv_timeout(Duration::from_secs(1))
        .with_context(|| format!("Read the answer to {asked}"))??;
    ensure!(
        bytes.len() as u64 <= MAX_BYTES,
        "The answer to {asked} is too large"
    );
    Ok(bytes)
}

/// Stop an owned Windows child and its descendants (including npm's Node
/// launcher). Unix process groups are handled by the respective owners.
#[cfg(windows)]
pub fn terminate_tree(pid: u32) -> bool {
    use std::{
        os::windows::process::CommandExt,
        process::{Command, Stdio},
    };
    let taskkill = std::env::var_os("SystemRoot")
        .map(|root| std::path::PathBuf::from(root).join("System32/taskkill.exe"))
        .unwrap_or_else(|| "taskkill.exe".into());
    Command::new(taskkill)
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .creation_flags(0x08000000)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}
