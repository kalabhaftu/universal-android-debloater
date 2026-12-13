//! Higher-level ADB controls used by the desktop app manager.
//!
//! Commands that target an installed package validate its package ID and pass the
//! selected device explicitly. The interactive console deliberately accepts a raw
//! Android shell command because that is its purpose; callers should label it as
//! an advanced command surface.

use crate::core::sync::Phone;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

const MAX_CONSOLE_COMMAND_BYTES: usize = 4096;
const MAX_LOGCAT_CAPACITY: usize = 4096;
const MAX_LOG_LINE_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageOperation {
    ForceStop,
    ClearData,
    ReinstallExisting,
    Disable,
    Enable,
    Uninstall,
}

impl PackageOperation {
    pub fn label(self) -> &'static str {
        match self {
            Self::ForceStop => "Force stop",
            Self::ClearData => "Clear data",
            Self::ReinstallExisting => "Reinstall existing",
            Self::Disable => "Disable",
            Self::Enable => "Enable",
            Self::Uninstall => "Uninstall",
        }
    }
}

/// Run one package lifecycle action for a specific Android user.
pub fn run_package_operation(
    phone: &Phone,
    user_id: u16,
    package: &str,
    operation: PackageOperation,
) -> Result<String, String> {
    validate_device_id(&phone.adb_id)?;
    validate_package_name(package)?;

    let user = user_id.to_string();
    let result = match operation {
        PackageOperation::ForceStop => {
            run_shell(phone, &format!("am force-stop --user {user} {package}"))
        }
        PackageOperation::ClearData => {
            run_shell(phone, &format!("pm clear --user {user} {package}"))
        }
        PackageOperation::ReinstallExisting => {
            let current = run_shell(
                phone,
                &format!("cmd package install-existing --user {user} {package}"),
            );
            if let Ok(output) = &current {
                if !contains_failure(output) {
                    return current;
                }
            }
            run_shell(
                phone,
                &format!("pm install-existing --user {user} {package}"),
            )
        }
        PackageOperation::Disable => {
            if phone.android_sdk >= 23 {
                run_shell(phone, &format!("pm disable-user --user {user} {package}"))
            } else {
                run_shell(phone, &format!("pm disable {package}"))
            }
        }
        PackageOperation::Enable => run_shell(phone, &format!("pm enable --user {user} {package}")),
        PackageOperation::Uninstall => {
            run_shell(phone, &format!("pm uninstall --user {user} {package}"))
        }
    };

    let output = match result {
        Ok(output) => output,
        Err(error) => return Err(error),
    };
    if contains_failure(&output) {
        Err(format!(
            "{} failed for {package}: {output}",
            operation.label()
        ))
    } else {
        Ok(output)
    }
}

/// Pair an Android device using the Wi-Fi debugging pairing address and 6-digit code.
pub fn pair_wireless_device(address: &str, pairing_code: &str) -> Result<String, String> {
    validate_tcp_address(address)?;
    if pairing_code.len() != 6 || !pairing_code.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("Enter the six-digit pairing code shown on the Android device".to_string());
    }
    run_adb_global(&["pair", address, pairing_code])
}

/// Connect to a device's wireless-debugging connection address.
pub fn connect_wireless_device(address: &str) -> Result<String, String> {
    validate_tcp_address(address)?;
    run_adb_global(&["connect", address])
}

/// Disconnect one wireless-debugging address, or all addresses if `address` is `None`.
pub fn disconnect_wireless_device(address: Option<&str>) -> Result<String, String> {
    match address {
        Some(address) => {
            validate_tcp_address(address)?;
            run_adb_global(&["disconnect", address])
        }
        None => run_adb_global(&["disconnect"]),
    }
}

/// Run a raw command through `adb shell` on the selected device.
///
/// Shell metacharacters are intentionally preserved for an interactive ADB console.
/// Package-management UI actions should use [`run_package_operation`] instead.
pub fn run_console_command(phone: &Phone, command: &str) -> Result<String, String> {
    validate_device_id(&phone.adb_id)?;
    let command = command.trim();
    if command.is_empty() {
        return Err("Enter an ADB shell command".to_string());
    }
    if command.len() > MAX_CONSOLE_COMMAND_BYTES {
        return Err(format!(
            "Console commands are limited to {MAX_CONSOLE_COMMAND_BYTES} bytes"
        ));
    }
    if command.contains('\0') {
        return Err("Console command contains an invalid character".to_string());
    }
    run_adb_for(phone, &["shell", command])
}

/// Bounded live logcat reader. The producer drops oldest entries when full.
pub struct LogcatStream {
    child: Child,
    lines: Arc<Mutex<VecDeque<String>>>,
    capacity: usize,
}

