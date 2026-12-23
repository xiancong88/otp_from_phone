# Android app (milestone 1)

**Status:** the approval flow and pairing have run on a Galaxy A56. Real TOTP accounts are new: the
Kotlin was compile-checked against the Android framework and the generated bindings (androidx was
stubbed), but has not run on a phone yet.

## Build

    cd ..                      # repo root
    ./android/build-rust.sh    # native lib + Kotlin bindings (see prereqs in the script)
    # then open android/ in Android Studio and run on a real phone (BLE peripheral mode needs hardware)

The bindings are generated into `app/src/main/java/uniffi/otp_from_phone_ffi/` and are not checked in.

## What it does

- `GattService`: foreground service (`connectedDevice`) holding the GATT server with `REQ` (write) and
  `RSP` (notify). All framing, Noise and CBOR happen in the Rust crate via `Phone`.
- On `get_code`: high-priority notification → tap (or "Approve") → `ApproveActivity` → `BiometricPrompt`
  → `Phone.approve()`, which releases the fixed dummy code `123456`.
- Pairing: scan the helper's QR code (Google code scanner, no camera permission) or paste its link. The phone
  identity and paired laptops are stored encrypted with a Keystore key that does not need a biometric.
  The fixed dev keys are gone from the app.

## Look

Material 3 (`com.google.android.material`), with Material You colours from the wallpaper on
Android 12+ (`App.kt`) and the extension's blue as the fallback. The main screen is
`res/layout/activity_main.xml` (cards: status, accounts, computers, phone settings, support,
troubleshooting); dialogs use `MaterialAlertDialogBuilder`; the screen draws edge to edge. The
launcher icon is an adaptive vector icon (`mipmap-anydpi-v26`, with a monochrome layer for themed
icons) drawn from the extension's icon, and notifications use the matching `ic_stat_otp`.

## Behaviour notes

- The ongoing notification shows the live state: Bluetooth off, ready (advertising), or connected to
  a computer. The app's status line shows the same.
- Turning Bluetooth off and on is handled: the GATT server is torn down and rebuilt with it.
- The service starts by itself after a reboot or an app update (`BootReceiver`), once a laptop is
  paired and the Bluetooth permission is granted.
- **Accounts.** Add one by scanning the site's two-factor QR code (`otpauth://totp/...`) or typing
  its setup key. Secrets are encrypted with a Keystore key usable for 10 s after a strong fingerprint
  or a phone unlock, so each approval takes one authentication: unlocking a locked phone from the
  request ("Unlock to approve"), or one fingerprint on an unlocked phone. Names and linked sites are
  encrypted with the vault key.
- **Importing from Google Authenticator.** Its export ("Transfer accounts -> Export") shows QR codes
  holding up to ~10 accounts each (`otpauth-migration://`, decoded in `otp_from_phone_proto::migration`).
  Scanning one shows a checklist; the chosen accounts are saved with one fingerprint by sealing
  their secrets together in one box (`SecretBox.pack`; each account keeps its `secretIndex`), since
  the key allows one operation per fingerprint. Counter-based (HOTP) and MD5 entries are listed as
  skipped. Google Authenticator blocks screenshots of its export screen, so the codes have to be
  scanned from another device's screen.
- **Codes list.** The main screen groups accounts by site (sites A to Z, accounts A to Z inside,
  accounts not linked to a site last; an account on several sites shows under each), with a search
  box from 5 accounts (`CodesList.kt`). Locked by default. **Show codes** opens every secret with one
  fingerprint (`Unlock.kt`; older per-use boxes take one prompt each, once) and shows the current
  codes with a countdown ring, red in the last 5 s. Tap a code to copy it; ⋮ or long-press for the
  account menu. Leaving the screen, **Hide codes**, or 2 minutes without a copy locks again and wipes
  the secrets; screenshots are blocked while unlocked. Copy marks the clip sensitive (hidden from the
  clipboard preview on Android 13+) and clears it after 45 s unless something else was copied since
  (`CodeClipboard.kt`).
