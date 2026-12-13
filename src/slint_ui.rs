use crate::core::adb_control::{
    connect_wireless_device, disconnect_wireless_device, pair_wireless_device, run_console_command,
    run_package_operation, start_logcat_stream, LogcatStream, PackageOperation,
};
use crate::core::apk_installer::{
    install_selected_apks_with_options, scan_apk_paths, ApkPreview, InstallOptions,
};
use crate::core::app_backup::{
    app_backup_directory, backup_selected_apks, restore_selected_apks, AppBackupRequest,
};
use crate::core::app_export::export_installed_app_list;
use crate::core::config::{BackupSettings, Config, DeviceSettings, GeneralSettings};
use crate::core::package::{PackageKind, PackageRow as CorePackageRow};
use crate::core::save::{
    backup_phone, list_available_backups, restore_backup, BackupPackage, BACKUP_DIR,
};
use crate::core::sync::{
    apply_pkg_state_commands, fetch_app_metadata, get_devices_list, AppMetadata, CommandType,
    CorePackage, PackageInfo, Phone, User,
};
use crate::core::uad_lists::{
    load_debloat_lists, Opposite, Package, PackageState, Removal, UadList,
};
use crate::core::utils::{fetch_packages, open_url};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel, Weak};
use slint::{Timer, TimerMode};
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::thread;
use std::time::Duration;

slint::include_modules!();

static ADB_COMMAND_LOCK: Mutex<()> = Mutex::new(());

struct BackendState {
    config: Config,
    general: GeneralSettings,
    device_settings: DeviceSettings,
    devices: Vec<Phone>,
    selected_device: Option<Phone>,
    uad_lists: HashMap<String, Package>,
    packages: Vec<Vec<CorePackageRow>>,
    package_users: Vec<User>,
    selected_user_index: usize,
    selected_packages: HashSet<(usize, usize)>,
    backup_destination: String,
    filtered_packages: Vec<usize>,
    search_query: String,
    list_filter: String,
    state_filter: String,
    risk_filter: String,
    kind_filter: String,
    current_view: String,
    status: String,
    apk_previews: Vec<ApkPreview>,
    apk_directory: String,
    selected_apk_index: i32,
    selected_app_index: i32,
    apk_inspector: String,
    app_inspector: String,
    install_status: String,
    grant_permissions: bool,
    allow_downgrade: bool,
    skip_if_installed_same_or_newer: bool,
    diagnostics_text: String,
    console_text: String,
    console_commands: String,
    wireless_status: String,
}

const LOGCAT_DISPLAY_CAPACITY: usize = 600;

struct LogcatCapture {
    serial: Option<String>,
    stream: Option<LogcatStream>,
    previous_snapshot: Vec<String>,
    display: VecDeque<String>,
    error: Option<String>,
}

impl LogcatCapture {
    fn new() -> Self {
        Self {
            serial: None,
            stream: None,
            previous_snapshot: Vec::new(),
            display: VecDeque::with_capacity(LOGCAT_DISPLAY_CAPACITY),
            error: None,
        }
    }

    fn restart(&mut self, phone: Option<&Phone>) {
        self.stream = None;
        self.serial = phone.map(|phone| phone.adb_id.clone());
        self.previous_snapshot.clear();
        self.display.clear();
        self.error = None;
        if let Some(phone) = phone {
            match start_logcat_stream(phone, 1200) {
                Ok(stream) => self.stream = Some(stream),
                Err(error) => self.error = Some(format!("Could not start logcat: {error}")),
            }
        }
    }

    fn clear(&mut self) {
        if let Some(stream) = self.stream.as_ref() {
            self.previous_snapshot = stream.snapshot();
        }
        self.display.clear();
    }

    fn poll(&mut self) -> String {
        let Some(stream) = self.stream.as_ref() else {
            return self.error.clone().unwrap_or_default();
        };
        let snapshot = stream.snapshot();
        let max_overlap = self.previous_snapshot.len().min(snapshot.len());
        let overlap = (0..=max_overlap)
            .rev()
            .find(|length| {
                self.previous_snapshot[self.previous_snapshot.len() - length..]
                    == snapshot[..*length]
            })
            .unwrap_or(0);
        for line in snapshot.iter().skip(overlap) {
            if self.display.len() == LOGCAT_DISPLAY_CAPACITY {
                self.display.pop_front();
            }
            self.display.push_back(line.clone());
        }
        self.previous_snapshot = snapshot;
        let mut lines = self.display.iter().cloned().collect::<Vec<_>>();
        if let Some(error) = &self.error {
            lines.push(error.clone());
        }
        lines.join("\n")
    }
}

impl BackendState {
    fn new() -> Self {
        let config = Config::load_configuration_file();
        let general = config.general.clone();
        let device_settings = empty_device_settings();
        Self {
            config,
            general,
            device_settings,
            devices: Vec::new(),
            selected_device: None,
            uad_lists: HashMap::new(),
            packages: Vec::new(),
            package_users: vec![User::default()],
            selected_user_index: 0,
            selected_packages: HashSet::new(),
            backup_destination: String::new(),
            filtered_packages: Vec::new(),
            search_query: String::new(),
            list_filter: "All lists".to_string(),
            state_filter: "Enabled".to_string(),
            risk_filter: "Recommended".to_string(),
            kind_filter: "All".to_string(),
            current_view: "Apps".to_string(),
            status: "Looking for Android devices…".to_string(),
            apk_previews: Vec::new(),
            apk_directory: String::new(),
            selected_apk_index: -1,
            selected_app_index: -1,
            apk_inspector: "Choose APK files or enter a directory path to scan.".to_string(),
            app_inspector: String::new(),
            install_status: String::new(),
            grant_permissions: true,
            allow_downgrade: false,
            skip_if_installed_same_or_newer: true,
            diagnostics_text: "Select a device and refresh diagnostics.".to_string(),
            console_text: String::new(),
            console_commands: String::new(),
            wireless_status: "Wireless debugging is managed by Android Developer options."
                .to_string(),
        }
    }

    fn selected_user(&self) -> User {
        self.package_users
            .get(self.selected_user_index)
            .copied()
            .unwrap_or_default()
    }

    fn visible_rows(&self) -> &[usize] {
        self.filtered_packages.as_slice()
    }

    fn selected_count(&self) -> usize {
        self.selected_packages
            .iter()
            .map(|(_, package_index)| *package_index)
            .collect::<HashSet<_>>()
            .len()
    }

    fn update_filters(&mut self) {
        self.selected_app_index = -1;
        self.app_inspector.clear();
        let Some(packages) = self.packages.get(self.selected_user_index) else {
            self.filtered_packages.clear();
            return;
        };

        let list_filter = parse_list(&self.list_filter);
        let state_filter = parse_state(&self.state_filter);
        let risk_filter = parse_removal(&self.risk_filter);
        let kind_filter = self.kind_filter.as_str();
        let query = self.search_query.to_lowercase();

        self.filtered_packages = packages
            .iter()
            .enumerate()
            .filter(|(_, package)| {
                (list_filter == UadList::All || package.uad_list == list_filter)
                    && (state_filter == PackageState::All || package.state == state_filter)
                    && (risk_filter == Removal::All || package.removal == risk_filter)
                    && (kind_filter == "All"
                        || (kind_filter == "System" && package.kind == PackageKind::System)
                        || (kind_filter == "User" && package.kind == PackageKind::User))
                    && (query.is_empty()
                        || package.display_name.to_lowercase().contains(&query)
                        || package.name.to_lowercase().contains(&query))
            })
            .map(|(index, _)| index)
            .collect();
    }