impl LogcatStream {
    /// Return the current ring-buffer contents, oldest first.
    pub fn snapshot(&self) -> Vec<String> {
        self.lines
            .lock()
            .map(|lines| lines.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Stop the logcat child process. Safe to call more than once.
    pub fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }
}

impl Drop for LogcatStream {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Start a per-device `adb logcat` process and retain only the newest `capacity` lines.
pub fn start_logcat_stream(phone: &Phone, capacity: usize) -> Result<LogcatStream, String> {
    validate_device_id(&phone.adb_id)?;
    let capacity = capacity.clamp(1, MAX_LOGCAT_CAPACITY);
    let mut command = Command::new(crate::core::sync::adb_program());
    command
        .arg("-s")
        .arg(&phone.adb_id)
        .args(["logcat", "-v", "time"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    hide_console(&mut command);
    let mut child = command
        .spawn()
        .map_err(|error| format!("Could not start adb logcat: {error}"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Could not read adb logcat output".to_string())?;
    let lines = Arc::new(Mutex::new(VecDeque::with_capacity(capacity)));
    let writer_lines = Arc::clone(&lines);
    thread::Builder::new()
        .name("uad-logcat-reader".to_string())
        .spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(mut line) = line else { break };
                if line.len() > MAX_LOG_LINE_BYTES {
                    let mut end = MAX_LOG_LINE_BYTES;
                    while !line.is_char_boundary(end) {
                        end -= 1;
                    }
                    line.truncate(end);
                    line.push_str("… [truncated]");
                }
                if let Ok(mut buffer) = writer_lines.lock() {
                    if buffer.len() == capacity {
                        buffer.pop_front();
                    }
                    buffer.push_back(line);
                } else {
                    break;
                }
            }
        })
        .map_err(|error| {
            let _ = child.kill();
            let _ = child.wait();
            format!("Could not start logcat reader: {error}")
        })?;

    Ok(LogcatStream {
        child,
        lines,
        capacity,
    })
}

fn run_shell(phone: &Phone, command: &str) -> Result<String, String> {
    run_adb_for(phone, &["shell", command])
}

fn run_adb_global(args: &[&str]) -> Result<String, String> {
    let mut command = Command::new(crate::core::sync::adb_program());
    command.args(args);
    run_output(command)
}

fn run_adb_for(phone: &Phone, args: &[&str]) -> Result<String, String> {
    validate_device_id(&phone.adb_id)?;
    let mut command = Command::new(crate::core::sync::adb_program());
    command.arg("-s").arg(&phone.adb_id).args(args);
    run_output(command)
}

fn run_output(mut command: Command) -> Result<String, String> {
    hide_console(&mut command);
    let output = crate::core::process::output(&mut command)
        .map_err(|error| format!("Could not run adb: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let combined = if stdout.is_empty() {
        stderr.clone()
    } else if stderr.is_empty() {
        stdout.clone()
    } else {
        format!("{stdout}\n{stderr}")
    };
    if output.status.success() {
        Ok(combined)
    } else if combined.is_empty() {
        Err(format!("adb exited with {}", output.status))
    } else {
        Err(combined)
    }
}

fn contains_failure(output: &str) -> bool {
    output
        .lines()
        .any(|line| line.starts_with("Failure") || line.starts_with("Error"))
}

fn validate_device_id(device_id: &str) -> Result<(), String> {
    if device_id.trim().is_empty() || device_id.contains('\0') {
        Err("No valid Android device is selected".to_string())
    } else {
        Ok(())
    }
}

fn validate_package_name(package: &str) -> Result<(), String> {
    let valid = !package.is_empty()
        && package.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        });
    if valid {
        Ok(())
    } else {
        Err(format!("Invalid Android package name: {package}"))
    }
}

fn validate_tcp_address(address: &str) -> Result<(), String> {
    let (host, port, is_ipv6) = if let Some(rest) = address.strip_prefix('[') {
        let (host, suffix) = rest
            .split_once(']')
            .ok_or_else(|| "IPv6 addresses must use [address]:port format".to_string())?;
        if host.parse::<std::net::Ipv6Addr>().is_err() {
            return Err("Enter a valid IPv6 address".to_string());
        }
        let port = suffix
            .strip_prefix(':')
            .ok_or_else(|| "Enter an address in host:port format".to_string())?;
        (host, port, true)
    } else {
        let (host, port) = address
            .rsplit_once(':')
            .ok_or_else(|| "Enter an address in host:port format".to_string())?;
        if host.contains(':') {
            return Err("IPv6 addresses must use [address]:port format".to_string());
        }
        (host, port, false)
    };
    if host.is_empty() || (!is_ipv6 && !valid_hostname(host)) {
        return Err("Address contains an invalid host".to_string());
    }
    let port: u16 = port
        .parse()
        .map_err(|_| "Port must be a number from 1 to 65535".to_string())?;
    if port == 0 {
        return Err("Port must be a number from 1 to 65535".to_string());
    }
    Ok(())
}

fn valid_hostname(host: &str) -> bool {
    host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
                && label
                    .as_bytes()
                    .last()
                    .is_some_and(u8::is_ascii_alphanumeric)
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

fn hide_console(command: &mut Command) {
    #[cfg(target_os = "windows")]
    command.creation_flags(0x08000000);
}
