use crate::core::{
    adb_control as adb, apk_installer as apk, app_backup, app_export, sync, uad_lists, utils,
};
use adb::PackageOperation;
use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use sync::{Phone, User};
use tauri::{Emitter, Manager};
use uad_lists::{PackageState, Removal};

#[derive(Default)]
struct Session {
    devices: Vec<Phone>,
    serial: String,
    user: User,
    packages: Vec<crate::core::package::PackageRow>,
    metadata: HashMap<String, sync::AppMetadata>,
    metadata_job: Option<Arc<std::sync::atomic::AtomicBool>>,
    candidates: Vec<apk::ApkPreview>,
    logcat: Option<adb::LogcatStream>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Request {
    Discover,
    AdbPath,
    SetAdbPath {
        path: Option<PathBuf>,
    },
    Inventory {
        serial: String,
        user: u16,
    },
    Details {
        package: String,
    },
    Icon {
        package: String,
    },
    Scan {
        paths: Vec<PathBuf>,
    },
    Install {
        indices: Vec<usize>,
        options: apk::InstallOptions,
    },
    Backup {
        packages: Vec<String>,
        directory: PathBuf,
    },
    Export {
        path: PathBuf,
    },
    Apply {
        actions: Vec<Action>,
        expert: bool,
        all_users: bool,
    },
    Console {
        command: String,
    },
    Logcat {
        enabled: bool,
    },
    ReadLog,
    Wireless {
        operation: String,
        address: String,
        code: String,
    },
    Device {
        operation: String,
    },
    ReadState {
        path: PathBuf,
    },
    WriteState {
        path: PathBuf,
    },
    FetchPlan {
        url: String,
    },
    ReadPlan {
        path: PathBuf,
    },
    WritePlan {
        path: PathBuf,
        actions: Vec<Action>,
    },
}

#[derive(Deserialize, serde::Serialize)]
struct Action {
    #[serde(alias = "packageName", alias = "pkg")]
    package: String,
    #[serde(rename = "action", alias = "operation")]
    operation: String,
}

#[derive(Deserialize)]
struct StateBackup {
    users: Vec<StateUser>,
}
#[derive(Deserialize)]
struct StateUser {
    id: u16,
    packages: Vec<sync::CorePackage>,
}
impl Session {
    fn phone(&self) -> Result<&Phone, String> {
        self.devices
            .iter()
            .find(|device| device.adb_id == self.serial)
            .ok_or_else(|| "Select a connected Android device.".to_string())
    }

    fn package(&self, name: &str) -> Result<&crate::core::package::PackageRow, String> {
        self.packages
            .iter()
            .find(|row| row.name == name)
            .ok_or_else(|| format!("Package is absent from the current inventory: {name}"))
    }

    fn inventory(&mut self, serial: String, user: u16) -> Result<Value, String> {
        let phone = self
            .devices
            .iter_mut()
            .find(|phone| phone.adb_id == serial)
            .ok_or("The selected device is unavailable.")?;
        std::env::set_var("ANDROID_SERIAL", &serial);
        if phone.android_sdk == 0 {
            phone.android_sdk = sync::get_android_sdk();
            phone.user_list = sync::get_user_list();
        }
        let user = phone
            .user_list
            .iter()
            .find(|entry| entry.id == user)
            .copied()
            .or_else(|| (phone.user_list.is_empty() && user == 0).then(User::default))
            .ok_or("The selected Android user is unavailable.")?;
        let users = if phone.user_list.is_empty() {
            vec![0]
        } else {
            phone.user_list.iter().map(|u| u.id).collect()
        };
        if self.serial != serial {
            self.logcat = None;
            self.metadata.clear();
            self.cancel_metadata();
        }
        self.serial = serial;
        self.user = user;
        let lists = uad_lists::load_debloat_lists(false)
            .0
            .unwrap_or_else(|fallback| fallback);
        self.packages = utils::fetch_packages(&lists, Some(&user), &self.metadata);
        let rows = self
            .packages
            .iter()
            .map(|row| {
                json!({
                    "package": row.name, "name": row.display_name, "state": row.state.to_string(),
                    "type": format!("{:?}", row.kind), "risk": row.removal.to_string(),
                    "list": row.uad_list.to_string(), "hasIcon": row.icon_path.is_some()
                })
            })
            .collect::<Vec<_>>();
        Ok(json!({"apps":rows,"users":users}))
    }

