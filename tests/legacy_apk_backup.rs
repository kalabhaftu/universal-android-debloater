#[macro_use]
extern crate log;

use std::path::PathBuf;
use std::sync::LazyLock;

static CACHE_DIR: LazyLock<PathBuf> =
    LazyLock::new(|| std::env::temp_dir().join("uad-backup-scan-check"));

#[path = "../src/core/process.rs"]
pub mod process;
mod core {
    pub use crate::process;
    pub mod sync {
        pub fn adb_program() -> std::ffi::OsString {
            "adb".into()
        }
    }
}
#[path = "../src/core/apk_installer.rs"]
mod apk_installer;

#[test]
#[ignore = "requires an external APK backup directory"]
fn scans_legacy_package_folders() {
    let backup = PathBuf::from(std::env::var_os("UAD_BACKUP_FIXTURE").expect("backup folder"));
    let manifest = std::fs::read_to_string(backup.join("manifest.csv")).expect("CSV backup index");
    let sample = manifest
        .lines()
        .find_map(|line| {
            let fields = line.split("\",\"").collect::<Vec<_>>();
            (fields.len() == 4 && fields[2].contains("split_config") && fields[3] == "OK\"")
                .then(|| fields[0].trim_start_matches('"').to_owned())
        })
        .expect("fixture has a split APK");
    let candidates = apk_installer::scan_apk_paths(&[backup]).expect("recursive APK scan");
    let app = candidates
        .iter()
        .find(|app| app.package_id == sample)
        .expect("split package candidate");
    assert!(app.is_split_bundle());
    assert_eq!(app.apk_paths[0].file_name().unwrap(), "base.apk");
    assert_eq!(
        candidates
            .iter()
            .filter(|app| app.package_id == sample)
            .count(),
        1
    );
    eprintln!(
        "Found {} applications and {} split sets",
        candidates.len(),
        candidates
            .iter()
            .filter(|app| app.is_split_bundle())
            .count()
    );
}