    fn set_selected(&mut self, package_index: usize, selected: bool) {
        let Some(device) = self.selected_device.as_ref() else {
            return;
        };
        let users = if self.device_settings.multi_user_mode {
            device
                .user_list
                .iter()
                .filter(|user| !user.protected)
                .map(|user| user.index)
                .collect::<Vec<_>>()
        } else {
            vec![self.selected_user_index]
        };
        let expert_mode = self.general.expert_mode;

        for user_index in users {
            if let Some(package) = self
                .packages
                .get_mut(user_index)
                .and_then(|packages| packages.get_mut(package_index))
            {
                if selected
                    && package.removal == Removal::Unsafe
                    && package.state == PackageState::Enabled
                    && !expert_mode
                {
                    package.selected = false;
                    self.selected_packages.remove(&(user_index, package_index));
                    continue;
                }
                package.selected = selected;
                if selected {
                    self.selected_packages.insert((user_index, package_index));
                } else {
                    self.selected_packages.remove(&(user_index, package_index));
                }
            }
        }
    }
}

fn empty_device_settings() -> DeviceSettings {
    DeviceSettings {
        device_id: String::new(),
        disable_mode: false,
        multi_user_mode: false,
        backup: BackupSettings::default(),
    }
}

fn device_settings_for(config: &Config, phone: &Phone) -> DeviceSettings {
    let mut settings = config
        .devices
        .iter()
        .find(|settings| settings.device_id == phone.adb_id)
        .cloned()
        .unwrap_or_else(|| DeviceSettings {
            device_id: phone.adb_id.clone(),
            disable_mode: false,
            multi_user_mode: phone.android_sdk > 21,
            backup: BackupSettings::default(),
        });

    let mut backups = list_available_backups(&BACKUP_DIR.join(phone.adb_id.clone()));
    backups.sort_by(|left, right| left.path.cmp(&right.path));
    settings.backup.selected = backups.last().cloned();
    settings.backup.backups = backups;
    settings.backup.users = phone.user_list.clone();
    settings.backup.selected_user = phone.user_list.first().copied();
    settings
}

fn parse_list(value: &str) -> UadList {
    match value {
        "aosp" => UadList::Aosp,
        "carrier" => UadList::Carrier,
        "google" => UadList::Google,
        "misc" => UadList::Misc,
        "oem" => UadList::Oem,
        "pending" => UadList::Pending,
        "unlisted" => UadList::Unlisted,
        _ => UadList::All,
    }
}

fn parse_state(value: &str) -> PackageState {
    match value {
        "Disabled" => PackageState::Disabled,
        "Uninstalled" => PackageState::Uninstalled,
        "All packages" => PackageState::All,
        _ => PackageState::Enabled,
    }
}

fn parse_removal(value: &str) -> Removal {
    match value {
        "Recommended" => Removal::Recommended,
        "Advanced" => Removal::Advanced,
        "Expert" => Removal::Expert,
        "Unsafe" => Removal::Unsafe,
        "Unlisted" => Removal::Unlisted,
        _ => Removal::All,
    }
}

fn action_label(package: &CorePackageRow, disable_mode: bool) -> String {
    match package.state {
        PackageState::Enabled if disable_mode => "Disable".to_string(),
        PackageState::Enabled => "Uninstall".to_string(),
        PackageState::Disabled => "Enable".to_string(),
        PackageState::Uninstalled => "Restore".to_string(),
        PackageState::All => "—".to_string(),
    }
}

fn render(ui: &MainWindow, state: &BackendState) {
    ui.set_reviewOpen(false);
    ui.global::<Theme>()
        .set_isLight(state.general.theme == "Light");
    ui.global::<Palette>()
        .set_color_scheme(if state.general.theme == "Light" {
            slint::private_unstable_api::re_exports::ColorScheme::Light
        } else {
            slint::private_unstable_api::re_exports::ColorScheme::Dark
        });
    let mut device_choices = state
        .devices
        .iter()
        .map(|phone| SharedString::from(format!("{} ({})", phone.model, phone.adb_id)))
        .collect::<Vec<_>>();
    let current_device = state
        .selected_device
        .as_ref()
        .map(|phone| format!("{} ({})", phone.model, phone.adb_id))
        .unwrap_or_else(|| "No devices/emulators found".to_string());
    let selected_device_index = state
        .selected_device
        .as_ref()
        .and_then(|selected| {
            state
                .devices
                .iter()
                .position(|phone| phone.adb_id == selected.adb_id)
        })
        .map(|index| index as i32);

    let selected_device_index = if let Some(index) = selected_device_index {
        index
    } else {
        device_choices.push(SharedString::from("No devices/emulators found"));
        device_choices.len() as i32 - 1
    };

    ui.set_deviceChoices(ModelRc::new(VecModel::from(device_choices)));
    ui.set_currentDevice(current_device.into());
    ui.set_currentDeviceIndex(selected_device_index);
    ui.set_searchQuery(state.search_query.clone().into());
    ui.set_listFilter(state.list_filter.clone().into());
    ui.set_stateFilter(state.state_filter.clone().into());
    ui.set_riskFilter(state.risk_filter.clone().into());
    ui.set_kindFilter(state.kind_filter.clone().into());
    ui.set_currentView(state.current_view.clone().into());
    ui.set_status(state.status.clone().into());
    ui.set_selectedCount(state.selected_count() as i32);
    ui.set_backupSelectedCount(
        state
            .selected_packages
            .iter()
            .filter(|(user, _)| *user == state.selected_user_index)
            .count() as i32,
    );
    ui.set_backupDestination(
        if state.backup_destination.is_empty() {
            "Choose a folder"
        } else {
            &state.backup_destination
        }
        .into(),
    );
    ui.set_theme(state.general.theme.clone().into());
    ui.set_expertMode(state.general.expert_mode);
    ui.set_disableMode(state.device_settings.disable_mode);
    ui.set_multiUserMode(state.device_settings.multi_user_mode);
    ui.set_selectedUserIndex(state.selected_user_index as i32);

    let users = state
        .package_users
        .iter()
        .map(|user| SharedString::from(user.to_string()))
        .collect::<Vec<_>>();
    ui.set_users(ModelRc::new(VecModel::from(users)));
    ui.set_apkDirectory(state.apk_directory.clone().into());
    ui.set_selectedApkIndex(state.selected_apk_index);
    ui.set_selectedAppIndex(state.selected_app_index);
    ui.set_apkInspector(state.apk_inspector.clone().into());
    ui.set_appInspector(state.app_inspector.clone().into());
    ui.set_installStatus(state.install_status.clone().into());
    ui.set_grantPermissions(state.grant_permissions);
    ui.set_allowDowngrade(state.allow_downgrade);
    ui.set_skipIfInstalledSameOrNewer(state.skip_if_installed_same_or_newer);
    ui.set_diagnosticsText(state.diagnostics_text.clone().into());
    ui.set_consoleText(state.console_text.clone().into());
    ui.set_wirelessStatus(state.wireless_status.clone().into());

    let apk_rows = state
        .apk_previews
        .iter()
        .map(|apk| ApkFileRow {
            file_name: apk.file_name.clone().into(),
            path: apk.primary_path.display().to_string().into(),
            package_id: apk.package_id.clone().into(),
            version: apk.version_name.clone().into(),
            size: apk.file_size().into(),
            split: if apk.is_split_bundle() {
                "Split bundle"
            } else {
                "Single APK"
            }
            .into(),
            permissions: apk.permissions.len().to_string().into(),
            architecture: "Unknown".into(),
            target_sdk: apk.target_sdk.clone().into(),
            icon: apk
                .icon_path
                .as_ref()
                .and_then(|path| slint::Image::load_from_path(path).ok())
                .unwrap_or_default(),
            selected: apk.selected,
        })
        .collect::<Vec<_>>();
    ui.set_apkRows(ModelRc::new(VecModel::from(apk_rows)));
    ui.set_selectedApkCount(state.apk_previews.iter().filter(|apk| apk.selected).count() as i32);

    let rows = state
        .visible_rows()
        .iter()
        .filter_map(|index| {
            let package = state.packages.get(state.selected_user_index)?.get(*index)?;
            let icon = package
                .icon_path
                .as_ref()
                .and_then(|path| slint::Image::load_from_path(path).ok())
                .unwrap_or_default();
            Some(PackageRow {
                label: package.display_name.clone().into(),
                package_id: package.name.clone().into(),
                description: package.description.clone().into(),
                status: package.state.to_string().into(),
                action_label: action_label(package, state.device_settings.disable_mode).into(),
                risk: package.removal.to_string().into(),
                kind: match package.kind {
                    PackageKind::System => "System",
                    PackageKind::User => "User",
                }
                .into(),
                icon,
                selected: package.selected,
            })
        })
        .collect::<Vec<_>>();
    ui.set_appRows(ModelRc::new(VecModel::from(rows)));
}

