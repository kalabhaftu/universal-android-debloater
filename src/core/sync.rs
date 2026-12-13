use crate::core::package::PackageRow;
use crate::core::uad_lists::PackageState;
use crate::CACHE_DIR;
use regex::Regex;
use serde::{Deserialize, Serialize};
use static_init::dynamic;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, SystemTime};

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Phone {
    pub model: String,
    pub android_sdk: u8,
    pub user_list: Vec<User>,
    pub adb_id: String,
}

impl Default for Phone {
    fn default() -> Self {
        Self {
            model: "fetching devices...".to_string(),
            android_sdk: 0,
            user_list: vec![],
            adb_id: String::new(),
        }
    }
}

impl std::fmt::Display for Phone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.model)
    }
}

#[derive(Default, Debug, Clone, PartialEq, Eq, Copy)]
pub struct User {
    pub id: u16,
    pub index: usize,
    pub protected: bool,
}

impl std::fmt::Display for User {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "user {}", self.id)
    }
}

pub fn adb_program() -> std::ffi::OsString {
    std::env::var_os("UAD_ADB_EXECUTABLE").unwrap_or_else(|| "adb".into())
}
pub fn adb_shell_command(shell: bool, args: &str) -> Result<String, String> {
    let adb_command = if shell {
        vec!["shell", args]
    } else {
        vec![args]
    };

    let mut command = Command::new(crate::core::sync::adb_program());
    command.args(adb_command);

    #[cfg(target_os = "windows")]
    command.creation_flags(0x08000000); // do not open a cmd window

    match crate::core::process::output(&mut command) {
        Err(e) => {
            error!("ADB: {}", e);
            Err("ADB was not found".to_string())
        }
        Ok(o) => {
            if o.status.success() {
                Ok(String::from_utf8(o.stdout)
                    .map_err(|e| e.to_string())?
                    .trim_end()
                    .to_string())
            } else {
                let stdout = String::from_utf8(o.stdout)
                    .map_err(|e| e.to_string())?
                    .trim_end()
                    .to_string();
                let stderr = String::from_utf8(o.stderr)
                    .map_err(|e| e.to_string())?
                    .trim_end()
                    .to_string();

                // ADB does really weird things. Some errors are not redirected to stderr
                let err = if stdout.is_empty() { stderr } else { stdout };
                Err(err)
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct AppMetadata {
    pub label: String,
    pub icon_path: Option<PathBuf>,
}

/// Reads localized app labels and exports launcher icons with Android's PackageManager.
/// The helper is a small DEX shipped with UAD; extraction is best-effort so devices that
/// restrict app_process still load the package list with package IDs as the fallback.
pub fn fetch_app_metadata(serial: &str, program: &std::ffi::OsStr) -> HashMap<String, AppMetadata> {
    const HELPER: &[u8] = include_bytes!("../../resources/assets/app_manager_helper.dex");
    const HELPER_REMOTE: &str = "/data/local/tmp/app_manager";

    let safe_serial: String = serial
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || "-_".contains(character) {
                character
            } else {
                '_'
            }
        })
        .collect();
    let icon_dir = CACHE_DIR.join("icons").join(safe_serial);
    let helper_local = icon_dir.join("app_manager_helper.dex");
    if fs::create_dir_all(&icon_dir).is_err() || fs::write(&helper_local, HELPER).is_err() {
        return HashMap::new();
    }

    let mut push = Command::new(program);
    push.args(["-s", serial])
        .arg("push")
        .arg(&helper_local)
        .arg(HELPER_REMOTE);
    #[cfg(target_os = "windows")]
    push.creation_flags(0x08000000);
    if !crate::core::process::output_timeout(&mut push, Duration::from_secs(10))
        .map(|output| output.status.success())
        .unwrap_or(false)
    {
        return HashMap::new();
    }

    let remote = |arguments: &[&str]| {
        let mut command = Command::new(program);
        command.args(["-s", serial]).args(arguments);
        #[cfg(target_os = "windows")]
        command.creation_flags(0x08000000);
        crate::core::process::output_timeout(&mut command, Duration::from_secs(45))
            .ok()
            .filter(|output| output.status.success())
    };
    let Some(output) = remote(&[
        "shell",
        &format!("export CLASSPATH={HELPER_REMOTE}; app_process / Main"),
    ]) else {
        return HashMap::new();
    };
    let output = String::from_utf8_lossy(&output.stdout);
    let mut metadata = HashMap::new();
    for line in output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        if line.starts_with("USER:") {
            continue;
        }
        let parts: Vec<&str> = line.splitn(6, ':').collect();
        if parts.len() < 6 {
            continue;
        }
        let package_name = parts[3].trim();
        let label = parts[5].trim();
        if package_name.is_empty() || label.is_empty() {
            continue;
        }
        metadata.insert(
            package_name.to_string(),
            AppMetadata {
                label: label.to_string(),
                icon_path: None,
            },
        );
    }

    let mut package_names = metadata.keys().cloned().collect::<Vec<_>>();
    package_names.sort_unstable();
    let inventory = package_names.join("\n");
    let inventory_marker = icon_dir.join(".package-inventory");
    let inventory_matches = fs::read_to_string(&inventory_marker)
        .map(|cached| cached == inventory)
        .unwrap_or(false);
    let cache_is_fresh = fs::metadata(&inventory_marker)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
        .is_some_and(|age| age < Duration::from_secs(24 * 60 * 60));

    // Labels are cheap to query on every refresh. Bulk icon rasterization and
    // pulling are skipped until the package inventory changes or this cache is
    // a day old; cache per device because OEM icons can differ by firmware.
    if !inventory_matches || !cache_is_fresh {
        let export = remote(&[
            "shell",
            &format!(
                "export CLASSPATH={HELPER_REMOTE}; app_process / Main -icon /data/local/tmp/icons"
            ),
        ]);
        if export.is_some() {
            if let Some(destination) = icon_dir.to_str() {
                if remote(&["pull", "/data/local/tmp/icons/.", destination]).is_some() {
                    let _ = fs::write(&inventory_marker, inventory);
                }
            }
        }
    }
    for (package_name, app) in &mut metadata {
        let icon = icon_dir.join(format!("{package_name}.png"));
        if icon.is_file() {
            app.icon_path = Some(icon);
        }
    }

    metadata
}

#[derive(Debug, Clone)]
pub enum CommandType {
    PackageManager(PackageInfo),
    Shell,
}

/// UI-independent context associated with a package-manager command.
#[derive(Debug, Clone, Default)]
pub struct PackageInfo {
    pub i_user: usize,
    pub index: usize,
    pub removal: String,
}

pub async fn perform_adb_commands(
    action: String,
    command_type: CommandType,
) -> Result<CommandType, ()> {
    let label = match command_type {
        CommandType::PackageManager(ref p) => p.removal.to_string(),
        CommandType::Shell => "Shell".to_string(),
    };

    match adb_shell_command(true, &action) {
        Ok(o) => {
            // On old devices, adb commands can return the '0' exit code even if there
            // is an error. On Android 4.4, ADB doesn't check if the package exists.
            // It does not return any error if you try to `pm block` a non-existent package.
            // Some commands are even killed by ADB before finishing and UAD can't catch
            // the output.
            if ["Error", "Failure"].iter().any(|&e| o.contains(e)) {
                error!("[{}] {} -> {}", label, action, o);
                Err(())
            } else {
                info!("[{}] {} -> {}", label, action, o);
                Ok(command_type)
            }
        }
        Err(err) => {
            if !err.contains("[not installed for") {
                error!("[{}] {} -> {}", label, action, err);
            }
            Err(())
        }
    }
}

#[allow(clippy::option_if_let_else)]
pub fn user_flag(user_id: Option<&User>) -> String {
    match user_id {
        Some(user_id) => format!(" --user {}", user_id.id),
        None => "".to_string(),
    }
}

pub fn list_all_system_packages(user_id: Option<&User>) -> String {
    let action = format!("pm list packages -s -u{}", user_flag(user_id));

    adb_shell_command(true, &action)
        .unwrap_or_else(|_| String::new())
        .replace("package:", "")
}

/// Return every package known to Package Manager for a user, including apps
/// uninstalled only for that user. System and user apps are distinguished by
/// comparing against `list_all_system_packages`.
pub fn list_all_packages(user_id: Option<&User>) -> String {
    let action = format!("pm list packages -u{}", user_flag(user_id));
    adb_shell_command(true, &action)
        .unwrap_or_default()
        .replace("package:", "")
}

pub fn hashset_packages(state: PackageState, user_id: Option<&User>) -> HashSet<String> {
    let user = user_flag(user_id);
    let action = match state {
        PackageState::Enabled => format!("pm list packages -e{user}"),
        PackageState::Disabled => format!("pm list packages -d{user}"),
        _ => String::new(),
    };
    if action.is_empty() {
        return HashSet::new();
    }
    adb_shell_command(true, &action)
        .unwrap_or_default()
        .replace("package:", "")
        .lines()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

pub fn hashset_system_packages(state: PackageState, user_id: Option<&User>) -> HashSet<String> {
    let user = user_flag(user_id);
    let action = match state {
        PackageState::Enabled => format!("pm list packages -s -e{user}"),
        PackageState::Disabled => format!("pm list package -s -d{user}"),
        _ => String::new(), // You probably don't need to use this function for anything else
    };

    adb_shell_command(true, &action)
        .unwrap_or_default()
        .replace("package:", "")
        .lines()
        .map(String::from)
        .collect()
}

// Minimum information for processing adb commands
#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
pub struct CorePackage {
    pub name: String,
    pub state: PackageState,
}

impl From<&mut PackageRow> for CorePackage {
    fn from(pr: &mut PackageRow) -> Self {
        Self {
            name: pr.name.clone(),
            state: pr.state,
        }
    }
}
impl From<PackageRow> for CorePackage {
    fn from(pr: PackageRow) -> Self {
        Self {
            name: pr.name.clone(),
            state: pr.state,
        }
    }
}

impl From<&PackageRow> for CorePackage {
    fn from(pr: &PackageRow) -> Self {
        Self {
            name: pr.name.clone(),
            state: pr.state,
        }
    }
}

pub fn apply_pkg_state_commands(
    package: &CorePackage,
    wanted_state: PackageState,
    selected_user: &User,
    phone: &Phone,
) -> Vec<String> {
    // https://github.com/0x192/universal-android-debloater/wiki/ADB-reference
    // ALWAYS PUT THE COMMAND THAT CHANGES THE PACKAGE STATE FIRST!
    let commands = match wanted_state {
        PackageState::Enabled => {
            match package.state {
                PackageState::Disabled => match phone.android_sdk {
                    i if i >= 23 => vec!["pm enable"],
                    _ => vec!["pm enable"],
                },
                PackageState::Uninstalled => match phone.android_sdk {
                    i if i >= 23 => vec!["cmd package install-existing"],
                    21 | 22 => vec!["pm unhide"],
                    19 | 20 => vec!["pm unblock", "pm clear"],
                    _ => vec![], // Impossible action already prevented by the GUI
                },
                _ => vec![],
            }
        }
        PackageState::Disabled => match package.state {
            PackageState::Uninstalled | PackageState::Enabled => match phone.android_sdk {
                sdk if sdk >= 23 => vec!["pm disable-user", "am force-stop", "pm clear"],
                _ => vec![],
            },
            _ => vec![],
        },
        PackageState::Uninstalled => match package.state {
            PackageState::Enabled | PackageState::Disabled => match phone.android_sdk {
                sdk if sdk >= 23 => vec!["pm uninstall"], // > Android Marshmallow (6.0)
                21 | 22 => vec!["pm hide", "pm clear"],   // Android Lollipop (5.x)
                19 | 20 => vec!["pm block", "pm clear"],  // Android KitKat (4.4/4.4W)
                _ => vec!["pm uninstall"], // Disable mode is unavailable on older devices because the specific ADB commands need root
            },
            _ => vec![],
        },
        PackageState::All => vec![],
    };
    if phone.android_sdk < 21 {
        request_builder(&commands, &package.name, None)
    } else {
        request_builder(&commands, &package.name, Some(selected_user))
    }
}

pub fn request_builder(commands: &[&str], package: &str, user: Option<&User>) -> Vec<String> {
    #[allow(clippy::option_if_let_else)]
    match user {
        Some(u) => commands
            .iter()
            .map(|c| format!("{} --user {} {}", c, u.id, package))
            .collect(),
        None => commands.iter().map(|c| format!("{c} {package}")).collect(),
    }
}

pub fn get_phone_model() -> String {
    adb_shell_command(true, "getprop ro.product.model").unwrap_or_else(|err| {
        println!("ERROR: {err}");
        if err.contains("adb: no devices/emulators found") {
            "no devices/emulators found".to_string()
        } else {
            err
        }
    })
}

pub fn get_android_sdk() -> u8 {
    adb_shell_command(true, "getprop ro.build.version.sdk")
        .map_or(0, |sdk| sdk.parse().unwrap_or(0))
}

pub fn get_phone_brand() -> String {
    format!(
        "{} {}",
        adb_shell_command(true, "getprop ro.product.brand")
            .map(|s| s.trim().to_string())
            .unwrap_or_default(),
        get_phone_model()
    )
}

pub fn is_protected_user(user_id: &str) -> bool {
    adb_shell_command(true, &format!("pm list packages --user {user_id}")).is_err()
}

pub fn get_user_list() -> Vec<User> {
    #[dynamic]
    static RE: Regex = Regex::new(r"\{([0-9]+)").unwrap();
    adb_shell_command(true, "pm list users")
        .map(|users| {
            RE.find_iter(&users)
                .enumerate()
                .map(|(i, u)| User {
                    id: u.as_str()[1..].parse().unwrap(),
                    index: i,
                    protected: is_protected_user(&u.as_str()[1..]),
                })
                .collect()
        })
        .unwrap_or_default()
}

// getprop ro.serialno
pub fn get_devices_list() -> Result<Vec<Phone>, String> {
    let mut command = Command::new(adb_program());
    command.args(["devices", "-l"]);
    #[cfg(target_os = "windows")]
    command.creation_flags(0x08000000);
    let output = crate::core::process::output_timeout(&mut command, Duration::from_secs(6))
        .map_err(|error| format!("ADB discovery failed: {error}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    let devices = String::from_utf8_lossy(&output.stdout);
    Ok(devices
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let serial = fields.next()?;
            if fields.next()? != "device" {
                return None;
            }
            let model = fields
                .find_map(|field| field.strip_prefix("model:"))
                .map(|model| model.replace('_', " "))
                .filter(|model| !model.is_empty())
                .unwrap_or_else(|| "Android device".into());
            Some(Phone {
                adb_id: serial.into(),
                model,
                android_sdk: 0,
                user_list: Vec::new(),
            })
        })
        .collect())
}
