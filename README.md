# Universal Android Debloater GUI

**DISCLAIMER**: Use at your own risk. I am not responsible for anything that
could happen to your phone.

<img src="/resources/screenshots/v0.6.0.png" width="850" alt="Universal Android Debloater 0.6.0">

## About this fork

This public fork is maintained at [kalabhaftu/universal-android-debloater](https://github.com/kalabhaftu/universal-android-debloater). It is based on the original [0x192 Universal Android Debloater](https://github.com/0x192/universal-android-debloater); the original project, maintainers, package lists, and GPL-3.0 license are credited and retained. This fork adds a Tauri desktop interface and app-manager features inspired by [ADBAppManager](https://github.com/kalabhaftu/ADBAppManager).

**This software is still in an early stage of development. Check out the issues, and feel free to contribute!**

## Summary

This is a complete rewrite in Rust of the [UAD project](https://gitlab.com/W1nst0n/universal-android-debloater),
which aims to improve privacy and battery performance by removing unnecessary
and obscure system apps.
This can also contribute to improve security by reducing [the attack surface](https://en.wikipedia.org/wiki/Attack_surface).

Packages are as well documented as possible in order to provide a better
understanding of what you can delete or not. The worst issue that could happen
is removing an essential system package needed during boot causing then an unfortunate
bootloop. After about 5 failed system boots, the phone will automatically reboot
in recovery mode, and you'll have to perform a FACTORY RESET. Make a backup first!

In any case, you **CANNOT** brick your device with this software!
That's the main point, right?

## Features

- [x] Uninstall/Disable and Restore/Enable system packages
- [x] Browse both system and user-installed apps with device-provided names and icons
- [x] Multi-user support (e.g. apps in work profiles)
- [x] Export/Import your selection in `uad_exported_selection.txt`
- [x] Multi-device support: you can connect multiple phones at the same time
- [x] Two-step review for package changes, with UAD safety classifications
- [x] App details and direct clear-data, force-stop, and reinstall-existing actions
- [x] Bulk install of APK files and split APK bundles, with manifest inspection
- [x] APK backup and restore, including split APKs (private app data is not included)
- [x] ADB console, device diagnostics, and wireless pairing/connection
- [x] Monochrome desktop interface with a Windows 11 Mica backdrop

## Building from source

Install the stable Rust toolchain and Android Platform Tools (`adb`). No API key
or external API configuration is required. UAD's public package lists are fetched
without authentication; app labels and icons are read from the connected device
using the bundled helper, with package IDs as a fallback.

Build the same Windows release configuration used by CI:

```powershell
cargo build --release --no-default-features --features self-update
```

The Windows executable is created at `target/release/uad_gui.exe`. Tauri uses the system webview. On Debian or Ubuntu, install `libwebkit2gtk-4.1-dev`, `libayatana-appindicator3-dev`, `librsvg2-dev`, and `libxdo-dev` before building. Runtime device management
still requires `adb` to be available on `PATH`.

To restore an APK backup, open **Install & restore**, choose **Open backup or APK folder**, and select the backup root. Each base APK and its splits appear as one install candidate. In **Applications**, use the table header checkbox or individual checkboxes and choose **Back up APKs**. APK backups contain installation files and exclude private app data.
NB : System apps cannot truly be uninstalled without root (see the [FAQ](https://github.com/0x192/universal-android-debloater/wiki/FAQ))

## Universal Debloat Lists

- [x] GFAM (Google/Facebook/Amazon/Microsoft)
- [x] AOSP
- [x] Manufacturers (OEM)
- [x] Mobile carriers
- [x] Qualcomm / Mediatek / Miscellaneous

## Manufacturers debloat lists

- [ ] Archos
- [x] Asus
- [ ] Blackberry
- [ ] Gionee
- [x] LG
- [x] Google
- [ ] iQOO
- [x] Fairphone
- [ ] HTC
- [x] Huawei
- [x] Motorola
- [x] Nokia
- [x] OnePlus
- [x] Oppo
- [x] Realme
- [x] Samsung
- [x] Sony
- [x] Tecno
- [ ] TCL
- [x] Unihertz
- [x] Vivo/iQOO
- [ ] Wiko
- [x] Xiaomi
- [x] ZTE

## Mobile carriers debloat lists

| Country | Carriers                        |
| ------- | ------------------------------- |
| France  | Orange, SFR, Free, Bouygues     |
| USA     | T-Mobile, Verizon, Sprint, AT&T |
| Germany | Telekom                         |
| UK      | EE                              |

## How to use it

- **Read the [FAQ](https://github.com/0x192/universal-android-debloater/wiki/FAQ)!**
- **Do a proper backup of your data! You can never be too careful!**
- Enable _Developer Options_ on your smartphone.
- Turn on _USB Debugging_ from the developer panel.
- From the settings, disconnect from any OEM accounts (when you delete an OEM
  account package it could lock you on the lockscreen because the phone can't
  associate your identity anymore)
- Install ADB (see the intructions by clicking on your OS below):
  <p>
  <details>
  <summary>LINUX</summary>

  - Install _Android platform tools_ on your PC :

  Debian Base:

  ```bash
  sudo apt install android-sdk-platform-tools
  ```

  Arch-Linux Base:

  ```bash
  sudo pacman -S android-tools
  ```

  Red Hat Base:

  ```bash
  sudo yum install android-tools
  ```

  OpenSUSE Base:

  ```bash
  sudo zypper install android-tools
  ```

  </details>
  </p>

  <p>
  <details>
  <summary>MAC OS</summary>

  - Install [Homebrew](https://brew.sh/)
  - Install _Android platform tools_

    ```bash
    brew install android-platform-tools
    ```

    </details>
    </p>

  <p>
  <details>
  <summary>WINDOWS</summary>

  - Download [android platform tools](https://dl.google.com/android/repository/platform-tools-latest-windows.zip)
    and unzip it somewhere.
  - [Add the android platform tools to your PATH](https://www.architectryan.com/2018/03/17/add-to-the-path-on-windows-10/)
    **OR** make sure to launch UAD from the same directory.

  - [Install USB drivers for your device](https://developer.android.com/studio/run/oem-usb#Drivers)
  - Check your device is detected:

    ```bash
     adb devices
    ```

    </details>
    </p>

- Download this fork's latest release for your Operating System [here](https://github.com/kalabhaftu/universal-android-debloater/releases).

**NOTE:** Chinese phones users may need to use the AOSP list for removing some stock
apps because those Chinese manufacturers (especially Xiaomi and Huawei) have been
using the name of AOSP packages for their own (modified & closed-source) apps.

**IMPORTANT NOTE:** You will have to run this software whenever your OEM pushes
an update to your phone as some _uninstalled_ system apps could be reinstalled.

## How to contribute

Hey-hey-hey! Don't go away so fast! This is a community project.
That means I need you! I'm sure you want to make this project better anyway.

==> [How to contribute](https://github.com/0x192/universal-android-debloater/wiki)

## Special thanks

- The maintainers and contributors of the original [0x192 Universal Android Debloater](https://github.com/0x192/universal-android-debloater), whose code, package data, and GPL-3.0 license this fork builds on.
- [ADBAppManager](https://github.com/kalabhaftu/ADBAppManager) for the app-manager feature set and the bundled DEX helper. Its MIT notice is included at `resources/assets/NOTICE_APP_MANAGER_DEX.txt`.
- The [Tauri](https://tauri.app/) project for the desktop toolkit.