fn render_selection(weak: &Weak<MainWindow>, state: &BackendState) {
    let Some(ui) = weak.upgrade() else {
        return;
    };
    let model = ui.get_appRows();
    if let Some(model) = model.as_any().downcast_ref::<VecModel<PackageRow>>() {
        if let Some(packages) = state.packages.get(state.selected_user_index) {
            for (visible, &index) in state.visible_rows().iter().enumerate() {
                if let Some(mut row) = model.row_data(visible) {
                    let selected = packages[index].selected;
                    if row.selected != selected {
                        row.selected = selected;
                        model.set_row_data(visible, row);
                    }
                }
            }
        }
    }
    ui.set_status(state.status.clone().into());
    ui.set_selectedCount(state.selected_count() as i32);
    ui.set_backupSelectedCount(
        state
            .selected_packages
            .iter()
            .filter(|(user, _)| *user == state.selected_user_index)
            .count() as i32,
    );
}
fn render_weak(weak: &Weak<MainWindow>, state: &Arc<Mutex<BackendState>>) {
    if let Some(ui) = weak.upgrade() {
        let state = state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        render(&ui, &state);
    }
}

fn render_locked(weak: &Weak<MainWindow>, state: &BackendState) {
    if let Some(ui) = weak.upgrade() {
        render(&ui, state);
    }
}

fn spawn_worker<ResultType, Work, Complete>(
    weak: Weak<MainWindow>,
    state: Arc<Mutex<BackendState>>,
    work: Work,
    complete: Complete,
) where
    ResultType: Send + 'static,
    Work: FnOnce() -> ResultType + Send + 'static,
    Complete: FnOnce(&MainWindow, &mut BackendState, ResultType) + Send + 'static,
{
    thread::spawn(move || {
        let result = work();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                let mut state = state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                complete(&ui, &mut state, result);
                render(&ui, &state);
            }
        });
    });
}

fn package_data(phone: &Phone, uad_lists: &HashMap<String, Package>) -> Vec<Vec<CorePackageRow>> {
    let metadata: HashMap<String, AppMetadata> = fetch_app_metadata();
    if phone.user_list.len() <= 1 {
        vec![fetch_packages(uad_lists, None, &metadata)]
    } else {
        phone
            .user_list
            .iter()
            .map(|user| fetch_packages(uad_lists, Some(user), &metadata))
            .collect()
    }
}

fn load_selected_device(weak: Weak<MainWindow>, state: Arc<Mutex<BackendState>>, phone: Phone) {
    {
        let mut state_guard = state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state_guard.selected_device = Some(phone.clone());
        state_guard.device_settings = device_settings_for(&state_guard.config, &phone);
        state_guard.package_users = if phone.user_list.is_empty() {
            vec![User::default()]
        } else {
            phone.user_list.clone()
        };
        state_guard.selected_user_index = 0;
        state_guard.packages.clear();
        state_guard.filtered_packages.clear();
        state_guard.selected_packages.clear();
        state_guard.selected_packages.clear();
        state_guard.status = format!("Loading packages from {}…", phone.model);
    }
    render_weak(&weak, &state);

    let uad_lists = state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .uad_lists
        .clone();
    let phone_model = phone.model.clone();
    let phone_id = phone.adb_id.clone();
    spawn_worker(
        weak.clone(),
        state.clone(),
        move || {
            let _adb_guard = ADB_COMMAND_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::env::set_var("ANDROID_SERIAL", &phone.adb_id);
            package_data(&phone, &uad_lists)
        },
        move |_, state, packages| {
            if state
                .selected_device
                .as_ref()
                .is_none_or(|selected| selected.adb_id != phone_id)
            {
                return;
            }
            state.packages = packages;
            state.selected_user_index = 0;
            state.update_filters();
            state.status = format!("Connected to {phone_model}");
        },
    );
}

fn begin_refresh(
    weak: Weak<MainWindow>,
    state: Arc<Mutex<BackendState>>,
    logcat: Arc<Mutex<LogcatCapture>>,
) {
    {
        let mut state_guard = state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state_guard.status = "Looking for Android devices…".to_string();
    }
    render_weak(&weak, &state);

    spawn_worker(
        weak,
        state.clone(),
        move || {
            let devices = {
                let _adb_guard = ADB_COMMAND_LOCK
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                block_on(get_devices_list())
            };

            let (uad_lists, list_status) = if devices.is_empty() {
                (HashMap::new(), "No ADB devices found".to_string())
            } else {
                let (loaded, _) = load_debloat_lists(true);
                match loaded {
                    Ok(lists) => (lists, "Connected".to_string()),
                    Err(lists) => (
                        lists,
                        "Offline mode: using bundled package list".to_string(),
                    ),
                }
            };

            let selected = devices.first().cloned();
            let packages = selected.as_ref().map_or_else(Vec::new, |phone| {
                let _adb_guard = ADB_COMMAND_LOCK
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                std::env::set_var("ANDROID_SERIAL", &phone.adb_id);
                package_data(phone, &uad_lists)
            });
            (devices, selected, uad_lists, packages, list_status)
        },
        move |_, state, (devices, selected, uad_lists, packages, list_status)| {
            state.devices = devices;
            state.selected_device = selected;
            logcat
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .restart(state.selected_device.as_ref());
            state.uad_lists = uad_lists;
            state.packages = packages;
            state.selected_packages.clear();
            state.selected_user_index = 0;
            if let Some(phone) = state.selected_device.as_ref() {
                state.device_settings = device_settings_for(&state.config, phone);
                state.package_users = if phone.user_list.is_empty() {
                    vec![User::default()]
                } else {
                    phone.user_list.clone()
                };
                state.status = list_status;
                state.update_filters();
            } else {
                state.device_settings = empty_device_settings();
                state.package_users = vec![User::default()];
                state.filtered_packages.clear();
                state.status = "No Android device detected. Connect one and refresh.".to_string();
            }
        },
    );
}

