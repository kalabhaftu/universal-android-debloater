//! APK discovery, manifest inspection, and safe ADB installation.
//!
//! APK metadata is parsed locally from Android's binary manifest. This keeps the
//! installer independent of `aapt`, Android Studio, and external API services.

use rusty_axml::{
    find_node_by_name, find_nodes_by_type, get_requested_permissions, parse_from_apk,
};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use zip::ZipArchive;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

const MAX_ICON_BYTES: u64 = 8 * 1024 * 1024;

/// One app install candidate. Split APKs are stored together in `apk_paths`.
#[derive(Debug, Clone)]
pub struct ApkPreview {
    pub primary_path: PathBuf,
    pub apk_paths: Vec<PathBuf>,
    pub file_name: String,
    pub package_id: String,
    pub label: String,
    pub version_name: String,
    pub version_code: String,
    pub min_sdk: String,
    pub target_sdk: String,
    pub permissions: Vec<String>,
    pub size_bytes: u64,
    pub icon_path: Option<PathBuf>,
    pub selected: bool,
}

impl ApkPreview {
    pub fn is_split_bundle(&self) -> bool {
        self.apk_paths.len() > 1
    }

    pub fn file_size(&self) -> String {
        format_byte_count(self.size_bytes)
    }
}

/// Options applied to each APK installation.
#[derive(Debug, Clone, Copy)]
pub struct InstallOptions {
    /// Ask Package Manager to grant runtime permissions declared by the app.
    pub grant_permissions: bool,
    /// Allow installing an APK whose version is older than the installed one.
    pub allow_downgrade: bool,
    /// Skip installation when the same or a newer version is already installed.
    pub skip_if_installed_same_or_newer: bool,
}

impl Default for InstallOptions {
    fn default() -> Self {
        Self {
            grant_permissions: false,
            allow_downgrade: false,
            skip_if_installed_same_or_newer: true,
        }
    }
}

#[derive(Debug, Default)]
struct ApkManifest {
    package_id: String,
    label: String,
    version_name: String,
    version_code: String,
    min_sdk: String,
    target_sdk: String,
    permissions: Vec<String>,
    is_split: bool,
}

#[derive(Debug)]
struct ScannedApk {
    path: PathBuf,
    manifest: ApkManifest,
    size_bytes: u64,
}

/// Scan APK files and directories, grouping conventional split APK names.
///
/// Recognized split naming patterns include `name_base.apk` with matching
/// `name_split_*.apk`, and an extracted `base.apk` with sibling `split_*.apk`
/// files. Other APKs remain individual install candidates.
pub fn scan_apk_paths(paths: &[PathBuf]) -> Result<Vec<ApkPreview>, String> {
    let files = collect_apk_files(paths)?;
    if files.is_empty() {
        return Err("No APK files were found in the selected paths.".to_string());
    }

    let mut groups: BTreeMap<String, Vec<ScannedApk>> = BTreeMap::new();
    for path in files {
        let metadata = fs::metadata(&path)
            .map_err(|error| format!("Could not inspect {}: {error}", path.display()))?;
        if !metadata.is_file() {
            continue;
        }
        let manifest = inspect_manifest(&path).unwrap_or_else(|error| {
            warn!("Could not parse APK manifest {}: {error}", path.display());
            fallback_manifest(&path)
        });
        let key = group_key(&path, &manifest);
        groups.entry(key).or_default().push(ScannedApk {
            path,
            manifest,
            size_bytes: metadata.len(),
        });
    }

    let mut previews = Vec::with_capacity(groups.len());
    for (_, mut group) in groups {
        group.sort_by(|a, b| a.path.cmp(&b.path));
        let primary_index = group
            .iter()
            .position(|apk| !apk.manifest.is_split)
            .or_else(|| {
                group.iter().position(|apk| {
                    let file = apk
                        .path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or_default()
                        .to_ascii_lowercase();
                    file == "base.apk" || file.ends_with("_base.apk")
                })
            })
            .unwrap_or(0);
        let primary = &group[primary_index];
        let package_id = if primary.manifest.package_id.is_empty() {
            package_fallback_from_path(&primary.path)
        } else {
            primary.manifest.package_id.clone()
        };
        let label = if primary.manifest.label.is_empty() {
            package_id.clone()
        } else {
            primary.manifest.label.clone()
        };
        let total_size = group.iter().map(|apk| apk.size_bytes).sum();
        let apk_paths = group.iter().map(|apk| apk.path.clone()).collect::<Vec<_>>();
        let icon_path = extract_preview_icon(&primary.path, &package_id)
            .ok()
            .flatten();

        previews.push(ApkPreview {
            primary_path: primary.path.clone(),
            apk_paths,
            file_name: primary
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("app.apk")
                .to_string(),
            package_id,
            label,
            version_name: primary.manifest.version_name.clone(),
            version_code: primary.manifest.version_code.clone(),
            min_sdk: primary.manifest.min_sdk.clone(),
            target_sdk: primary.manifest.target_sdk.clone(),
            permissions: primary.manifest.permissions.clone(),
            size_bytes: total_size,
            icon_path,
            selected: true,
        });
    }
    previews.sort_by(|a, b| {
        a.label
            .to_lowercase()
            .cmp(&b.label.to_lowercase())
            .then_with(|| a.package_id.cmp(&b.package_id))
    });
    Ok(previews)
}

