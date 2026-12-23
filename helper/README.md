# Helper

Prereqs (Windows): rustup + Visual Studio Build Tools with "Desktop development with C++".

    cargo run -p otp_from_phone_helper --release -- pair          # pair with a phone (shows a QR code)
    cargo run -p otp_from_phone_helper --release -- status        # show keys and pairing state
    cargo run -p otp_from_phone_helper --release                  # ask the paired phone for a code
    cargo run -p otp_from_phone_helper --release -- unpair        # tell the phone, then forget it

Other flags for the request command: `--mtu N`, `--repeat N`, `--ping`, `--idle SECS [--keepalive]`,
and an origin such as `https://example.com`. For `pair`: `--name "My laptop"` and `--light-terminal`
(use it if the QR code looks inverted, i.e. you have a light terminal background).

## Pairing

1. `pair` prints a QR code and a text link, valid for 120 seconds, single use.
2. On the phone, tap **Pair with a laptop**, scan the code (or paste the link) and confirm.
3. When the phone log says `PAIRING MODE open`, press Enter in the helper.
4. The helper prints `PAIRED` and both sides show matching key fingerprints.

Keys are stored in `%APPDATA%\otp_from_phone`. **The laptop's private key is a plain file for now** (store.rs);
moving it to the Windows credential store is on the list before this is relied on.

## Chrome extension

```
 extension ──native messaging──> shim ──127.0.0.1 + token──> daemon ──BLE (Noise)──> phone
 (no keys)   (Chrome starts it)  (relays only)               (owns the link, pings every 30 s)
```

The daemon keeps the phone connected, so a click reaches the phone in about a second instead of
paying the 3 to 6 s scan and connect each time. Chrome starts a fresh shim per request; the shim
just relays to the daemon.

One-time setup:

1. Build and install:

       cargo build -p otp_from_phone_helper --release
       .\target\release\otp_from_phone_helper.exe setup

   `setup` copies the helper and the extension to `%LOCALAPPDATA%\otp_from_phone`, registers the
   native-messaging host for Chrome and Edge, and opens the extension folder in Explorer.
2. In `chrome://extensions`: turn on **Developer mode** → **Load unpacked** → choose
   `%LOCALAPPDATA%\otp_from_phone\extension`. Chrome requires this one manual step for extensions that
   aren't from the Web Store.
3. The setup page opens. Under **Phone paired**, click **Pair a phone**, scan the QR code with the
   phone app (**Pair with a computer**) and confirm. The page finishes by itself; no terminal needed.
   **Forget this phone** on the same page unpairs.

The extension has a fixed ID (`ihemlijhghgnifafjhodmflecfoaaplc`, from the `key` in its manifest), so
there is nothing to copy between steps. After pulling changes, rebuild and run `setup` again, then
press the reload button on the extension's card. (`install-host [--extension-id ID]` still exists
for registering the helper in place or for a different extension ID.)

Then on a login page's code prompt, click the toolbar icon, press **Alt+Shift+O**, or right-click the
field → **Fill code from phone**. There is nothing to start by hand: if the daemon is not running, the
first click starts it in the background with no window. That click takes a few seconds longer while it
connects; later clicks are fast. Its log is `daemon.log` next to the keys; `otp_from_phone_helper stop` stops it.
(You can still run `otp_from_phone_helper daemon` in a terminal to watch it live.)
A small card in the corner of the page tells you what is happening (check your phone, filled, or
what went wrong and what to do). If the page has no code box it shows the code with a Copy button.

**Setup and status page:** opens on first install, and from right-clicking the toolbar icon →
**Setup and status**. It checks each step (helper installed, phone paired, phone connected, icon
pinned) and shows the exact command to fix whichever one is missing.

Notes:
- **The daemon and the CLI share the Bluetooth link.** `pair`, `unpair` and CLI requests stop the
  daemon first; the next click starts it again (with the newly paired phone, if you re-paired).
- **Locked phone:** tapping the notification asks you to unlock the phone first, then shows the
  fingerprint prompt for the release.
- **Local trust boundary is your user account.** The daemon listens on `127.0.0.1` only, on a random
  port, and requires a fresh 32-byte token per run. The port and token are in `daemon.json` next to the keys
  (owner-only on Unix; on Windows it inherits your profile folder's ACL, like `identity.key`). Any
  process running as you can read it, which is no worse than reading `identity.key`.