    fn cancel_metadata(&mut self) {
        if let Some(flag) = self.metadata_job.take() {
            flag.store(true, std::sync::atomic::Ordering::Release);
        }
    }

    fn handle(&mut self, request: Request, app: &tauri::AppHandle) -> Result<Value, String> {
        match request {
            Request::AdbPath => Ok(json!(sync::adb_program().to_string_lossy())),
            Request::SetAdbPath { path } => {
                let config = crate::CONFIG_DIR.join("adb-executable");
                if let Some(path) = path {
                    if !path.is_absolute()
                        || !path.is_file()
                        || !path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|name| {
                                name.eq_ignore_ascii_case("adb")
                                    || name.eq_ignore_ascii_case("adb.exe")
                            })
                    {
                        return Err(
                            "Choose the adb executable in Android SDK platform-tools.".into()
                        );
                    }
                    let mut command = std::process::Command::new(&path);
                    #[cfg(target_os = "windows")]
                    {
                        use std::os::windows::process::CommandExt;
                        command.creation_flags(0x08000000);
                    }
                    let version = command
                        .arg("version")
                        .output()
                        .map_err(|error| error.to_string())?;
                    if !version.status.success()
                        || !String::from_utf8_lossy(&version.stdout)
                            .contains("Android Debug Bridge")
                    {
                        return Err("The selected executable did not report an ADB version.".into());
                    }
                    fs::write(
                        &config,
                        path.to_str()
                            .ok_or("The ADB path cannot be saved as text.")?,
                    )
                    .map_err(|error| error.to_string())?;
                    std::env::set_var("UAD_ADB_EXECUTABLE", path);
                } else {
                    if let Err(error) = fs::remove_file(&config) {
                        if error.kind() != std::io::ErrorKind::NotFound {
                            return Err(error.to_string());
                        }
                    }
                    std::env::remove_var("UAD_ADB_EXECUTABLE");
                }
                self.logcat = None;
                self.metadata.clear();
                self.cancel_metadata();
                Ok(json!(sync::adb_program().to_string_lossy()))
            }
            Request::Discover => {
                let mut devices = sync::get_devices_list()?;
                for phone in &mut devices {
                    if let Some(old) = self.devices.iter().find(|old| old.adb_id == phone.adb_id) {
                        phone.android_sdk = old.android_sdk;
                        phone.user_list.clone_from(&old.user_list);
                    }
                }
                self.devices = devices;
                if !self.devices.iter().any(|phone| phone.adb_id == self.serial) {
                    self.cancel_metadata();
                    self.logcat = None;
                    self.serial.clear();
                    self.metadata.clear();
                    self.packages.clear();
                }
                Ok(json!(self.devices.iter().map(|d| json!({
                    "serial":d.adb_id, "model":d.model, "sdk":d.android_sdk,
                    "users": if d.user_list.is_empty() { vec![0] } else { d.user_list.iter().map(|u| u.id).collect() }
                })).collect::<Vec<_>>()))
            }
            Request::Inventory { serial, user } => self.inventory(serial, user),
            Request::Details { package } => {
                let row = self.package(&package)?;
                let phone = self.phone()?;
                let dump =
                    adb::run_console_command(phone, &format!("dumpsys package {}", row.name))?;
                let version = dump
                    .lines()
                    .find_map(|line| line.trim().strip_prefix("versionName="));
                let sdk = dump
                    .lines()
                    .find_map(|line| line.split_once("targetSdk=").map(|(_, sdk)| sdk.trim()));
                let permissions = dump
                    .lines()
                    .skip_while(|line| line.trim() != "requested permissions:")
                    .skip(1)
                    .map(str::trim)
                    .take_while(|line| !line.is_empty() && !line.contains(':'))
                    .collect::<Vec<_>>();
                let paths = adb::run_console_command(
                    phone,
                    &format!("pm path --user {} {}", self.user.id, row.name),
                )
                .unwrap_or_default();
                Ok(
                    json!({"description": row.description, "version":version, "sdk":sdk, "permissions":permissions, "paths":paths.lines().filter_map(|line|line.strip_prefix("package:")).collect::<Vec<_>>() }),
                )
            }
            Request::Icon { package } => Ok(json!(self
                .package(&package)?
                .icon_path
                .as_deref()
                .and_then(icon_data))),
            Request::Scan { paths } => {
                self.candidates = apk::scan_apk_paths(&paths)?;
                Ok(json!(self.candidates))
            }
            Request::Install { indices, options } => {
                let phone = self.phone()?;
                let mut versions = apk::installed_versions(&phone.adb_id, self.user.id)?;
                let total = indices.len();
                let mut results = Vec::new();
                for (position, i) in indices.into_iter().enumerate() {
                    if crate::core::process::is_cancelled() {
                        break;
                    }
                    let entry = self.candidates.get(i).ok_or("Scan the folder again.")?;
                    let _ = app.emit(
                        "operation-progress",
                        format!("Installing {} of {} · {}", position + 1, total, entry.label),
                    );
                    let result = apk::install_apk_preview_with_options(
                        &phone.adb_id,
                        entry,
                        self.user.id,
                        options,
                        &mut versions,
                    );
                    if crate::core::process::is_cancelled() && result.is_err() {
                        break;
                    }
                    if let Err(error) = &result {
                        let _ = app.emit("operation-error", format!("{}: {}", entry.label, error));
                    }
                    results.push(json!({"name":entry.label, "result":result}));
                }
                Ok(
                    json!({"results":results,"cancelled":crate::core::process::is_cancelled(),"total":total}),
                )
            }
            Request::Backup {
                packages,
                directory,
            } => {
                let phone = self.phone()?.clone();
                let requests = packages
                    .iter()
                    .map(|name| {
                        let row = self.package(name)?;
                        Ok(app_backup::AppBackupRequest {
                            package: row.name.clone(),
                            label: row.display_name.clone(),
                            is_system: row.kind == crate::core::package::PackageKind::System,
                        })
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                Ok(json!(tauri::async_runtime::block_on(
                    app_backup::backup_selected_apks(phone, self.user.id, requests, directory)
                )?))
            }
            Request::Export { path } => {
                std::env::set_var("ANDROID_SERIAL", &self.phone()?.adb_id);
                Ok(json!(app_export::export_installed_app_list(
                    &path,
                    self.user.id,
                    &self.packages
                )?))
            }
            Request::Apply {
                actions,
                expert,
                all_users,
            } => {
                let phone = self.phone()?;
                if self.user.protected {
                    return Err("This Android user is protected.".into());
                }
                let users: Vec<_> = if all_users && !phone.user_list.is_empty() {
                    phone
                        .user_list
                        .iter()
                        .filter(|u| !u.protected)
                        .map(|u| u.id)
                        .collect()
                } else {
                    vec![self.user.id]
                };
                let mut plan = Vec::new();
                for action in actions {
                    let row = self.package(&action.package)?;
                    let operation = match action.operation.as_str() {
                        "uninstall" => PackageOperation::Uninstall,
                        "disable" => PackageOperation::Disable,
                        "enable" => PackageOperation::Enable,
                        "restore" => PackageOperation::ReinstallExisting,
                        "stop" => PackageOperation::ForceStop,
                        "clear" => PackageOperation::ClearData,
                        _ => return Err("Unknown package action.".into()),
                    };
                    if !expert
                        && row.removal == Removal::Unsafe
                        && matches!(
                            operation,
                            PackageOperation::Uninstall
                                | PackageOperation::Disable
                                | PackageOperation::ClearData
                        )
                    {
                        return Err(format!(
                            "{} is classified Unsafe. Review it in Expert mode.",
                            row.name
                        ));
                    }
                    plan.push((row.name.as_str(), operation));
                }
                let mut output = Vec::new();
                let total = plan.len();
                for (index, (name, operation)) in plan.into_iter().enumerate() {
                    let _ = app.emit(
                        "operation-progress",
                        format!("Applying {} of {} · {}", index + 1, total, name),
                    );
                    for &user in &users {
                        if crate::core::process::is_cancelled() {
                            break;
                        }
                        let result = adb::run_package_operation(phone, user, name, operation);
                        if let Err(error) = &result {
                            let _ = app
                                .emit("operation-error", format!("{name} / user {user}: {error}"));
                        }
                        output.push(json!({"name":name, "user":user, "result":result}));
                    }
                }
                Ok(json!(output))
            }
            Request::Console { command } => {
                Ok(json!(adb::run_console_command(self.phone()?, &command)?))
            }
            Request::Logcat { enabled } => {
                self.logcat = if enabled {
                    Some(adb::start_logcat_stream(self.phone()?, 1000)?)
                } else {
                    None
                };
                Ok(Value::Null)
            }
            Request::ReadLog => Ok(json!(self
                .logcat
                .as_ref()
                .map(adb::LogcatStream::snapshot)
                .unwrap_or_default())),
            Request::Wireless {
                operation,
                address,
                code,
            } => Ok(json!(match operation.as_str() {
                "pair" => adb::pair_wireless_device(&address, &code)?,
                "connect" => adb::connect_wireless_device(&address)?,
                "disconnect" => adb::disconnect_wireless_device(Some(&address))?,
                _ => return Err("Unknown wireless operation.".into()),
            })),
            Request::Device { operation } => match operation.as_str() {
                "restart" => Ok(json!(sync::adb_shell_command(false, "kill-server")?)),
                "reboot" => {
                    std::env::set_var("ANDROID_SERIAL", &self.phone()?.adb_id);
                    Ok(json!(sync::adb_shell_command(false, "reboot")?))
                }
                "diagnostics" => {
                    let phone = self.phone()?;
                    Ok(json!(adb::run_console_command(
                        phone,
                        "getprop ro.build.fingerprint; wm size; df -h /data"
                    )?))
                }
                _ => Err("Unknown device operation.".into()),
            },
            Request::WriteState { path } => {
                let phone = self.phone()?;
                let packages = self
                    .packages
                    .iter()
                    .map(|app| json!({"name":app.name,"state":app.state}))
                    .collect::<Vec<_>>();
                let data = json!({"device_id":phone.adb_id,"users":[{"id":self.user.id,"packages":packages}]});
                fs::write(
                    path,
                    serde_json::to_vec_pretty(&data).map_err(|error| error.to_string())?,
                )
                .map_err(|error| error.to_string())?;
                Ok(Value::Null)
            }
            Request::ReadState { path } => {
                let data = fs::read(path).map_err(|error| error.to_string())?;
                let saved: StateBackup =
                    serde_json::from_slice(&data).map_err(|error| error.to_string())?;
                let user = saved
                    .users
                    .into_iter()
                    .find(|user| user.id == self.user.id)
                    .ok_or("This backup has no packages for the selected Android user.")?;
                let mut plan = Vec::new();
                for package in user.packages {
                    let Ok(current) = self.package(&package.name) else {
                        continue;
                    };
                    if package.state == current.state {
                        continue;
                    }
                    if package.state == PackageState::Disabled
                        && current.state == PackageState::Uninstalled
                    {
                        return Err(format!(
                            "Restore {} before applying its saved disabled state.",
                            package.name
                        ));
                    }
                    let action = match package.state {
                        PackageState::Enabled if current.state == PackageState::Uninstalled => {
                            "restore"
                        }
                        PackageState::Enabled => "enable",
                        PackageState::Disabled => "disable",
                        PackageState::Uninstalled => "uninstall",
                        PackageState::All => continue,
                    };
                    plan.push(Action {
                        package: package.name,
                        operation: action.into(),
                    });
                }
                Ok(json!(plan))
            }
            Request::FetchPlan { url } => {
                use std::io::Read;
                use std::time::Duration;
                if !url.starts_with("https://") {
                    return Err("Enter an HTTPS URL for a JSON debloat list.".into());
                }
                let response = ureq::AgentBuilder::new()
                    .timeout(Duration::from_secs(15))
                    .redirects(0)
                    .build()
                    .get(&url)
                    .call()
                    .map_err(|error| error.to_string())?;
                let mut data = Vec::new();
                response
                    .into_reader()
                    .take(4_194_305)
                    .read_to_end(&mut data)
                    .map_err(|error| error.to_string())?;
                if data.len() > 4_194_304 {
                    return Err("The list is larger than 4 MiB.".into());
                }
                parse_plan(&data)
            }
            Request::ReadPlan { path } => {
                let data = fs::read(path).map_err(|error| error.to_string())?;
                parse_plan(&data)
            }
            Request::WritePlan { path, actions } => {
                fs::write(
                    path,
                    serde_json::to_vec_pretty(&actions).map_err(|error| error.to_string())?,
                )
                .map_err(|error| error.to_string())?;
                Ok(Value::Null)
            }
        }
    }
}

fn parse_plan(data: &[u8]) -> Result<Value, String> {
    let value: Value = serde_json::from_slice(data).map_err(|error| error.to_string())?;
    let plan = if let Some(uad) = value.as_object() {
        uad.iter()
            .filter_map(|(package, entry)| {
                let removal = entry.get("removal")?.as_str()?;
                Some(Action {
                    package: package.clone(),
                    operation: if removal.eq_ignore_ascii_case("recommended") {
                        "uninstall"
                    } else {
                        "disable"
                    }
                    .into(),
                })
            })
            .collect()
    } else {
        serde_json::from_value::<Vec<Action>>(value).map_err(|error| error.to_string())?
    };
    Ok(json!(plan))
}

fn icon_data(path: &Path) -> Option<String> {
    if fs::metadata(path).ok()?.len() > 1024 * 1024 {
        return None;
    }
    let data = fs::read(path).ok()?;
    let media = if data.starts_with(b"\x89PNG") {
        "png"
    } else if data.starts_with(&[0xff, 0xd8]) {
        "jpeg"
    } else if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
        "webp"
    } else {
        return None;
    };
    Some(format!(
        "data:image/{media};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(data)
    ))
}

#[derive(Default)]
struct Operation {
    closing: std::sync::atomic::AtomicBool,
    active: Mutex<Option<Arc<std::sync::atomic::AtomicBool>>>,
}

impl Operation {
    fn busy(&self) -> bool {
        self.active.lock().is_ok_and(|flag| flag.is_some())
    }
    fn cancel(&self) -> bool {
        self.active.lock().is_ok_and(|active| {
            active.as_ref().is_some_and(|flag| {
                flag.store(true, std::sync::atomic::Ordering::Release);
                true
            })
        })
    }
}

struct ActiveOperation(Arc<Operation>);
impl Drop for ActiveOperation {
    fn drop(&mut self) {
        if let Ok(mut active) = self.0.active.lock() {
            *active = None;
        }
    }
}

#[tauri::command]
async fn manage(
    request: Request,
    app: tauri::AppHandle,
    state: tauri::State<'_, Arc<Mutex<Session>>>,
    operation: tauri::State<'_, Arc<Operation>>,
) -> Result<Value, String> {
    let state = state.inner().clone();
    let operation = operation.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut session = state.lock().map_err(|_| "Device session is unavailable.")?;
        if operation.closing.load(std::sync::atomic::Ordering::Acquire) {
            return Err("The application is closing.".into());
        }
        if matches!(
            request,
            Request::Icon { .. } | Request::ReadLog | Request::AdbPath
        ) {
            return session.handle(request, &app);
        }
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        *operation
            .active
            .lock()
            .map_err(|_| "Operation state is unavailable.")? = Some(flag.clone());
        let _active = ActiveOperation(operation);
        crate::core::process::with_cancellation(flag, || {
            let result = session.handle(request, &app);
            if crate::core::process::is_cancelled() && result.is_err() {
                Err("Operation cancelled.".into())
            } else {
                result
            }
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
fn cancel_operation(operation: tauri::State<'_, Arc<Operation>>) -> bool {
    operation.cancel()
}

#[tauri::command]
async fn cancel_and_close(
    app: tauri::AppHandle,
    operation: tauri::State<'_, Arc<Operation>>,
    session: tauri::State<'_, Arc<Mutex<Session>>>,
) -> Result<(), String> {
    let operation = operation.inner().clone();
    operation
        .closing
        .store(true, std::sync::atomic::Ordering::Release);
    operation.cancel();
    let session = session.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        while operation.busy() {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        if let Ok(mut session) = session.lock() {
            session.logcat = None;
            session.cancel_metadata();
        }
        app.exit(0);
    })
    .await
    .map_err(|error| error.to_string())
}
#[tauri::command]
async fn enrich_apps(
    serial: String,
    state: tauri::State<'_, Arc<Mutex<Session>>>,
) -> Result<Value, String> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let (flag, program) = {
            let mut session = state.lock().map_err(|_| "Device session unavailable")?;
            if session.serial != serial
                || session.metadata_job.is_some()
                || !session.metadata.is_empty()
            {
                return Ok(Value::Null);
            }
            let flag = Arc::new(AtomicBool::new(false));
            session.metadata_job = Some(flag.clone());
            (flag, sync::adb_program())
        };
        let metadata = crate::core::process::with_cancellation(flag.clone(), || {
            sync::fetch_app_metadata(&serial, &program)
        });
        let mut session = state.lock().map_err(|_| "Device session unavailable")?;
        if session.serial != serial || flag.load(Ordering::Acquire) {
            return Ok(Value::Null);
        }
        session.metadata_job = None;
        for row in &mut session.packages {
            if let Some(meta) = metadata.get(&row.name) {
                row.display_name.clone_from(&meta.label);
                row.icon_path.clone_from(&meta.icon_path);
            }
        }
        let names = metadata
            .iter()
            .map(|(id, meta)| {
                (
                    id,
                    json!({"name":meta.label,"hasIcon":meta.icon_path.is_some()}),
                )
            })
            .collect::<HashMap<_, _>>();
        let value = json!(names);
        session.metadata = metadata;
        Ok(value)
    })
    .await
    .map_err(|error| error.to_string())?
}
#[tauri::command]
async fn choose(kind: String) -> Result<Vec<PathBuf>, String> {
    let paths = match kind.as_str() {
        "adb" => rfd::AsyncFileDialog::new()
            .set_title("Choose Android Debug Bridge")
            .pick_file()
            .await
            .into_iter()
            .collect(),
        "apks" => rfd::AsyncFileDialog::new()
            .add_filter("Android APK", &["apk"])
            .pick_files()
            .await
            .unwrap_or_default(),
        "folder" => rfd::AsyncFileDialog::new()
            .pick_folder()
            .await
            .into_iter()
            .collect(),
        "csv" => rfd::AsyncFileDialog::new()
            .set_file_name("installed-apps.csv")
            .add_filter("CSV", &["csv"])
            .save_file()
            .await
            .into_iter()
            .collect(),
        "open_plan" => rfd::AsyncFileDialog::new()
            .add_filter("Debloat plan", &["json"])
            .pick_file()
            .await
            .into_iter()
            .collect(),
        "save_plan" => rfd::AsyncFileDialog::new()
            .set_file_name("debloat-plan.json")
            .add_filter("Debloat plan", &["json"])
            .save_file()
            .await
            .into_iter()
            .collect(),
        _ => return Err("Unknown file selection.".into()),
    };
    Ok(paths
        .into_iter()
        .map(|path| path.path().to_owned())
        .collect())
}