/// Install one APK or one complete split APK set using argument-safe ADB calls.
pub fn install_apk_preview(
    serial: &str,
    preview: &ApkPreview,
    user_id: u16,
) -> Result<String, String> {
    install_apk_preview_with_options(serial, preview, user_id, InstallOptions::default())
}

/// Install one APK set with explicit permission, downgrade, and version-skip options.
pub fn install_apk_preview_with_options(
    serial: &str,
    preview: &ApkPreview,
    user_id: u16,
    options: InstallOptions,
) -> Result<String, String> {
    validate_serial(serial)?;
    if preview.apk_paths.is_empty() {
        return Err("The selected APK set has no files.".to_string());
    }
    if preview.apk_paths.iter().any(|path| !path.is_file()) {
        return Err(format!(
            "One or more APK files for {} no longer exist.",
            preview.label
        ));
    }

    if options.skip_if_installed_same_or_newer {
        if let (Some(target), Some(installed)) = (
            parse_version_code(&preview.version_code),
            installed_version_code(serial, &preview.package_id)?,
        ) {
            let should_skip =
                installed >= target && !(options.allow_downgrade && installed > target);
            if should_skip {
                return Ok(format!(
                    "Skipped {} ({}): installed version {installed} is the same or newer than {target}",
                    preview.label, preview.package_id
                ));
            }
        }
    }

    let mut command = adb_command(serial);
    if preview.is_split_bundle() {
        command.arg("install-multiple");
    } else {
        command.arg("install");
    }
    command.arg("-r");
    if options.grant_permissions {
        command.arg("-g");
    }
    if options.allow_downgrade {
        command.arg("-d");
    }
    command.args(&preview.apk_paths);
    let output = command
        .output()
        .map_err(|error| format!("Could not run adb install: {error}"))?;
    check_output(output, "install")?;

    // `adb install --user` is not accepted consistently across platform-tools.
    // Install the package once, then enable it for a secondary user explicitly.
    if user_id != 0 && is_valid_package_name(&preview.package_id) {
        let action = format!(
            "cmd package install-existing --user {user_id} {}",
            preview.package_id
        );
        let output = adb_command(serial)
            .args(["shell", action.as_str()])
            .output()
            .map_err(|error| format!("Could not enable app for user {user_id}: {error}"))?;
        check_output(output, "enable for user")?;
    }

    Ok(format!(
        "Installed {} ({})",
        preview.label, preview.package_id
    ))
}

/// Install every selected candidate in order and return a result per app.
pub fn install_selected_apks(
    serial: &str,
    previews: &[ApkPreview],
    user_id: u16,
) -> Vec<Result<String, String>> {
    install_selected_apks_with_options(serial, previews, user_id, InstallOptions::default())
}

/// Install selected APK candidates with the same options applied to each candidate.
pub fn install_selected_apks_with_options(
    serial: &str,
    previews: &[ApkPreview],
    user_id: u16,
    options: InstallOptions,
) -> Vec<Result<String, String>> {
    previews
        .iter()
        .filter(|preview| preview.selected)
        .map(|preview| install_apk_preview_with_options(serial, preview, user_id, options))
        .collect()
}

