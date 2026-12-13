//! APK-only backups for installed packages.
//!
//! Android does not let a normal ADB client read another app's private data.
//! This module therefore preserves the installed APK set (including split APKs)
//! and deliberately does not claim to back up private app data.

use crate::core::save::BACKUP_DIR;
use crate::core::sync::Phone;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AppManifest {
    device_id: String,
    created_at: String,
    packages: Vec<AppBackupEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AppBackupEntry {
    package: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    version: String,
    is_system: bool,
    apks: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct AppBackupRequest {
    pub package: String,
    pub label: String,
    pub is_system: bool,
}

fn app_backup_root(phone: &Phone) -> PathBuf {
    // Colons in network ADB serials are illegal in Windows path components.
    let safe_id: String = phone
        .adb_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    BACKUP_DIR.join("app-apks").join(safe_id)
}

fn adb(phone: &Phone, args: &[&str]) -> Result<String, String> {
    let mut command = Command::new(crate::core::sync::adb_program());
    command.arg("-s").arg(&phone.adb_id).args(args);
    #[cfg(target_os = "windows")]
    command.creation_flags(0x08000000);
    let output = crate::core::process::output(&mut command)
        .map_err(|e| format!("Could not run adb: {e}"))?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if message.is_empty() {
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        } else {
            message
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn install_existing(phone: &Phone, user_id: u16, package: &str) -> bool {
    let user = user_id.to_string();
    adb(
        phone,
        &[
            "shell",
            "cmd",
            "package",
            "install-existing",
            "--user",
            &user,
            package,
        ],
    )
    .or_else(|_| {
        adb(
            phone,
            &["shell", "pm", "install-existing", "--user", &user, package],
        )
    })
    .is_ok()
}

/// Pull every installed package's base and split APKs for the selected Android user.
pub async fn backup_installed_apks(phone: Phone, user_id: u16) -> Result<String, String> {
    let package_output = adb(
        &phone,
        &[
            "shell",
            "pm",
            "list",
            "packages",
            "--user",
            &user_id.to_string(),
        ],
    )?;
    let packages: Vec<String> = package_output
        .lines()
        .filter_map(|line| line.strip_prefix("package:"))
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect();
    let system_output = adb(
        &phone,
        &[
            "shell",
            "pm",
            "list",
            "packages",
            "-s",
            "--user",
            &user_id.to_string(),
        ],
    )?;
    let system_packages: std::collections::HashSet<String> = system_output
        .lines()
        .filter_map(|line| line.strip_prefix("package:"))
        .map(str::trim)
        .map(str::to_string)
        .collect();
    if packages.is_empty() {
        return Err("No installed packages were returned by the device".to_string());
    }

    let root = app_backup_root(&phone);
    fs::create_dir_all(&root).map_err(|e| format!("Could not create backup folder: {e}"))?;
    let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string();
    let backup_dir = root.join(&stamp);
    fs::create_dir_all(&backup_dir).map_err(|e| format!("Could not create backup folder: {e}"))?;

    let mut entries = Vec::new();
    let mut skipped = 0usize;
    for package in packages.iter() {
        let remote_paths = match adb(&phone, &["shell", "pm", "path", package]) {
            Ok(paths) => paths
                .lines()
                .filter_map(|line| line.strip_prefix("package:"))
                .map(str::trim)
                .filter(|path| !path.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>(),
            Err(_) => vec![],
        };
        if remote_paths.is_empty() {
            skipped += 1;
            continue;
        }

        let package_dir = backup_dir.join(package);
        fs::create_dir_all(&package_dir)
            .map_err(|e| format!("Could not create APK folder for {package}: {e}"))?;
        let mut local_apks = Vec::new();
        let mut package_failed = false;
        for (index, remote_path) in remote_paths.iter().enumerate() {
            let file_name = if index == 0 {
                "base.apk".to_string()
            } else {
                format!("split-{index}.apk")
            };
            let local_path = package_dir.join(&file_name);
            let mut pull = Command::new(crate::core::sync::adb_program());
            pull.arg("-s")
                .arg(&phone.adb_id)
                .arg("pull")
                .arg(remote_path)
                .arg(&local_path);
            #[cfg(target_os = "windows")]
            pull.creation_flags(0x08000000);
            match crate::core::process::output(&mut pull) {
                Ok(output) if output.status.success() => {
                    // Store portable relative paths so a backup can move between OSes.
                    local_apks.push(format!("{package}/{file_name}"));
                }
                _ => {
                    package_failed = true;
                    break;
                }
            }
        }
        if package_failed {
            skipped += 1;
            let _ = fs::remove_dir_all(&package_dir);
        } else {
            entries.push(AppBackupEntry {
                package: package.clone(),
                label: package.clone(),
                version: "unknown".to_string(),
                is_system: system_packages.contains(package),
                apks: local_apks,
            });
        }
    }

    if entries.is_empty() {
        return Err(
            "No APKs could be backed up. Check the ADB connection and device permissions."
                .to_string(),
        );
    }
    let manifest = AppManifest {
        device_id: phone.adb_id,
        created_at: stamp,
        packages: entries,
    };
    let json = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;
    fs::write(backup_dir.join("manifest.json"), json)
        .map_err(|e| format!("Could not write APK backup manifest: {e}"))?;

    Ok(format!(
        "Saved {} app APK sets{} to {}. Private app data is not included.",
        manifest.packages.len(),
        if skipped > 0 {
            format!(" ({} skipped)", skipped)
        } else {
            String::new()
        },
        backup_dir.display()
    ))
}

/// Export only the checked apps to a user-selected folder. Each export is a
/// separate restoreable set; labels, versions, and split names remain readable.
pub async fn backup_selected_apks(
    phone: Phone,
    user_id: u16,
    selected: Vec<AppBackupRequest>,
    destination: PathBuf,
) -> Result<String, String> {
    if selected.is_empty() {
        return Err("Select at least one app for APK export.".to_string());
    }
    if destination.as_os_str().is_empty() {
        return Err("Choose a destination folder for the APK export.".to_string());
    }
    fs::create_dir_all(&destination)
        .map_err(|error| format!("Could not create export destination: {error}"))?;

    let created_at = chrono::Local::now()
        .format("%Y-%m-%d_%H-%M-%S_%3f")
        .to_string();
    let backup_dir = destination.join(format!("UAD-APK-Backup_{created_at}"));
    fs::create_dir_all(&backup_dir)
        .map_err(|error| format!("Could not create APK export folder: {error}"))?;

    let mut entries = Vec::new();
    let mut skipped = Vec::new();
    for app in selected {
        if crate::core::process::is_cancelled() {
            break;
        }
        let remote_paths = match adb(
            &phone,
            &[
                "shell",
                "pm",
                "path",
                "--user",
                &user_id.to_string(),
                &app.package,
            ],
        ) {
            Ok(paths) => paths
                .lines()
                .filter_map(|line| line.strip_prefix("package:"))
                .map(str::trim)
                .filter(|path| !path.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>(),
            Err(_) => Vec::new(),
        };
        if remote_paths.is_empty() {
            skipped.push(app.label);
            continue;
        }

        let version = app_version(&phone, &app.package).unwrap_or_else(|| "unknown".to_string());
        let label = safe_filename_component(&app.label);
        let package = safe_filename_component(&app.package);
        let version = safe_filename_component(&version);
        let prefix = safe_filename_component(&format!("{label}_v{version}_{package}"));
        let mut relative_apks = Vec::new();
        let mut failed = false;

        for (index, remote_path) in remote_paths.iter().enumerate() {
            let file_name = if remote_paths.len() == 1 {
                format!("{prefix}.apk")
            } else {
                let remote_name = Path::new(remote_path)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("base.apk");
                let exported_name = if index == 0 || remote_name.eq_ignore_ascii_case("base.apk") {
                    format!("{prefix}_base.apk")
                } else {
                    let split_name = remote_name
                        .strip_prefix("split_")
                        .or_else(|| remote_name.strip_prefix("split-"))
                        .unwrap_or(remote_name);
                    format!("{prefix}_split_{}", safe_filename_component(split_name))
                };
                exported_name
            };
            let local_path = if remote_paths.len() == 1 {
                backup_dir.join(&file_name)
            } else {
                backup_dir.join(&prefix).join(&file_name)
            };
            if let Some(parent) = local_path.parent() {
                if let Err(error) = fs::create_dir_all(parent) {
                    return Err(format!("Could not create APK export folder: {error}"));
                }
            }

            let mut pull = Command::new(crate::core::sync::adb_program());
            pull.arg("-s")
                .arg(&phone.adb_id)
                .arg("pull")
                .arg(remote_path)
                .arg(&local_path);
            #[cfg(target_os = "windows")]
            pull.creation_flags(0x08000000);
            if !crate::core::process::output(&mut pull)
                .map(|output| output.status.success())
                .unwrap_or(false)
            {
                failed = true;
                break;
            }
            let relative = local_path.strip_prefix(&backup_dir).unwrap_or(&local_path);
            relative_apks.push(relative.to_string_lossy().replace('\\', "/"));
        }

        if failed {
            skipped.push(app.label);
            let _ = if remote_paths.len() == 1 {
                fs::remove_file(backup_dir.join(format!("{prefix}.apk")))
            } else {
                fs::remove_dir_all(backup_dir.join(&prefix))
            };
            continue;
        }

        entries.push(AppBackupEntry {
            package: app.package,
            label: app.label,
            version,
            is_system: app.is_system,
            apks: relative_apks,
        });
    }

    if entries.is_empty() {
        let _ = fs::remove_dir_all(&backup_dir);
        return Err(
            "No selected apps could be exported. Check the ADB connection and device permissions."
                .to_string(),
        );
    }

    let manifest = AppManifest {
        device_id: phone.adb_id,
        created_at,
        packages: entries,
    };
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|error| error.to_string())?;
    fs::write(backup_dir.join("manifest.json"), manifest_bytes)
        .map_err(|error| format!("Could not save APK export manifest: {error}"))?;

    let skipped_message = if crate::core::process::is_cancelled() {
        "; cancelled, completed APK sets were kept".into()
    } else if skipped.is_empty() {
        String::new()
    } else {
        format!("; {} skipped", skipped.len())
    };
    Ok(format!(
        "Exported {} selected apps to {}{} (APK files only; private app data is not included).",
        manifest.packages.len(),
        backup_dir.display(),
        skipped_message
    ))
}

fn app_version(phone: &Phone, package: &str) -> Option<String> {
    let output = adb(phone, &["shell", "dumpsys", "package", package]).ok()?;
    output.lines().find_map(|line| {
        let (_, version) = line.trim().split_once("versionName=")?;
        let value = version
            .split_whitespace()
            .next()?
            .trim_matches(['\'', '"', ',']);
        (!value.is_empty() && value != "null").then(|| value.to_string())
    })
}

fn safe_filename_component(value: &str) -> String {
    let value = value.trim();
    let component: String = value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, ' ' | '.' | '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .collect();
    let component = component.trim_matches([' ', '.']);
    if component.is_empty() {
        "unknown".to_string()
    } else {
        component.to_string()
    }
}

fn latest_backup_dir(root: &Path) -> Result<PathBuf, String> {
    let mut dirs = fs::read_dir(root)
        .map_err(|e| format!("No APK backups found: {e}"))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && path.join("manifest.json").is_file())
        .collect::<Vec<_>>();
    dirs.sort();
    dirs.pop()
        .ok_or_else(|| "No APK backup is available for this device".to_string())
}

/// Reinstall app APK sets from the newest local backup for this device.
pub async fn restore_installed_apks(phone: Phone, user_id: u16) -> Result<String, String> {
    let backup_dir = latest_backup_dir(&app_backup_root(&phone))?;
    restore_from_backup_dir(phone, user_id, backup_dir, true)
}

/// Restore the newest exported set in a user-selected directory (or that
/// directory itself when it contains a manifest).
pub async fn restore_selected_apks(
    phone: Phone,
    user_id: u16,
    source_dir: PathBuf,
) -> Result<String, String> {
    let backup_dir = if source_dir.join("manifest.json").is_file() {
        source_dir
    } else {
        latest_backup_dir(&source_dir)?
    };
    restore_from_backup_dir(phone, user_id, backup_dir, false)
}

fn restore_from_backup_dir(
    phone: Phone,
    user_id: u16,
    backup_dir: PathBuf,
    require_same_device: bool,
) -> Result<String, String> {
    let manifest_text = fs::read_to_string(backup_dir.join("manifest.json"))
        .map_err(|e| format!("Could not read APK backup manifest: {e}"))?;
    let manifest: AppManifest = serde_json::from_str(&manifest_text)
        .map_err(|e| format!("Invalid APK backup manifest: {e}"))?;
    let canonical_root = fs::canonicalize(&backup_dir)
        .map_err(|e| format!("Could not resolve APK backup directory: {e}"))?;
    for entry in &manifest.packages {
        for relative in &entry.apks {
            let relative_path = Path::new(relative);
            if relative_path.is_absolute() {
                return Err("APK backup manifest contains an absolute path".to_string());
            }
            let resolved = fs::canonicalize(canonical_root.join(relative_path))
                .map_err(|e| format!("APK backup manifest references a missing file: {e}"))?;
            if !resolved.starts_with(&canonical_root) || !resolved.is_file() {
                return Err(
                    "APK backup manifest references a file outside the selected backup folder"
                        .to_string(),
                );
            }
        }
    }
    if require_same_device && manifest.device_id != phone.adb_id {
        return Err("This APK backup was created for a different device".to_string());
    }
    let backup_stamp = manifest.created_at.clone();
    let mut restored = 0usize;
    let mut failed = Vec::new();
    for entry in manifest.packages {
        // On the original device, system apps uninstalled only for this user are
        // restored through package manager metadata, not by installing their APK.
        if entry.is_system {
            if install_existing(&phone, user_id, &entry.package) {
                restored += 1;
                continue;
            }
        }
        let paths = entry
            .apks
            .iter()
            .map(|relative| backup_dir.join(relative))
            .collect::<Vec<_>>();
        if paths.is_empty() || paths.iter().any(|path| !path.is_file()) {
            failed.push(entry.package);
            continue;
        }
        let mut command = Command::new(crate::core::sync::adb_program());
        command.arg("-s").arg(&phone.adb_id);
        if paths.len() > 1 {
            command.arg("install-multiple");
        } else {
            command.arg("install");
        }
        command.arg("-r").arg("-t");
        for path in paths {
            command.arg(path);
        }
        #[cfg(target_os = "windows")]
        command.creation_flags(0x08000000);
        match crate::core::process::output(&mut command) {
            Ok(output) if output.status.success() => {
                if user_id != 0 && !install_existing(&phone, user_id, &entry.package) {
                    failed.push(entry.package);
                } else {
                    restored += 1;
                }
            }
            _ => failed.push(entry.package),
        }
    }
    if restored == 0 {
        return Err(
            "No apps were restored. Some system packages cannot be reinstalled as ordinary APKs."
                .to_string(),
        );
    }
    Ok(format!(
        "Restored {restored} apps from backup {backup_stamp} at {}{}.",
        backup_dir.display(),
        if failed.is_empty() {
            String::new()
        } else {
            format!("; {} failed", failed.len())
        }
    ))
}

pub fn app_backup_directory(phone: &Phone) -> PathBuf {
    app_backup_root(phone)
}
