use crate::core::package::PackageKind;
use crate::core::package::PackageRow;
use crate::core::sync::{
    hashset_packages, list_all_packages, list_all_system_packages, AppMetadata, User,
};
use crate::core::uad_lists::{Package, PackageState, Removal, UadList};
use chrono::offset::Utc;
use chrono::DateTime;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::{fmt, fs};

pub fn fetch_packages(
    uad_lists: &HashMap<String, Package>,
    user_id: Option<&User>,
    app_metadata: &HashMap<String, AppMetadata>,
) -> Vec<PackageRow> {
    let all_packages = list_all_packages(user_id);
    let system_packages = list_all_system_packages(user_id)
        .lines()
        .map(str::trim)
        .map(str::to_owned)
        .collect::<std::collections::HashSet<_>>();
    let enabled_packages = hashset_packages(PackageState::Enabled, user_id);
    let disabled_packages = hashset_packages(PackageState::Disabled, user_id);
    let mut description;
    let mut uad_list;
    let mut state;
    let mut removal;
    let mut user_package: Vec<PackageRow> = Vec::new();

    for p_name in all_packages
        .lines()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        state = PackageState::Uninstalled;
        description = "[No description] : CONTRIBUTION WELCOMED";
        uad_list = UadList::Unlisted;
        removal = Removal::Unlisted;

        if uad_lists.contains_key(p_name) {
            description = &uad_lists.get(p_name).unwrap().description;
            if description.is_empty() {
                description = "[No description] : CONTRIBUTION WELCOMED";
            };
            uad_list = uad_lists.get(p_name).unwrap().list;
            removal = uad_lists.get(p_name).unwrap().removal;
        }

        if enabled_packages.contains(p_name) {
            state = PackageState::Enabled;
        } else if disabled_packages.contains(p_name) {
            state = PackageState::Disabled;
        }

        let metadata = app_metadata.get(p_name);
        let package_row = PackageRow::new(
            if system_packages.contains(p_name) {
                PackageKind::System
            } else {
                PackageKind::User
            },
            p_name,
            metadata.map_or(p_name, |app| app.label.as_str()),
            metadata.and_then(|app| app.icon_path.as_deref()),
            state,
            description,
            uad_list,
            removal,
            false,
            false,
        );
        user_package.push(package_row);
    }
    user_package.sort_by(|a, b| {
        a.display_name
            .to_lowercase()
            .cmp(&b.display_name.to_lowercase())
    });
    user_package
}

pub fn setup_uad_dir(dir: Option<PathBuf>) -> PathBuf {
    let dir = dir.unwrap().join("uad");
    fs::create_dir_all(&dir).expect("Can't create cache directory");
    dir
}

pub fn open_url(dir: PathBuf) {
    #[cfg(target_os = "windows")]
    let output = Command::new("explorer").args([dir]).output();

    #[cfg(target_os = "macos")]
    let output = Command::new("open").args([dir]).output();

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let output = Command::new("xdg-open").args([dir]).output();

    match output {
        Ok(o) => {
            if !o.status.success() {
                let stderr = String::from_utf8(o.stderr).unwrap().trim_end().to_string();
                error!("Can't open the following URL: {}", stderr);
            }
        }
        Err(e) => error!("Failed to run command to open the file explorer: {}", e),
    }
}

#[rustfmt::skip]
#[allow(clippy::option_if_let_else)]
pub fn last_modified_date(file: PathBuf) -> DateTime<Utc> {
    fs::metadata(file).map_or_else(|_| Utc::now(), |metadata| match metadata.modified() {
        Ok(time) => time.into(),
        Err(_) => Utc::now(),
    })
}

pub fn format_diff_time_from_now(date: DateTime<Utc>) -> String {
    let now: DateTime<Utc> = Utc::now();
    let last_update = now - date;
    if last_update.num_days() == 0 {
        if last_update.num_hours() == 0 {
            last_update.num_minutes().to_string() + " min(s) ago"
        } else {
            last_update.num_hours().to_string() + " hour(s) ago"
        }
    } else {
        last_update.num_days().to_string() + " day(s) ago"
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayablePath {
    pub path: PathBuf,
}

impl fmt::Display for DisplayablePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let stem = self.path.file_stem().map_or_else(
            || {
                error!("[PATH STEM]: No file stem found");
                "[File steam not found]".to_string()
            },
            |p| match p.to_os_string().into_string() {
                Ok(stem) => stem,
                Err(e) => {
                    error!("[PATH ENCODING]: {:?}", e);
                    "[PATH ENCODING ERROR]".to_string()
                }
            },
        );

        write!(f, "{stem}")
    }
}