fn save_settings(state: &BackendState) {
    let device_id = state
        .selected_device
        .as_ref()
        .map_or(state.device_settings.device_id.as_str(), |phone| {
            phone.adb_id.as_str()
        });
    Config::save_changes(&state.general, &state.device_settings, device_id);
}

fn action_targets(
    phone: &Phone,
    packages: &[Vec<CorePackageRow>],
    selected: &HashSet<(usize, usize)>,
    settings: &DeviceSettings,
    general: &GeneralSettings,
) -> Result<Vec<(usize, usize, Vec<String>, String)>, String> {
    let mut targets = Vec::new();
    if settings.multi_user_mode {
        let mut selected_indices = selected
            .iter()
            .map(|(_, package_index)| *package_index)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        selected_indices.sort_unstable();
        for package_index in selected_indices {
            let Some(source) = packages
                .get(
                    selected
                        .iter()
                        .find(|(_, index)| *index == package_index)
                        .map_or(0, |(user, _)| *user),
                )
                .and_then(|rows| rows.get(package_index))
            else {
                continue;
            };
            let wanted = source.state.opposite(settings.disable_mode);
            for user in phone.user_list.iter().filter(|user| !user.protected) {
                let Some(row) = packages
                    .get(user.index)
                    .and_then(|rows| rows.get(package_index))
                else {
                    continue;
                };
                if row.removal == Removal::Unsafe
                    && row.state == PackageState::Enabled
                    && !general.expert_mode
                {
                    return Err(format!(
                        "{} is marked unsafe. Enable expert mode before changing it.",
                        row.display_name
                    ));
                }
                let commands = apply_pkg_state_commands(
                    &CorePackage {
                        name: row.name.clone(),
                        state: row.state,
                    },
                    wanted,
                    user,
                    phone,
                );
                targets.push((user.index, package_index, commands, row.removal.to_string()));
            }
        }
    } else {
        let mut selected = selected.iter().copied().collect::<Vec<_>>();
        selected.sort_unstable();
        for (user_index, package_index) in selected {
            let Some(row) = packages
                .get(user_index)
                .and_then(|rows| rows.get(package_index))
            else {
                continue;
            };
            if row.removal == Removal::Unsafe
                && row.state == PackageState::Enabled
                && !general.expert_mode
            {
                return Err(format!(
                    "{} is marked unsafe. Enable expert mode before changing it.",
                    row.display_name
                ));
            }
            let user = phone
                .user_list
                .get(user_index)
                .copied()
                .unwrap_or_else(|| User {
                    id: 0,
                    index: 0,
                    protected: false,
                });
            let commands = apply_pkg_state_commands(
                &CorePackage {
                    name: row.name.clone(),
                    state: row.state,
                },
                row.state.opposite(settings.disable_mode),
                &user,
                phone,
            );
            targets.push((user_index, package_index, commands, row.removal.to_string()));
        }
    }
    Ok(targets)
}

fn execute_package_targets(
    targets: Vec<(usize, usize, Vec<String>, String)>,
) -> Result<(), String> {
    for (user_index, package_index, commands, removal) in targets {
        for command in commands {
            let context = CommandType::PackageManager(PackageInfo {
                i_user: user_index,
                index: package_index,
                removal: removal.clone(),
            });
            if block_on(crate::core::sync::perform_adb_commands(command, context)).is_err() {
                return Err("An ADB package action failed. Check the log for details.".to_string());
            }
        }
    }
    Ok(())
}

