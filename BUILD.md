# Building OTP from phone from scratch (Windows laptop + Android phone)

This is for building it yourself. Users install from the stores and the helper's installer (see
README.md); releases are built by GitHub Actions (see RELEASING.md).

Unzip the project to a short path, e.g. `C:\dev\otp_from_phone` (long Windows paths can break Android builds).
All commands run from that folder unless stated otherwise.

## 0. Start clean (only if you had an earlier version)

This removes the laptop's keys and pairing, the installed helper and extension, and (on the phone) any
paired computers and saved accounts. Make sure you can still sign in to those sites another way.

PowerShell:

    & "$env:LOCALAPPDATA\otp_from_phone\otp_from_phone_helper.exe" autostart off  # ignore errors if it isn't there
    & "$env:LOCALAPPDATA\otp_from_phone\otp_from_phone_helper.exe" stop
    Remove-Item -Recurse -Force "$env:APPDATA\otp_from_phone", "$env:LOCALAPPDATA\otp_from_phone" -ErrorAction SilentlyContinue

- Chrome: `chrome://extensions` -> remove **OTP from phone** (or any older "OTP from phone" extension).
- Phone: uninstall the app (long-press its icon -> Uninstall).

## 1. Prerequisites (once)

Laptop:
- **Rust 1.89+** from https://rustup.rs (already installed: `rustup update`).
- **Visual Studio Build Tools** with the "Desktop development with C++" workload.
- **Git for Windows** (provides Git Bash, used in step 3).

For the phone app, also on the laptop:
- **Android Studio**. In *SDK Manager -> SDK Tools*, tick **NDK (Side by side)** and install it.
- Set the user environment variable `ANDROID_NDK_HOME` to that NDK folder,
  e.g. `%LOCALAPPDATA%\Android\Sdk\ndk\<version>`, then open a new terminal.
- Rust for Android:

      rustup target add aarch64-linux-android
      cargo install cargo-ndk

Phone: a fingerprint set up; Developer options -> **USB debugging** on (Settings -> About phone ->
tap *Build number* 7 times to show Developer options).

## 2. Laptop: helper + extension

PowerShell:

    cargo build -p otp_from_phone_helper --release
    .\target\release\otp_from_phone_helper.exe setup

`setup` installs the helper and the extension into `%LOCALAPPDATA%\otp_from_phone`, registers the helper with
Chrome and Edge, starts the background helper (it connects to the phone by itself, now and at every
Windows sign-in, so the first click doesn't wait for Bluetooth), and opens the extension folder.
It shows in Windows' *Settings -> Apps -> Startup* as "otp_from_phone_start"; to stop it starting at sign-in:
`otp_from_phone_helper autostart off` (the first click then starts it).

Chrome: `chrome://extensions` -> turn on **Developer mode** -> **Load unpacked** -> choose
`%LOCALAPPDATA%\otp_from_phone\extension`. The setup page opens.

## 3. Phone app: native library + bindings

Git Bash, in the project folder:

    ./android/build-rust.sh

It builds the Rust library for the phone and generates the Kotlin bindings. Re-run it whenever the
Rust code changes.

## 4. Phone app: build and install

1. Android Studio -> **File -> Open** -> choose the **`android`** folder (not the project root) ->
   *Trust Project*.
2. Let it sync (status bar at the bottom; or **File -> Sync Project with Gradle Files**). If it says the
   Gradle wrapper is missing, accept the option to use/create it.
3. Plug in the phone, allow USB debugging, pick it in the device list, click **Run** (green triangle).

First launch on the phone: allow **Nearby devices** and **Notifications**, then in the app open
**Battery optimisation** and set the app to *Unrestricted* (important on Samsung).

## 5. Pair

On the extension's setup page: **Phone paired -> Pair a phone**. On the phone: **Pair a computer** ->
scan the QR code -> confirm. The page finishes by itself (within about 10 seconds of confirming).

## 6. Add accounts and use

- Phone: **Scan QR code** on a site's two-factor setup page (or **Enter key** if it shows a key),
  and confirm. The app knows the website of about 1,300 services; for others, type it (e.g.
  `github.com`). An account's codes are only ever sent to its linked websites.
- Moving from Google Authenticator: there, *Transfer accounts -> Export accounts*, pick accounts,
  then scan each export QR code with **Scan QR code** (from another device's screen: Google
  Authenticator blocks screenshots). Tick the accounts, confirm with one fingerprint per code,
  then **Enter websites** for those the app doesn't know (or later, from each account's ⋮ menu).
- **Back up** (under the accounts) saves all accounts in one file, locked with a passphrase. Keep it off
  the phone. On a new phone: install the app, **Restore backup**, then pair the computer again.
- Moving to another authenticator: **Export codes** (under the accounts) shows QR codes in Google
  Authenticator's transfer format, which most authenticator apps import; scan them from the other device.
- **Show codes** (above the accounts) shows every current code after one fingerprint; tap a code to
  copy it. Accounts are grouped by site. Use ⋮ (or long-press) on an account to rename it, link it to
  a site, unlink or delete it. Site icons appear after you first use an account from Chrome.
- On that site's code page: click the extension icon, or **Alt+Shift+O**, or right-click the code box
  -> *Fill code from phone*. Approve on the phone. If the phone says no account is
  linked to the site, check the address bar; if it's right, link the account on the phone (⋮ -> *Link to
  a site…*) and ask again.
- After the first code on a site, **Ask automatically** lets your phone ask by itself as soon as that
  site shows its code box: no click on the computer. Right-click the icon -> *Site settings* to change it.

## Updating later

- Laptop: repeat step 2's two commands, then press reload on the extension's card.
- Phone: repeat step 3 if Rust changed, then **Run** in Android Studio.
- Coming from a build before version 0.4: the app's ID changed to `com.otpfromphone.bluetooth`, so
  it installs as a new app next to the old one, with no accounts and no paired computer. Move your
  accounts first (old app: **Export codes**, photograph each QR code with another device, then scan
  those photos with the new app's **Scan QR code**), pair again, then uninstall the old app.

## When something goes wrong

- Laptop helper log: `%APPDATA%\otp_from_phone\daemon.log`. Each line starts with the time (UTC); a
  connection logs how long each step took (finding the phone, connect, services, subscribe, handshake).
- Phone log: in the app, *Troubleshooting -> Show log*.
- Android Studio build errors: the **Build** tab at the bottom.
