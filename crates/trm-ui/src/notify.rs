//! Windows desktop notifications, shown as a balloon from the tray through PowerShell and
//! `System.Windows.Forms`, which ship with every Windows install. The text travels in
//! environment variables, never in the script, so it cannot be interpreted as code.

use std::{
    io,
    os::windows::process::CommandExt,
    process::{Command, Stdio},
    thread,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const SCRIPT: &str = "\
Add-Type -AssemblyName System.Windows.Forms; \
Add-Type -AssemblyName System.Drawing; \
$n = New-Object System.Windows.Forms.NotifyIcon; \
$n.Icon = [System.Drawing.SystemIcons]::Information; \
$n.Visible = $true; \
$n.ShowBalloonTip(8000, $env:TRM_NOTIFY_TITLE, $env:TRM_NOTIFY_BODY, \
[System.Windows.Forms.ToolTipIcon]::Info); \
Start-Sleep -Seconds 9; \
$n.Dispose()";

/// Shows a notification and returns at once. Fails only if PowerShell cannot be started.
pub fn show(title: &str, body: &str) -> io::Result<()> {
    let mut command = Command::new("powershell.exe");
    command
        .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
        .env("TRM_NOTIFY_TITLE", title)
        .env("TRM_NOTIFY_BODY", body)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    let mut child = command.spawn()?;
    // Reap the child once the balloon is gone.
    thread::spawn(move || {
        if let Err(e) = child.wait() {
            eprintln!("trm-ui: waiting for the notification process failed: {e}");
        }
    });
    Ok(())
}