fn clear_visible_selection(state: &mut BackendState) {
    let visible = state.filtered_packages.clone();
    for package_index in visible {
        let user_indices = if state.device_settings.multi_user_mode {
            state
                .selected_device
                .as_ref()
                .map(|phone| {
                    phone
                        .user_list
                        .iter()
                        .filter(|user| !user.protected)
                        .map(|user| user.index)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_else(|| vec![state.selected_user_index])
        } else {
            vec![state.selected_user_index]
        };
        for user_index in user_indices {
            if let Some(row) = state
                .packages
                .get_mut(user_index)
                .and_then(|rows| rows.get_mut(package_index))
            {
                row.selected = false;
            }
            state.selected_packages.remove(&(user_index, package_index));
        }
    }
}

fn register_callbacks(
    ui: &MainWindow,
    state: Arc<Mutex<BackendState>>,
) -> Arc<Mutex<LogcatCapture>> {
    let weak = ui.as_weak();
    let logcat = Arc::new(Mutex::new(LogcatCapture::new()));
    let timer_logcat = logcat.clone();
    let timer_state = state.clone();
    let timer_weak = weak.clone();
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(500), move || {
        let live_logcat = timer_logcat
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .poll();
        let Some(ui) = timer_weak.upgrade() else {
            return;
        };
        let mut state = timer_state.lock().unwrap_or_else(|p| p.into_inner());
        if state.current_view != "Console" {
            return;
        }
        let text = combine_console_output(&state.console_commands, &live_logcat);
        if text != state.console_text {
            state.console_text = text;
            ui.set_consoleText(state.console_text.clone().into());
        }
    });
    {
        let weak = weak.clone();
        let state = state.clone();
        let refresh_logcat = logcat.clone();
        ui.on_refresh(move || begin_refresh(weak.clone(), state.clone(), refresh_logcat.clone()));
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_reboot(move || {
            let phone = {
                let mut state = state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.status = "Sending reboot command…".to_string();
                state.selected_device.clone()
            };
            render_weak(&weak, &state);
            let Some(phone) = phone else {
                return;
            };
            spawn_worker(
                weak.clone(),
                state.clone(),
                move || {
                    let _adb_guard = ADB_COMMAND_LOCK
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    std::env::set_var("ANDROID_SERIAL", &phone.adb_id);
                    crate::core::sync::adb_shell_command(true, "reboot")
                },
                move |_, state, result| {
                    state.status = result.map_or_else(
                        |error| format!("Reboot failed: {error}"),
                        |_| "Reboot command sent".to_string(),
                    );
                },
            );
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        let logcat = logcat.clone();
        ui.on_select_device(move |choice| {
            let choice = choice.to_string();
            let selected = {
                let state_guard = state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state_guard
                    .devices
                    .iter()
                    .find(|phone| format!("{} ({})", phone.model, phone.adb_id) == choice)
                    .cloned()
            };
            if let Some(phone) = selected {
                logcat
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .restart(Some(&phone));
                load_selected_device(weak.clone(), state.clone(), phone);
            }
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_search_changed(move |value| {
            let mut state = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.search_query = value.to_string();
            state.update_filters();
            render_locked(&weak, &state);
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_state_filter_changed(move |value| {
            let mut state = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.state_filter = value.to_string();
            state.update_filters();
            render_locked(&weak, &state);
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_risk_filter_changed(move |value| {
            let mut state = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.risk_filter = value.to_string();
            state.update_filters();
            render_locked(&weak, &state);
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_list_filter_changed(move |value| {
            let mut state = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.list_filter = value.to_string();
            state.update_filters();
            render_locked(&weak, &state);
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_toggle_selected(move |visible_index, selected| {
            let mut state_guard = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(package_index) = state_guard
                .filtered_packages
                .get(visible_index as usize)
                .copied()
            else {
                return;
            };
            state_guard.set_selected(package_index, selected);
            if !selected {
                state_guard.status = "Selection updated".to_string();
            } else if state_guard
                .packages
                .get(state_guard.selected_user_index)
                .and_then(|rows| rows.get(package_index))
                .is_some_and(|row| {
                    row.removal == Removal::Unsafe
                        && row.state == PackageState::Enabled
                        && !state_guard.general.expert_mode
                })
            {
                state_guard.status = "Enable expert mode to select unsafe packages".to_string();
            }
            render_selection(&weak, &state_guard);
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_package_selected(move |visible_index| {
            let mut state_guard = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state_guard.selected_app_index = -1;
            state_guard.app_inspector.clear();
            if let Some(package_index) = state_guard
                .filtered_packages
                .get(visible_index as usize)
                .copied()
            {
                if let Some((display_name, package_name, description, package_state, removal)) =
                    state_guard
                        .packages
                        .get(state_guard.selected_user_index)
                        .and_then(|rows| rows.get(package_index))
                        .map(|package| {
                            (
                                package.display_name.clone(),
                                package.name.clone(),
                                package.description.clone(),
                                package.state,
                                package.removal,
                            )
                        })
                {
                    state_guard.selected_app_index = visible_index;
                    state_guard.app_inspector = format!(
                        "{}\n{}\n{}\nState: {} · Risk: {}",
                        display_name, package_name, description, package_state, removal
                    );
                }
            }
            if let Some(ui) = weak.upgrade() {
                ui.set_selectedAppIndex(state_guard.selected_app_index);
                ui.set_appInspector(state_guard.app_inspector.clone().into());
            }
        });
    }
    for (callback, operation, label) in [
        (
            "clear_data",
            PackageOperation::ClearData,
            "Clearing app data",
        ),
        ("force_stop", PackageOperation::ForceStop, "Force stopping"),
        (
            "reinstall_existing",
            PackageOperation::ReinstallExisting,
            "Reinstalling existing app",
        ),
    ] {
        let _ = callback;
        let weak = weak.clone();
        let state = state.clone();
        let operation = operation;
        let label = label.to_string();
        match operation {
            PackageOperation::ClearData => ui.on_clear_data({
                let weak = weak.clone();
                let state = state.clone();
                let label = label.clone();
                move |index| {
                    run_single_package_operation(
                        weak.clone(),
                        state.clone(),
                        index,
                        PackageOperation::ClearData,
                        label.clone(),
                    )
                }
            }),
            PackageOperation::ForceStop => ui.on_force_stop({
                let weak = weak.clone();
                let state = state.clone();
                let label = label.clone();
                move |index| {
                    run_single_package_operation(
                        weak.clone(),
                        state.clone(),
                        index,
                        PackageOperation::ForceStop,
                        label.clone(),
                    )
                }
            }),
            PackageOperation::ReinstallExisting => ui.on_reinstall_existing({
                move |index| {
                    run_single_package_operation(
                        weak.clone(),
                        state.clone(),
                        index,
                        PackageOperation::ReinstallExisting,
                        label.clone(),
                    )
                }
            }),
            _ => {}
        }
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_package_action(move |visible_index| {
            let job = {
                let mut state_guard = state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let Some(package_index) = state_guard
                    .filtered_packages
                    .get(visible_index as usize)
                    .copied()
                else {
                    return;
                };
                let user_index = state_guard.selected_user_index;
                let Some(row) = state_guard
                    .packages
                    .get(user_index)
                    .and_then(|rows| rows.get(package_index))
                    .cloned()
                else {
                    return;
                };
                if row.removal == Removal::Unsafe
                    && row.state == PackageState::Enabled
                    && !state_guard.general.expert_mode
                {
                    state_guard.status =
                        "Enable expert mode before changing this unsafe package".to_string();
                    render_locked(&weak, &state_guard);
                    return;
                }
                state_guard.status = format!("Applying action to {}…", row.display_name);
                let phone = state_guard.selected_device.clone();
                let packages = state_guard.packages.clone();
                let selected = HashSet::from([(user_index, package_index)]);
                let device_settings = state_guard.device_settings.clone();
                let general = state_guard.general.clone();
                let uad_lists = state_guard.uad_lists.clone();
                (
                    phone,
                    packages,
                    selected,
                    device_settings,
                    general,
                    uad_lists,
                )
            };
            render_weak(&weak, &state);
            let (phone, packages, selected, device_settings, general, uad_lists) = job;
            let Some(phone) = phone else {
                return;
            };
            let phone_id = phone.adb_id.clone();
            spawn_worker(
                weak.clone(),
                state.clone(),
                move || {
                    let _adb_guard = ADB_COMMAND_LOCK
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    std::env::set_var("ANDROID_SERIAL", &phone.adb_id);
                    let targets =
                        action_targets(&phone, &packages, &selected, &device_settings, &general)?;
                    execute_package_targets(targets)?;
                    Ok(package_data(&phone, &uad_lists))
                },
                move |_, state, result: Result<Vec<Vec<CorePackageRow>>, String>| match result {
                    _ if state
                        .selected_device
                        .as_ref()
                        .is_none_or(|selected| selected.adb_id != phone_id) => {}
                    Ok(packages) => {
                        state.packages = packages;
                        state.selected_packages.clear();
                        state.update_filters();
                        state.status = "Package state updated".to_string();
                    }
                    Err(error) => state.status = error,
                },
            );
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_review_selection(move || {
            let mut state = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.status = format!("Reviewing {} selected app(s)", state.selected_count());
            if let Some(ui) = weak.upgrade() {
                let Some(phone) = state.selected_device.as_ref() else {
                    return;
                };
                let targets = action_targets(
                    phone,
                    &state.packages,
                    &state.selected_packages,
                    &state.device_settings,
                    &state.general,
                );
                match targets {
                    Ok(targets) => {
                        let rows = targets
                            .into_iter()
                            .filter(|(_, _, commands, _)| !commands.is_empty())
                            .map(|(user, index, commands, risk)| {
                                let app = &state.packages[user][index];
                                let user_id =
                                    state.package_users.get(user).map_or(0, |user| user.id);
                                let action = commands
                                    .iter()
                                    .map(|command| {
                                        if command.contains("install-existing") {
                                            "Restore"
                                        } else if command.contains("pm uninstall") {
                                            "Uninstall"
                                        } else if command.contains("pm disable") {
                                            "Disable"
                                        } else if command.contains("pm enable") {
                                            "Enable"
                                        } else if command.contains("pm clear") {
                                            "Clear data"
                                        } else if command.contains("force-stop") {
                                            "Force stop"
                                        } else {
                                            command.as_str()
                                        }
                                    })
                                    .collect::<Vec<_>>()
                                    .join(", ");
                                SharedString::from(format!(
                                    "{}  ·  {}\n{}  ·  User {}  ·  {}",
                                    app.display_name, risk, app.name, user_id, action
                                ))
                            })
                            .collect::<Vec<_>>();
                        if rows.is_empty() {
                            state.status = "No package changes to apply".into();
                        } else {
                            ui.set_reviewRows(ModelRc::new(VecModel::from(rows)));
                            ui.set_reviewOpen(true);
                        }
                    }
                    Err(error) => state.status = error,
                }
                render_selection(&weak, &state);
            }
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_cancel_selection(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_reviewOpen(false);
            }
            render_weak(&weak, &state);
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_confirm_selection(move || {
            let (phone, packages, selected, device_settings, general, uad_lists) = {
                let mut state = state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(ui) = weak.upgrade() {
                    ui.set_reviewOpen(false);
                }
                state.status = "Applying reviewed package actions…".to_string();
                (
                    state.selected_device.clone(),
                    state.packages.clone(),
                    state.selected_packages.clone(),
                    state.device_settings.clone(),
                    state.general.clone(),
                    state.uad_lists.clone(),
                )
            };
            render_weak(&weak, &state);
            let Some(phone) = phone else {
                return;
            };
            spawn_worker(
                weak.clone(),
                state.clone(),
                move || {
                    let _adb_guard = ADB_COMMAND_LOCK
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    std::env::set_var("ANDROID_SERIAL", &phone.adb_id);
                    let targets =
                        action_targets(&phone, &packages, &selected, &device_settings, &general)?;
                    execute_package_targets(targets)?;
                    Ok(package_data(&phone, &uad_lists))
                },
                move |_, state, result: Result<Vec<Vec<CorePackageRow>>, String>| match result {
                    Ok(packages) => {
                        state.packages = packages;
                        state.selected_packages.clear();
                        state.update_filters();
                        state.status = "Selected package actions completed".to_string();
                    }
                    Err(error) => state.status = error,
                },
            );
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_select_all(move || {
            let mut state_guard = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let visible = state_guard.filtered_packages.clone();
            for package_index in visible {
                state_guard.set_selected(package_index, true);
            }
            render_selection(&weak, &state_guard);
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_clear_selection(move || {
            let mut state_guard = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            clear_visible_selection(&mut state_guard);
            render_selection(&weak, &state_guard);
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_page_changed(move |view| {
            let mut state_guard = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state_guard.current_view = view.to_string();
            render_locked(&weak, &state_guard);
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_theme_changed(move |theme| {
            let mut state_guard = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state_guard.general.theme = theme.to_string();
            save_settings(&state_guard);
            render_locked(&weak, &state_guard);
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_expert_mode_changed(move |enabled| {
            let mut state_guard = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state_guard.general.expert_mode = enabled;
            save_settings(&state_guard);
            render_locked(&weak, &state_guard);
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_disable_mode_changed(move |enabled| {
            let mut state_guard = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let sdk = state_guard
                .selected_device
                .as_ref()
                .map_or(0, |phone| phone.android_sdk);
            if enabled && sdk < 23 {
                state_guard.status = "Disable mode requires Android 6.0 or newer".to_string();
            } else {
                state_guard.device_settings.disable_mode = enabled;
                save_settings(&state_guard);
            }
            render_locked(&weak, &state_guard);
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_multi_user_mode_changed(move |enabled| {
            let mut state_guard = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state_guard.device_settings.multi_user_mode = enabled;
            if enabled {
                let selected_indices = state_guard
                    .selected_packages
                    .iter()
                    .map(|(_, package_index)| *package_index)
                    .collect::<HashSet<_>>();
                for package_index in selected_indices {
                    state_guard.set_selected(package_index, true);
                }
            }
            save_settings(&state_guard);
            render_locked(&weak, &state_guard);
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_user_selected(move |value| {
            let user_id = value
                .to_string()
                .strip_prefix("user ")
                .and_then(|value| value.parse::<u16>().ok());
            let mut state_guard = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(index) = user_id.and_then(|id| {
                state_guard
                    .package_users
                    .iter()
                    .position(|user| user.id == id)
            }) {
                let selected_user = state_guard.package_users.get(index).copied();
                state_guard.selected_user_index = index;
                state_guard.device_settings.backup.selected_user = selected_user;
                state_guard.update_filters();
            }
            render_locked(&weak, &state_guard);
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_choose_app_backup_folder(move || {
            if let Some(path) = rfd::FileDialog::new()
                .set_title("Choose APK export folder")
                .pick_folder()
            {
                let mut s = state.lock().unwrap_or_else(|p| p.into_inner());
                s.backup_destination = path.display().to_string();
                s.status = "APK export destination selected".into();
                render_locked(&weak, &s);
            }
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_export_installed_list(move || {
            let (phone, user_id, packages) = {
                let mut state = state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.status = "Exporting installed app list…".into();
                (
                    state.selected_device.clone(),
                    state.selected_user().id,
                    state
                        .packages
                        .get(state.selected_user_index)
                        .cloned()
                        .unwrap_or_default(),
                )
            };
            render_weak(&weak, &state);
            let Some(phone) = phone else {
                let mut state = state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.status = "Connect an Android device before exporting its app list".into();
                render_locked(&weak, &state);
                return;
            };
            let Some(path) = rfd::FileDialog::new()
                .set_title("Export installed apps")
                .set_file_name("installed-apps.csv")
                .add_filter("CSV", &["csv"])
                .save_file()
            else {
                let mut state = state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.status = "App list export cancelled".into();
                render_locked(&weak, &state);
                return;
            };
            spawn_worker(
                weak.clone(),
                state.clone(),
                move || {
                    let _adb_guard = ADB_COMMAND_LOCK
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    std::env::set_var("ANDROID_SERIAL", &phone.adb_id);
                    export_installed_app_list(&path, user_id, &packages).map(|count| (count, path))
                },
                move |_, state, result| {
                    state.status = result.map_or_else(
                        |error| format!("App list export failed: {error}"),
                        |(count, path)| {
                            format!("Exported {count} installed apps to {}", path.display())
                        },
                    );
                },
            );
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_backup_apps(move || {
            let (phone, user_id, selected, destination) = {
                let mut s = state.lock().unwrap_or_else(|p| p.into_inner());
                s.status = "Exporting selected app APKs and splits…".into();
                let phone = s.selected_device.clone();
                let user_id = s.selected_user().id;
                let selected = s
                    .selected_packages
                    .iter()
                    .filter_map(|(user, index)| {
                        if *user != s.selected_user_index {
                            return None;
                        }
                        let row = s.packages.get(*user)?.get(*index)?;
                        Some(AppBackupRequest {
                            package: row.name.clone(),
                            label: row.display_name.clone(),
                            is_system: row.kind == PackageKind::System,
                        })
                    })
                    .collect::<Vec<_>>();
                (
                    phone,
                    user_id,
                    selected,
                    PathBuf::from(&s.backup_destination),
                )
            };
            render_weak(&weak, &state);
            let Some(phone) = phone else {
                return;
            };
            spawn_worker(
                weak.clone(),
                state.clone(),
                move || {
                    let _guard = ADB_COMMAND_LOCK.lock().unwrap_or_else(|p| p.into_inner());
                    block_on(backup_selected_apks(phone, user_id, selected, destination))
                },
                move |_, s, result| {
                    s.status = result.unwrap_or_else(|error| error);
                },
            );
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_restore_apps(move || {
            let (phone, user_id, lists, source_dir) = {
                let mut state = state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.status = "Restoring APKs…".to_string();
                (
                    state.selected_device.clone(),
                    state.selected_user().id,
                    state.uad_lists.clone(),
                    PathBuf::from(&state.backup_destination),
                )
            };
            render_weak(&weak, &state);
            let Some(phone) = phone else {
                return;
            };
            spawn_worker(
                weak.clone(),
                state.clone(),
                move || {
                    let _adb_guard = ADB_COMMAND_LOCK
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    std::env::set_var("ANDROID_SERIAL", &phone.adb_id);
                    let result =
                        block_on(restore_selected_apks(phone.clone(), user_id, source_dir));
                    let packages = package_data(&phone, &lists);
                    (result, packages)
                },
                move |_, state, (result, packages)| {
                    state.status = result.unwrap_or_else(|error| error);
                    state.packages = packages;
                    state.update_filters();
                },
            );
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_open_backup_folder(move || {
            let (phone, destination) = {
                let s = state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                (s.selected_device.clone(), s.backup_destination.clone())
            };
            if let Some(phone) = phone {
                let folder = if destination.is_empty() {
                    app_backup_directory(&phone)
                } else {
                    PathBuf::from(destination)
                };
                thread::spawn(move || open_url(folder));
            }
            render_weak(&weak, &state);
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_backup_state(move || {
            let (phone, users, packages) = {
                let mut state = state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.status = "Saving device package state…".to_string();
                (
                    state.selected_device.clone(),
                    state.package_users.clone(),
                    state.packages.clone(),
                )
            };
            render_weak(&weak, &state);
            let Some(phone) = phone else {
                return;
            };
            spawn_worker(
                weak.clone(),
                state.clone(),
                move || block_on(backup_phone(users, phone.adb_id, packages)),
                move |_, state, result| {
                    state.status = result.map_or_else(
                        |error| format!("Device-state backup failed: {error}"),
                        |_| "Device-state backup saved".to_string(),
                    );
                },
            );
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_restore_state(move || {
            let (phone, mut device_settings, packages, lists) = {
                let mut state = state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.status = "Restoring device package state…".to_string();
                (
                    state.selected_device.clone(),
                    state.device_settings.clone(),
                    state.packages.clone(),
                    state.uad_lists.clone(),
                )
            };
            render_weak(&weak, &state);
            let Some(phone) = phone else {
                return;
            };
            let mut backups = list_available_backups(&BACKUP_DIR.join(phone.adb_id.clone()));
            backups.sort_by(|left, right| left.path.cmp(&right.path));
            device_settings.backup.backups = backups.clone();
            device_settings.backup.selected = backups.last().cloned();
            device_settings.backup.selected_user = phone.user_list.first().copied();
            if device_settings.backup.selected.is_none() {
                state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .status = "No device-state backup found".to_string();
                render_weak(&weak, &state);
                return;
            }
            spawn_worker(
                weak.clone(),
                state.clone(),
                move || {
                    let _adb_guard = ADB_COMMAND_LOCK
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    std::env::set_var("ANDROID_SERIAL", &phone.adb_id);
                    let result = restore_backup(&phone, &packages, &device_settings)
                        .and_then(|actions| execute_backup_actions(actions));
                    let packages = package_data(&phone, &lists);
                    (result, packages)
                },
                move |_, state, (result, packages)| {
                    state.packages = packages;
                    state.selected_packages.clear();
                    state.update_filters();
                    state.status = result.map_or_else(
                        |error| format!("Device-state restore failed: {error}"),
                        |_| "Device state restored".to_string(),
                    );
                },
            );
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_kind_filter_changed(move |value| {
            let mut s = state.lock().unwrap_or_else(|p| p.into_inner());
            s.kind_filter = value.to_string();
            s.update_filters();
            render_locked(&weak, &s);
        });
    }
    {
        let weak = weak.clone();
        ui.on_choose_apk_files(move || {
            if let Some(paths) = rfd::FileDialog::new()
                .add_filter("Android packages", &["apk"])
                .pick_files()
            {
                let joined = paths
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(";");
                if let Some(ui) = weak.upgrade() {
                    ui.invoke_scan_apk_directory(joined.into());
                }
            }
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_browse_apk_directory(move || {
            if let Some(path) = rfd::FileDialog::new().pick_folder() {
                if let Some(ui) = weak.upgrade() {
                    ui.invoke_scan_apk_directory(path.display().to_string().into());
                }
            } else {
                let mut s = state.lock().unwrap_or_else(|p| p.into_inner());
                s.install_status = "Folder selection cancelled".into();
                render_locked(&weak, &s);
            }
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_scan_apk_directory(move |value| {
            let paths = value
                .to_string()
                .split(';')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(PathBuf::from)
                .collect::<Vec<_>>();
            {
                let mut s = state.lock().unwrap_or_else(|p| p.into_inner());
                s.apk_directory = value.to_string();
                s.install_status = "Scanning APKs…".into();
            }
            render_weak(&weak, &state);
            let weak2 = weak.clone();
            let state2 = state.clone();
            thread::spawn(move || {
                let result = scan_apk_paths(&paths);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak2.upgrade() {
                        let mut s = state2.lock().unwrap_or_else(|p| p.into_inner());
                        match result {
                            Ok(apks) => {
                                s.apk_previews = apks;
                                s.install_status =
                                    format!("Found {} install candidate(s)", s.apk_previews.len());
                            }
                            Err(e) => s.install_status = e,
                        }
                        render(&ui, &s);
                    }
                });
            });
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_apk_selected(move |index| {
            let mut s = state.lock().unwrap_or_else(|p| p.into_inner());
            s.selected_apk_index = index;
            if let Some(apk) = s.apk_previews.get(index as usize) {
                s.apk_inspector = format!(
                    "{} ({})\n{}\nVersion {} · target SDK {}\nPermissions: {}\n{}",
                    apk.label,
                    apk.package_id,
                    apk.primary_path.display(),
                    apk.version_name,
                    apk.target_sdk,
                    apk.permissions.len(),
                    apk.permissions.join("\n")
                );
            }
            render_locked(&weak, &s);
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_apk_selection_changed(move |index, selected| {
            let mut s = state.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(apk) = s.apk_previews.get_mut(index as usize) {
                apk.selected = selected;
            }
            render_locked(&weak, &s);
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_install_option_changed(move |option, value| {
            let mut s = state.lock().unwrap_or_else(|p| p.into_inner());
            match option.as_str() {
                "grant_permissions" => s.grant_permissions = value,
                "allow_downgrade" => s.allow_downgrade = value,
                "skip_if_installed_same_or_newer" => s.skip_if_installed_same_or_newer = value,
                _ => {}
            }
            render_locked(&weak, &s);
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_install_selected_apks(move || {
            let (phone, user, previews, options) = {
                let mut s = state.lock().unwrap_or_else(|p| p.into_inner());
                s.install_status = "Installing selected APKs…".into();
                (
                    s.selected_device.clone(),
                    s.selected_user().id,
                    s.apk_previews.clone(),
                    InstallOptions {
                        grant_permissions: s.grant_permissions,
                        allow_downgrade: s.allow_downgrade,
                        skip_if_installed_same_or_newer: s.skip_if_installed_same_or_newer,
                    },
                )
            };
            render_weak(&weak, &state);
            let Some(phone) = phone else {
                return;
            };
            spawn_worker(
                weak.clone(),
                state.clone(),
                move || {
                    let _guard = ADB_COMMAND_LOCK.lock().unwrap_or_else(|p| p.into_inner());
                    install_selected_apks_with_options(&phone.adb_id, &previews, user, options)
                },
                move |_, s, results| {
                    let success = results.iter().filter(|r| r.is_ok()).count();
                    let errors = results
                        .into_iter()
                        .filter_map(Result::err)
                        .collect::<Vec<_>>();
                    s.install_status = if errors.is_empty() {
                        format!("Installed {success} app(s)")
                    } else {
                        format!(
                            "Installed {success}; {} failed: {}",
                            errors.len(),
                            errors.join("; ")
                        )
                    };
                },
            );
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_refresh_diagnostics(move || {
            let phone = state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .selected_device
                .clone();
            let Some(phone) = phone else {
                return;
            };
            {
                let mut s = state.lock().unwrap_or_else(|p| p.into_inner());
                s.diagnostics_text = "Collecting device diagnostics…".into();
            }
            render_weak(&weak, &state);
            spawn_worker(
                weak.clone(),
                state.clone(),
                move || {
                    let _guard = ADB_COMMAND_LOCK.lock().unwrap_or_else(|p| p.into_inner());
                    let mut out = Vec::new();
                    for (title, cmd) in [
                        (
                            "Device",
                            "getprop ro.product.manufacturer && getprop ro.product.model",
                        ),
                        (
                            "Android",
                            "getprop ro.build.version.release && getprop ro.build.version.sdk",
                        ),
                        ("Battery", "dumpsys battery"),
                        ("Storage", "df /data"),
                    ] {
                        out.push(format!(
                            "{title}\n{}",
                            run_console_command(&phone, cmd).unwrap_or_else(|e| e)
                        ));
                    }
                    out.join("\n\n")
                },
                move |_, s, result| s.diagnostics_text = result,
            );
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_run_adb_command(move |command| {
            let phone = state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .selected_device
                .clone();
            let Some(phone) = phone else {
                return;
            };
            let command = command.to_string();
            {
                let mut s = state.lock().unwrap_or_else(|p| p.into_inner());
                s.status = "Running ADB shell command…".into();
            }
            render_weak(&weak, &state);
            let command_for_ui = command.clone();
            spawn_worker(
                weak.clone(),
                state.clone(),
                move || {
                    let _guard = ADB_COMMAND_LOCK.lock().unwrap_or_else(|p| p.into_inner());
                    run_console_command(&phone, &command).unwrap_or_else(|e| e)
                },
                move |ui, s, result| {
                    s.console_commands
                        .push_str(&format!("$ {command_for_ui}\n{result}\n"));
                    s.console_text = combine_console_output(&s.console_commands, "");
                    s.status = "ADB command completed".into();
                    ui.set_consoleText(s.console_text.clone().into());
                },
            );
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        let logcat = logcat.clone();
        ui.on_clear_console(move || {
            let _timer_keeps_logcat_alive = &timer;
            logcat.lock().unwrap_or_else(|p| p.into_inner()).clear();
            let mut s = state.lock().unwrap_or_else(|p| p.into_inner());
            s.console_commands.clear();
            s.console_text.clear();
            render_locked(&weak, &s);
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_pair_wireless_adb(move |host, port, code| {
            let address = format!("{}:{}", host, port);
            {
                let mut s = state.lock().unwrap_or_else(|p| p.into_inner());
                s.wireless_status = "Pairing…".into();
            }
            render_weak(&weak, &state);
            spawn_worker(
                weak.clone(),
                state.clone(),
                move || {
                    let _guard = ADB_COMMAND_LOCK.lock().unwrap_or_else(|p| p.into_inner());
                    pair_wireless_device(&address, &code).unwrap_or_else(|e| e)
                },
                move |_, s, result| s.wireless_status = result,
            );
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_connect_wireless_adb(move |address| {
            let address = address.to_string();
            spawn_worker(
                weak.clone(),
                state.clone(),
                move || {
                    let _guard = ADB_COMMAND_LOCK.lock().unwrap_or_else(|p| p.into_inner());
                    connect_wireless_device(&address).unwrap_or_else(|e| e)
                },
                move |_, s, result| s.wireless_status = result,
            );
        });
    }
    {
        let weak = weak.clone();
        let state = state.clone();
        ui.on_disconnect_wireless_adb(move || {
            spawn_worker(
                weak.clone(),
                state.clone(),
                move || {
                    let _guard = ADB_COMMAND_LOCK.lock().unwrap_or_else(|p| p.into_inner());
                    disconnect_wireless_device(None).unwrap_or_else(|e| e)
                },
                move |_, s, result| s.wireless_status = result,
            );
        });
    }
    logcat
}

fn combine_console_output(commands: &str, logcat: &str) -> String {
    match (commands.is_empty(), logcat.is_empty()) {
        (true, true) => String::new(),
        (false, true) => commands.to_string(),
        (true, false) => format!("[Live logcat]\n{logcat}"),
        (false, false) => format!("{commands}\n[Live logcat]\n{logcat}"),
    }
}

fn run_single_package_operation(
    weak: Weak<MainWindow>,
    state: Arc<Mutex<BackendState>>,
    visible: i32,
    operation: PackageOperation,
    label: String,
) {
    let (phone, user, package) = {
        let mut s = state.lock().unwrap_or_else(|p| p.into_inner());
        let Some(index) = s.filtered_packages.get(visible as usize).copied() else {
            return;
        };
        let Some(row) = s
            .packages
            .get(s.selected_user_index)
            .and_then(|rows| rows.get(index))
        else {
            return;
        };
        let result = (
            s.selected_device.clone(),
            s.selected_user().id,
            row.name.clone(),
        );
        s.status = format!("{label} {}…", row.display_name);
        result
    };
    render_weak(&weak, &state);
    let Some(phone) = phone else {
        return;
    };
    spawn_worker(
        weak.clone(),
        state.clone(),
        move || {
            let _guard = ADB_COMMAND_LOCK.lock().unwrap_or_else(|p| p.into_inner());
            run_package_operation(&phone, user, &package, operation)
        },
        move |_, s, result| s.status = result.unwrap_or_else(|e| e),
    );
}

fn execute_backup_actions(actions: Vec<BackupPackage>) -> Result<(), String> {
    let mut failed = 0usize;
    for action in actions {
        for command in action.commands {
            if block_on(crate::core::sync::perform_adb_commands(
                command,
                CommandType::PackageManager(PackageInfo {
                    i_user: 0,
                    index: action.index,
                    removal: "RESTORE".to_string(),
                }),
            ))
            .is_err()
            {
                failed += 1;
            }
        }
    }
    if failed == 0 {
        Ok(())
    } else {
        Err(format!("{failed} device-state action(s) failed"))
    }
}

struct NoopWake;

impl Wake for NoopWake {
    fn wake(self: Arc<Self>) {}
}

fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::from(Arc::new(NoopWake));
    let mut context = Context::from_waker(&waker);
    let mut future = Box::pin(future);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => return output,
            Poll::Pending => thread::yield_now(),
        }
    }
}

pub fn run() -> Result<(), slint::PlatformError> {
    let ui = MainWindow::new()?;
    let state = Arc::new(Mutex::new(BackendState::new()));
    let logcat = register_callbacks(&ui, state.clone());
    {
        let state_guard = state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        render(&ui, &state_guard);
    }
    begin_refresh(ui.as_weak(), state, logcat);
    #[cfg(target_os = "windows")]
    {
        use slint::winit_030::winit::{platform::windows::WindowExtWindows, window::Icon};
        use slint::winit_030::WinitWindowAccessor;

        let weak = ui.as_weak();
        slint::spawn_local(async move {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let Some(pixels) = ui.get_brandIcon().to_rgba8() else {
                return;
            };
            let Ok(icon) =
                Icon::from_rgba(pixels.as_bytes().to_vec(), pixels.width(), pixels.height())
            else {
                return;
            };
            if let Ok(window) = ui.window().winit_window().await {
                window.set_taskbar_icon(Some(icon));
            }
        })
        .map_err(|error| slint::PlatformError::from(error.to_string()))?;
    }

    ui.run()
}
