//! APK discovery, manifest inspection, and safe ADB installation.
//!
//! APK metadata is parsed locally from Android's binary manifest. This keeps the
//! installer independent of `aapt`, Android Studio, and external API services.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use zip::ZipArchive;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

const MAX_ICON_BYTES: u64 = 8 * 1024 * 1024;

/// One app install candidate. Split APKs are stored together in `apk_paths`.
#[derive(Debug, Clone, serde::Serialize)]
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
#[derive(Debug, Clone, Copy, serde::Deserialize)]
pub struct InstallOptions {
    /// Ask Package Manager to grant runtime permissions declared by the app.
    pub grant_permissions: bool,
    /// Skip installation when the same or a newer version is already installed.
    pub skip_if_installed_same_or_newer: bool,
}

impl Default for InstallOptions {
    fn default() -> Self {
        Self {
            grant_permissions: false,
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

    let mut scanned = Vec::new();
    for path in files {
        if crate::core::process::is_cancelled() {
            return Err("APK scan cancelled.".into());
        }
        let metadata = fs::metadata(&path)
            .map_err(|error| format!("Could not inspect {}: {error}", path.display()))?;
        if !metadata.is_file() {
            continue;
        }
        let manifest = inspect_manifest(&path).unwrap_or_else(|error| {
            warn!("Could not parse APK manifest {}: {error}", path.display());
            fallback_manifest(&path)
        });

        scanned.push(ScannedApk {
            path,
            manifest,
            size_bytes: metadata.len(),
        });
    }

    let split_sets = scanned
        .iter()
        .filter(|apk| apk.manifest.is_split && !apk.manifest.package_id.is_empty())
        .map(|apk| {
            (
                apk.path.parent().map(Path::to_path_buf),
                apk.manifest.package_id.clone(),
                apk.manifest.version_code.clone(),
            )
        })
        .collect::<std::collections::HashSet<_>>();
    let mut groups: BTreeMap<String, Vec<ScannedApk>> = BTreeMap::new();
    for apk in scanned {
        let key = if split_sets.contains(&(
            apk.path.parent().map(Path::to_path_buf),
            apk.manifest.package_id.clone(),
            apk.manifest.version_code.clone(),
        )) {
            format!(
                "split:{:?}:{}:{}",
                apk.path.parent(),
                apk.manifest.package_id,
                apk.manifest.version_code
            )
        } else {
            group_key(&apk.path, &apk.manifest)
        };
        groups.entry(key).or_default().push(apk);
    }
    let mut previews = Vec::with_capacity(groups.len());
    for (_, mut group) in groups {
        if crate::core::process::is_cancelled() {
            return Err("APK scan cancelled.".into());
        }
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
        let mut apk_paths = vec![primary.path.clone()];
        apk_paths.extend(
            group
                .iter()
                .enumerate()
                .filter(|(index, _)| *index != primary_index)
                .map(|(_, apk)| apk.path.clone()),
        );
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
pub fn install_apk_preview_with_options(
    serial: &str,
    preview: &ApkPreview,
    user_id: u16,
    options: InstallOptions,
    versions: &mut HashMap<String, u64>,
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

    let base = inspect_manifest(&preview.primary_path)?;
    if base.is_split {
        return Err(format!("{} is missing its base APK", preview.label));
    }
    for path in preview
        .apk_paths
        .iter()
        .filter(|path| **path != preview.primary_path)
    {
        let split = inspect_manifest(path)?;
        if !split.is_split
            || split.package_id != base.package_id
            || (!split.version_code.is_empty()
                && !base.version_code.is_empty()
                && split.version_code != base.version_code)
        {
            return Err(format!("Mismatched split APK: {}", path.display()));
        }
    }
    let target =
        parse_version_code(&base.version_code).ok_or("The APK version code is missing.")?;
    let installed = versions.get(&base.package_id).copied();
    if let Some(installed) = installed {
        if installed > target || (installed == target && options.skip_if_installed_same_or_newer) {
            return Ok(format!(
                "Skipped {} (installed version {}, backup version {})",
                preview.label, installed, target
            ));
        }
    }
    let mut command = adb_command(serial);
    if preview.is_split_bundle() {
        command.arg("install-multiple");
    } else {
        command.arg("install");
    }
    command.arg("-r").arg("--user").arg(user_id.to_string());
    if options.grant_permissions {
        command.arg("-g");
    }
    command.args(&preview.apk_paths);
    let output = crate::core::process::output(&mut command)
        .map_err(|error| format!("Could not run adb install: {error}"))?;
    check_output(output, "install")?;
    versions.insert(base.package_id, target);

    Ok(match installed {
        Some(previous) if target > previous => {
            format!("Updated {} from {} to {}", preview.label, previous, target)
        }
        Some(_) => format!("Reinstalled {} at version {}", preview.label, target),
        None => format!("Installed {} at version {}", preview.label, target),
    })
}

/// Read all version codes in one ADB round trip for the Android user.
pub fn installed_versions(serial: &str, user_id: u16) -> Result<HashMap<String, u64>, String> {
    validate_serial(serial)?;
    let mut command = adb_command(serial);
    command.args([
        "shell",
        "pm",
        "list",
        "packages",
        "--show-versioncode",
        "--user",
        &user_id.to_string(),
    ]);
    let output = crate::core::process::output(&mut command)
        .map_err(|error| format!("Could not read installed app versions: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    check_output(output, "query installed app versions")?;
    let mut versions = HashMap::new();
    for line in stdout.lines() {
        let Some((package, version)) = line
            .trim()
            .strip_prefix("package:")
            .and_then(|line| line.split_once(" versionCode:"))
        else {
            continue;
        };
        let version = version
            .split_whitespace()
            .next()
            .and_then(parse_version_code);
        if let Some(version) = version {
            versions.insert(package.trim().into(), version);
        }
    }
    if versions.is_empty() && !stdout.trim().is_empty() {
        return Err("Android did not return installed versions. Check platform-tools and the selected user.".into());
    }
    Ok(versions)
}
fn parse_version_code(value: &str) -> Option<u64> {
    value.trim().parse().ok()
}

fn inspect_manifest(path: &Path) -> Result<ApkManifest, String> {
    const MAX_MANIFEST: u64 = 4 * 1024 * 1024;
    let file = File::open(path).map_err(|err| err.to_string())?;
    let mut archive = ZipArchive::new(file).map_err(|err| err.to_string())?;
    let manifest = archive
        .by_name("AndroidManifest.xml")
        .map_err(|err| err.to_string())?;
    let mut bytes = Vec::new();
    manifest
        .take(MAX_MANIFEST + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| err.to_string())?;
    if bytes.len() as u64 > MAX_MANIFEST {
        return Err("AndroidManifest.xml is too large".into());
    }
    parse_manifest(&bytes)
        .ok_or_else(|| format!("Could not read Android manifest in {}", path.display()))
}

fn word(data: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        data.get(offset..offset.checked_add(2)?)?.try_into().ok()?,
    ))
}

fn dword(data: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        data.get(offset..offset.checked_add(4)?)?.try_into().ok()?,
    ))
}

fn utf8_length(bytes: &[u8]) -> Option<(usize, &[u8])> {
    let (&first, next) = bytes.split_first()?;
    if first & 0x80 == 0 {
        return Some((usize::from(first), next));
    }
    let (&second, rest) = next.split_first()?;
    Some((((first & 0x7f) as usize) << 8 | second as usize, rest))
}

fn pool_string(pool: &[u8], index: u32) -> Option<String> {
    if index >= dword(pool, 8)? {
        return None;
    }
    let offsets = word(pool, 2)? as usize;
    let position = offsets.checked_add((index as usize).checked_mul(4)?)?;
    let start = (dword(pool, 20)? as usize).checked_add(dword(pool, position)? as usize)?;
    let entry = pool.get(start..)?;
    if dword(pool, 16)? & 0x100 != 0 {
        let (_, encoded) = utf8_length(entry)?;
        let (length, encoded) = utf8_length(encoded)?;
        return Some(std::str::from_utf8(encoded.get(..length)?).ok()?.to_owned());
    }
    let first = word(entry, 0)? as usize;
    let (length, offset): (usize, usize) = if first & 0x8000 != 0 {
        (((first & 0x7fff) << 16) | word(entry, 2)? as usize, 4)
    } else {
        (first, 2)
    };
    let end = offset.checked_add(length.checked_mul(2)?)?;
    let units = entry
        .get(offset..end)?
        .chunks_exact(2)
        .map(|unit| u16::from_le_bytes([unit[0], unit[1]]))
        .collect::<Vec<_>>();
    String::from_utf16(&units).ok()
}

fn parse_manifest(data: &[u8]) -> Option<ApkManifest> {
    if word(data, 0)? != 3 {
        return None;
    }
    let size = dword(data, 4)? as usize;
    let data = data.get(..size)?;
    let mut offset = word(data, 2)? as usize;
    if offset < 8 {
        return None;
    }
    let mut pool = None;
    let mut metadata = ApkManifest::default();
    let (mut version, mut major) = (None, 0u64);

    while offset < size {
        let kind = word(data, offset)?;
        let header = word(data, offset + 2)? as usize;
        let length = dword(data, offset + 4)? as usize;
        if header < 8 || length < header {
            return None;
        }
        let end = offset.checked_add(length)?;
        let chunk = data.get(offset..end)?;
        offset = end;
        if kind == 1 {
            pool = Some(chunk);
        } else if kind == 0x0102 {
            let pool = pool?;
            let tag = pool_string(pool, dword(chunk, header + 4)?)?;
            if !matches!(
                tag.as_str(),
                "manifest"
                    | "application"
                    | "uses-sdk"
                    | "uses-permission"
                    | "uses-permission-sdk-23"
            ) {
                continue;
            }
            let start = header.checked_add(word(chunk, header + 8)? as usize)?;
            let stride = word(chunk, header + 10)? as usize;
            if stride < 20 {
                return None;
            }
            let count = word(chunk, header + 12)? as usize;
            for index in 0..count {
                let start = start.checked_add(index.checked_mul(stride)?)?;
                let attr = chunk.get(start..start.checked_add(20)?)?;
                let name = pool_string(pool, dword(attr, 4)?)?;
                let value_type = *attr.get(15)?;
                let value_data = dword(attr, 16)?;
                let value = pool_string(pool, dword(attr, 8)?)
                    .or_else(|| match value_type {
                        3 => pool_string(pool, value_data),
                        0x10 | 0x11 => Some(value_data.to_string()),
                        _ => None,
                    })
                    .unwrap_or_default();
                match (tag.as_str(), name.as_str()) {
                    ("manifest", "package") => metadata.package_id = value,
                    ("manifest", "split") => metadata.is_split = !value.is_empty(),
                    ("manifest", "versionName") => metadata.version_name = value,
                    ("manifest", "versionCode") => version = value.parse::<u32>().ok(),
                    ("manifest", "versionCodeMajor") => major = value.parse().unwrap_or(0),
                    ("application", "label") => metadata.label = value,
                    ("uses-sdk", "minSdkVersion") => metadata.min_sdk = value,
                    ("uses-sdk", "targetSdkVersion") => metadata.target_sdk = value,
                    ("uses-permission" | "uses-permission-sdk-23", "name") if !value.is_empty() => {
                        metadata.permissions.push(value)
                    }
                    _ => {}
                }
            }
        }
    }
    if let Some(version) = version {
        metadata.version_code = ((major << 32) | u64::from(version)).to_string();
    }
    is_valid_package_name(&metadata.package_id).then_some(metadata)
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
        return format!("named-bundle:{:?}:{prefix}", path.parent());
    }
    if let Some((prefix, _)) = lower.split_once("_split_") {
        return format!("named-bundle:{:?}:{prefix}", path.parent());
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
    let mut command = Command::new(crate::core::sync::adb_program());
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
