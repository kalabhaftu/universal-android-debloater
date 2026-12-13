use crate::core::package::PackageRow;
use crate::core::sync::adb_shell_command;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

/// Write the selected Android user's installed packages as a UTF-8 CSV file.
/// Version names come from one bulk package-manager dump, with version codes as fallback.
pub fn export_installed_app_list(
    path: &Path,
    user_id: u16,
    packages: &[PackageRow],
) -> Result<usize, String> {
    let listing = adb_shell_command(
        true,
        &format!("pm list packages --show-versioncode --user {user_id}"),
    )?;
    let (installed, version_codes) = parse_package_list(&listing);
    if installed.is_empty() && !listing.trim().is_empty() {
        return Err("Could not read installed packages from the device".into());
    }

    let version_names = adb_shell_command(true, "dumpsys package")
        .map(|output| parse_version_names(&output))
        .unwrap_or_default();

    let mut csv = String::from("app_name,package,version\r\n");
    let mut count = 0;
    for app in packages.iter().filter(|app| installed.contains(&app.name)) {
        let version = version_names
            .get(&app.name)
            .filter(|version| !version.is_empty() && version.as_str() != "null")
            .cloned()
            .or_else(|| {
                version_codes
                    .get(&app.name)
                    .map(|code| format!("versionCode {code}"))
            })
            .unwrap_or_else(|| "Unavailable".to_string());
        csv.push_str(&csv_field(&app.display_name));
        csv.push(',');
        csv.push_str(&csv_field(&app.name));
        csv.push(',');
        csv.push_str(&csv_field(&version));
        csv.push_str("\r\n");
        count += 1;
    }

    fs::write(path, csv).map_err(|error| format!("Could not save app list: {error}"))?;
    Ok(count)
}

fn parse_package_list(output: &str) -> (HashSet<String>, HashMap<String, String>) {
    let mut installed = HashSet::new();
    let mut versions = HashMap::new();
    for line in output.lines() {
        let Some(line) = line.trim().strip_prefix("package:") else {
            continue;
        };
        let mut fields = line.split_whitespace();
        let Some(package) = fields.next() else {
            continue;
        };
        installed.insert(package.to_string());
        if let Some(version) = fields.find_map(|field| field.strip_prefix("versionCode:")) {
            versions.insert(package.to_string(), version.to_string());
        }
    }
    (installed, versions)
}

fn parse_version_names(output: &str) -> HashMap<String, String> {
    let mut versions = HashMap::new();
    let mut current_package = None;
    for line in output.lines() {
        let line = line.trim();
        if line.starts_with("Hidden system packages:") {
            break;
        }
        if let Some(package) = line
            .strip_prefix("Package [")
            .and_then(|line| line.split(']').next())
        {
            current_package = Some(package.to_string());
            continue;
        }
        if let Some(version) = line.strip_prefix("versionName=") {
            if let Some(package) = current_package.as_ref() {
                versions.insert(package.clone(), version.trim().to_string());
            }
        }
    }
    versions
}

fn csv_field(value: &str) -> String {
    if value.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}