fn installed_version_code(serial: &str, package_id: &str) -> Result<Option<u64>, String> {
    if !is_valid_package_name(package_id) {
        return Ok(None);
    }
    let output = adb_command(serial)
        .args(["shell", "dumpsys", "package", package_id])
        .output()
        .map_err(|error| format!("Could not query installed package version: {error}"))?;
    if !output.status.success() {
        // Version inspection is best-effort. Let Package Manager report the
        // definitive install error if dumpsys is unavailable on this device.
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(parse_dumpsys_version_code(&text))
}

fn parse_dumpsys_version_code(text: &str) -> Option<u64> {
    for key in ["longVersionCode=", "versionCode="] {
        for tail in text.split(key).skip(1) {
            let digits = tail
                .trim_start()
                .chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>();
            if let Ok(code) = digits.parse() {
                return Some(code);
            }
        }
    }
    None
}

fn parse_version_code(value: &str) -> Option<u64> {
    value.trim().parse().ok()
}

fn inspect_manifest(path: &Path) -> Result<ApkManifest, String> {
    let axml = parse_from_apk(path).map_err(|error| error.to_string())?;
    let manifest = find_node_by_name(&axml, "manifest")
        .or_else(|| find_nodes_by_type(&axml, "manifest").into_iter().next())
        .ok_or_else(|| "AndroidManifest.xml has no manifest element".to_string())?;
    let manifest = manifest.borrow();

    let package_id = manifest.get_attr("package").unwrap_or_default().to_string();
    let label = find_nodes_by_type(&axml, "application")
        .first()
        .and_then(|node| node.borrow().get_attr("android:label").map(str::to_owned))
        .filter(|value| !value.starts_with('@'))
        .unwrap_or_default()
        .to_string();
    let version_name = manifest
        .get_attr("android:versionName")
        .filter(|value| !value.starts_with('@'))
        .unwrap_or_default()
        .to_string();
    let version_code = manifest
        .get_attr("android:versionCode")
        .unwrap_or_default()
        .to_string();
    let sdk_node = find_nodes_by_type(&axml, "uses-sdk").into_iter().next();
    let min_sdk = sdk_node
        .as_ref()
        .and_then(|node| {
            node.borrow()
                .get_attr("android:minSdkVersion")
                .map(str::to_owned)
        })
        .unwrap_or_default()
        .to_string();
    let target_sdk = sdk_node
        .as_ref()
        .and_then(|node| {
            node.borrow()
                .get_attr("android:targetSdkVersion")
                .map(str::to_owned)
        })
        .unwrap_or_default()
        .to_string();
    let is_split = manifest
        .get_attr("split")
        .map(|value| !value.is_empty())
        .unwrap_or(false);
    drop(manifest);

    let permissions = get_requested_permissions(&axml);
    Ok(ApkManifest {
        package_id,
        label,
        version_name,
        version_code,
        min_sdk,
        target_sdk,
        permissions,
        is_split,
    })
}

fn fallback_manifest(path: &Path) -> ApkManifest {
    let package = package_fallback_from_path(path);
    ApkManifest {
        package_id: package.clone(),
        label: package,
        ..ApkManifest::default()
    }
}

fn collect_apk_files(paths: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    let mut pending = paths.to_vec();
    while let Some(path) = pending.pop() {
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| format!("Could not access {}: {error}", path.display()))?;
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            let entries = fs::read_dir(&path)
                .map_err(|error| format!("Could not scan {}: {error}", path.display()))?;
            for entry in entries {
                let entry = entry.map_err(|error| error.to_string())?;
                let child = entry.path();
                if child
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .map(|extension| extension.eq_ignore_ascii_case("apk"))
                    .unwrap_or(false)
                {
                    files.push(child);
                } else if entry
                    .file_type()
                    .map_err(|error| error.to_string())?
                    .is_dir()
                {
                    pending.push(child);
                }
            }
        } else if metadata.is_file()
            && path
                .extension()
                .and_then(|extension| extension.to_str())
                .map(|extension| extension.eq_ignore_ascii_case("apk"))
                .unwrap_or(false)
        {
            files.push(path);
        }
    }
    files.sort();
    files.dedup();
    Ok(files)
}

fn group_key(path: &Path, manifest: &ApkManifest) -> String {
    let file = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let lower = file.to_ascii_lowercase();
    if lower == "base.apk" || lower.starts_with("split_") {
        return format!(
            "directory-bundle:{}",
            path.parent().unwrap_or(path).display()
        );
    }
    if let Some(prefix) = lower.strip_suffix("_base.apk") {
        return format!("named-bundle:{prefix}");
    }
    if let Some((prefix, _)) = lower.split_once("_split_") {
        return format!("named-bundle:{prefix}");
    }
    if !manifest.package_id.is_empty() && manifest.is_split {
        return format!(
            "manifest-bundle:{}:{}",
            path.parent().unwrap_or(path).display(),
            manifest.package_id
        );
    }
    format!("single:{}", path.display())
}

