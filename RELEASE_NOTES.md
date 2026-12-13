# Universal Android Debloater 0.6.0

This release replaces the Slint interface with a Tauri desktop application for Windows, macOS, and Linux.

## Highlights

- Browse installed packages with device-provided names and icons, search and filter the list, inspect package details, and export an installed-app inventory.
- Back up base and split APKs, then restore folders of APKs with version-aware update and skip handling.
- Review package actions before applying them, and cancel long-running ADB operations.
- Manage ADB devices, use the console and wireless pairing tools, and change settings from the desktop interface.
- Windows builds include the app icon and use the native Windows backdrop when available.

APK backups contain installation files only; private app data is not included. Android Platform Tools (`adb`) must be installed and available to the app.

## Downloads

- **Windows:** `uad_gui.exe`
- **macOS:** `uad_gui-macos.tar.gz`
- **Linux:** `uad_gui-linux.tar.gz`

Linux and macOS also include `no-self-update` archives for package-managed installations.