#[tauri::command]
fn system_accent() -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        use windows::UI::ViewManagement::{UIColorType, UISettings};
        if let Ok(settings) = UISettings::new() {
            if let Ok(color) = settings.GetColorValue(UIColorType::Accent) {
                return Some(format!("#{:02x}{:02x}{:02x}", color.R, color.G, color.B));
            }
        }
        #[link(name = "dwmapi")]
        extern "system" {
            fn DwmGetColorizationColor(color: *mut u32, opaque: *mut i32) -> i32;
        }
        let (mut color, mut opaque) = (0u32, 0i32);
        if unsafe { DwmGetColorizationColor(&mut color, &mut opaque) } >= 0 {
            return Some(format!("#{:06x}", color & 0x00ff_ffff));
        }
    }
    None
}
#[cfg(target_os = "windows")]
fn set_windows_icons(window: &tauri::WebviewWindow) -> tauri::Result<()> {
    use std::ffi::c_void;
    type Handle = *mut c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(name: *const u16) -> Handle;
    }
    #[link(name = "user32")]
    extern "system" {
        fn LoadImageW(
            module: Handle,
            name: *const u16,
            image_type: u32,
            width: i32,
            height: i32,
            flags: u32,
        ) -> Handle;
        fn GetSystemMetrics(index: i32) -> i32;
        fn SendMessageW(window: Handle, msg: u32, kind: usize, data: isize) -> isize;
    }

    let hwnd = window.hwnd()?.0;
    // Tauri embeds the application icon as Win32 resource 32512. Set both
    // sizes from that resource so the caption and taskbar use the same art.
    unsafe {
        let module = GetModuleHandleW(std::ptr::null());
        for (kind, width, height) in [(0, 49, 50), (1, 11, 12)] {
            let icon = LoadImageW(
                module,
                32512usize as *const u16,
                1,
                GetSystemMetrics(width),
                GetSystemMetrics(height),
                0x8000,
            );
            if !icon.is_null() {
                SendMessageW(hwnd, 0x0080, kind, icon as isize);
            }
        }
    }
    Ok(())
}
pub fn run() {
    if let Ok(path) = fs::read_to_string(crate::CONFIG_DIR.join("adb-executable")) {
        std::env::set_var("UAD_ADB_EXECUTABLE", path);
    }
    tauri::Builder::default()
        .manage(Arc::new(Mutex::new(Session::default())))
        .manage(Arc::new(Operation::default()))
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if window.state::<Arc<Operation>>().busy() {
                    api.prevent_close();
                    let _ = window.emit("operation-close-requested", ());
                } else if let Ok(mut session) = window.state::<Arc<Mutex<Session>>>().try_lock() {
                    session.logcat = None;
                    session.cancel_metadata();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            manage,
            choose,
            system_accent,
            enrich_apps,
            cancel_operation,
            cancel_and_close
        ])
        .setup(|app| {
            if let Some(window) = app.get_webview_window("main") {
                let icon = tauri::image::Image::from_bytes(include_bytes!("../desktop/icon.png"))?;
                window.set_icon(icon)?;
                #[cfg(target_os = "windows")]
                set_windows_icons(&window)?;
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("launch Universal Android Debloater");
}