fn package_fallback_from_path(path: &Path) -> String {
    let file = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("unknown.package");
    let name = file
        .strip_suffix("_base")
        .or_else(|| file.split_once("_split_").map(|(prefix, _)| prefix))
        .unwrap_or(file);
    if is_valid_package_name(name) {
        name.to_string()
    } else {
        "unknown.package".to_string()
    }
}

fn extract_preview_icon(apk_path: &Path, package_id: &str) -> Result<Option<PathBuf>, String> {
    let archive_file = File::open(apk_path)
        .map_err(|error| format!("Could not open APK {}: {error}", apk_path.display()))?;
    let mut archive = ZipArchive::new(archive_file).map_err(|error| error.to_string())?;
    let mut candidates = Vec::new();
    for index in 0..archive.len() {
        let file = archive.by_index(index).map_err(|error| error.to_string())?;
        let name = file.name().to_ascii_lowercase();
        if file.is_dir()
            || file.size() == 0
            || file.size() > MAX_ICON_BYTES
            || !(name.ends_with(".png") || name.ends_with(".jpg") || name.ends_with(".jpeg"))
            || !(name.starts_with("res/mipmap") || name.starts_with("res/drawable"))
        {
            continue;
        }
        candidates.push((icon_rank(&name), index, file.size()));
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.2.cmp(&a.2)));
    let Some((_, index, _)) = candidates.first().copied() else {
        return Ok(None);
    };

    let icon_dir = crate::CACHE_DIR.join("apk-previews");
    fs::create_dir_all(&icon_dir)
        .map_err(|error| format!("Could not create APK preview cache: {error}"))?;
    let safe_name = sanitize_component(package_id);
    let output_path = icon_dir.join(format!("{safe_name}.png"));
    if output_path.is_file() {
        return Ok(Some(output_path));
    }

    let mut icon_file = archive.by_index(index).map_err(|error| error.to_string())?;
    let extension = Path::new(icon_file.name())
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("png")
        .to_ascii_lowercase();
    let output_path = icon_dir.join(format!("{safe_name}.{extension}"));
    let mut bytes = Vec::with_capacity(icon_file.size() as usize);
    icon_file
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Could not read APK icon: {error}"))?;
    let mut output =
        File::create(&output_path).map_err(|error| format!("Could not cache APK icon: {error}"))?;
    output
        .write_all(&bytes)
        .map_err(|error| format!("Could not cache APK icon: {error}"))?;
    Ok(Some(output_path))
}

fn icon_rank(path: &str) -> u8 {
    let density = if path.contains("xxxhdpi") {
        5
    } else if path.contains("xxhdpi") {
        4
    } else if path.contains("xhdpi") {
        3
    } else if path.contains("hdpi") {
        2
    } else {
        1
    };
    if path.starts_with("res/mipmap") {
        density + 10
    } else {
        density
    }
}

fn sanitize_component(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn format_byte_count(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn validate_serial(serial: &str) -> Result<(), String> {
    if serial.is_empty()
        || serial
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        Err("Select a valid ADB device before installing APKs.".to_string())
    } else {
        Ok(())
    }
}

fn is_valid_package_name(package: &str) -> bool {
    !package.is_empty()
        && package.split('.').all(|part| {
            !part.is_empty()
                && part.chars().enumerate().all(|(index, character)| {
                    if index == 0 {
                        character.is_ascii_alphabetic() || character == '_'
                    } else {
                        character.is_ascii_alphanumeric() || character == '_'
                    }
                })
        })
}

fn adb_command(serial: &str) -> Command {
    let mut command = Command::new("adb");
    command.args(["-s", serial]);
    #[cfg(target_os = "windows")]
    command.creation_flags(0x08000000);
    command
}

fn check_output(output: Output, action: &str) -> Result<(), String> {
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Err(if !stderr.is_empty() {
        format!("ADB {action} failed: {stderr}")
    } else if !stdout.is_empty() {
        format!("ADB {action} failed: {stdout}")
    } else {
        format!(
            "ADB {action} failed with exit code {:?}",
            output.status.code()
        )
    })
}
