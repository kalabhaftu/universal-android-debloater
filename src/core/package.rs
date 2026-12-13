use crate::core::uad_lists::{PackageState, Removal, UadList};
use std::path::{Path, PathBuf};

/// Framework-neutral package data shared by the backend and UI.
#[derive(Clone, Debug)]
pub struct PackageRow {
    /// Whether this app ships with Android or was installed by the user.
    pub kind: PackageKind,
    /// Android package ID used by ADB commands.
    pub name: String,
    /// Localized application label, falling back to the package ID.
    pub display_name: String,
    /// Launcher icon exported from the connected device, when available.
    pub icon_path: Option<PathBuf>,
    pub state: PackageState,
    pub description: String,
    pub uad_list: UadList,
    pub removal: Removal,
    pub selected: bool,
    pub current: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackageKind {
    System,
    User,
}

impl PackageRow {
    pub fn new(
        kind: PackageKind,
        name: &str,
        display_name: &str,
        icon_path: Option<&Path>,
        state: PackageState,
        description: &str,
        uad_list: UadList,
        removal: Removal,
        selected: bool,
        current: bool,
    ) -> Self {
        Self {
            kind,
            name: name.to_string(),
            display_name: display_name.to_string(),
            icon_path: icon_path.map(Path::to_path_buf),
            state,
            description: description.to_string(),
            uad_list,
            removal,
            selected,
            current,
        }
    }
}