- **Site icons.** Sent by the extension with a request (Chrome's favicon cache), kept per
  registrable domain in `filesDir/icons` only after an approval, decoded and size-checked
  (`Icons.kt`), and shown on the codes list's site headers and in the approval screen's account
  picker (each account with its own linked site's icon, never the requesting site's).
- **Backup.** `BackupFlow.kt`: one encrypted file, saved with the system file picker and read back to
  check it. The main screen says when there is none or accounts were added since. Restoring leaves
  accounts that are already on the phone unticked, as the backup may be older.
- **Exporting.** "Export codes" turns chosen accounts into the same
  `otpauth-migration://` QR codes (10 accounts per code; `migration::export`, QR drawn from
  `qr_matrix`). Opening the secrets takes one fingerprint per box (accounts imported together share
  one). Codes are shown with `FLAG_SECURE`; accounts with a period other than 30 s or 7 digits are
  listed as not exportable (the format can't carry them).
- **Renaming and linking.** An account's menu has Rename (a display name only; issuer and account
  name are kept for matching and re-imports) and "Link to a site…" (e.g. for imported accounts).
  "Use another account" on the approval prompt lists the site's accounts plus accounts not linked to
  any site yet; it appears only when that list has more than one entry, so a second account can be
  added to a site you have linked before as soon as there is an unlinked one.
- **Linking to sites.** An account is linked to a registrable domain (`accounts.google.com` ->
  `google.com`). The app knows the domains of about 1,300 services (`websites_for`; refresh the list with
  `tools/update-websites.py`) and links those by itself, when an account is added or when another of the
  service's own sites asks. For the rest the user types the address, right after adding the account or
  from its menu. A request from any other site gets no code and no offer to link it, just an
  explanation: someone on a scam site believes it is the real one, so asking them wouldn't help.
- **Several computers, and strangers.** `GattService` keeps a send queue per connection (`Link`) and
  the Rust engine a session per connection, so paired computers can be connected at the same time and
  nobody else in range can disturb them. One code request at a time; another computer hears `busy`.
- **Battery.** The phone advertises once a second, and more often only while a computer is likely about to
  connect (`advertiseMode` in `GattService`).
- **One approval screen per request.** `ApproveActivity` belongs to one request id and is closed by
  the service when that request is answered, expires, is given up on the computer or loses its
  connection. It is never reused: BiometricPrompt keeps a visible prompt but gives its result to the newest caller.
- **Codes** are computed in Rust (`otp_from_phone_proto::totp`, RFC 6238 test vectors) at release time; with
  under 2 s left in the period the phone waits for the next one.
- **New fingerprint enrolled** -> Android invalidates the secrets' key, so saved accounts must be
  added again, from a backup if there is one.

## Tip jar (Google Play Billing)

`TipJar.kt` offers optional tips on the main screen under **Support**. Tips are consumed right after
purchase (so people can tip again) and unlock nothing. The section appears only when Google Play
returns the products, so builds installed outside Play, or before the products exist, show nothing.

To turn it on:

1. The app's ID is `com.otpfromphone.bluetooth` (`applicationId` in `app/build.gradle.kts`); Play
   ties the listing and products to it, so keep it once uploaded.
2. Upload a build to a testing track in Play Console (internal testing is enough). Billing only
   works for an app that Play knows about.
3. **Monetize > Products > In-app products**: create three one-time products with the IDs
   `tip_small`, `tip_medium`, `tip_large`. Give each a name (shown on the button, e.g. "Small tip")
   and a price, then activate them.
4. **Settings > License testing**: add your Google account so test purchases aren't charged.
5. Install the app from the testing track's link on your phone. Tapping a tip should show Play's
   purchase sheet; afterwards the app says thank you, and the log shows `tip received`.

You need a Google Play payments profile (Play Console > Setup > Payments profile) before the products
can be activated. Google keeps its service fee from each tip.

## The locked-phone test (the point of this milestone)

Run the helper (`cargo run -p otp_from_phone_helper --release`), then try each of these and read the timeline in
the app's log (or `adb logcat -s OtpFromPhone`):

1. Screen on, app in foreground.
2. Screen on, another app in foreground.
3. Screen off, **locked**. Does the notification appear? Does tapping it prompt for PIN/pattern first and
   *then* the fingerprint (double prompt), or go straight to the fingerprint?
4. Same as 3 after the phone has been idle 10+ minutes (Doze).

Log lines to compare: `get_code #…` → `notification posted` → `ApproveActivity created` →
`BiometricPrompt shown` → `biometric OK` → `code released`. The `notification posted` line also records
`canUseFullScreenIntent`, which tells you whether Android 14+ lets this app raise the prompt without a tap.
Also note whether the BLE link survives each state (`DISCONNECTED` in the log).
