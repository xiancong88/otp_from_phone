# OTP-over-BLE protocol, draft v1

Status: draft v1. Sections 12+ record what is implemented and where it departs from the draft.

## 1. Goals and threat model

**Goal.** A browser asks the user's phone for the current TOTP code for the site in the active tab, the user approves on the phone with a biometric, and the code is returned and filled. No server anywhere.

**What we defend against**

| Threat | Defence |
|---|---|
| A nearby attacker talks to the phone over BLE | Every message after the handshake is encrypted and authenticated with keys only paired devices hold. Unpaired devices get nothing but a failed handshake. |
| A nearby attacker pairs while the phone is in pairing mode | Pairing needs a one-time secret shown only in the QR code on the laptop screen. |
| A phishing site tries to get a code | The phone matches the *origin* the extension reports against bound entries. A lookalike domain has no entry, so it gets `no_match`, and the phone never asks whether to link the domain a request came from; only its own list of services can vouch for one (section 12). |
| Someone in range disturbs or takes over a paired laptop's session | Every connection has its own state on the phone; only a computer that has proven its key counts as connected. |
| Malware on the laptop requests codes silently | The phone shows the requesting origin and every release needs an explicit approval on the phone backed by an authentication (unlocking from the request, or a fingerprint). Malware can ask, but cannot approve. |
| A stolen or lost phone | TOTP secrets are encrypted with a Keystore key usable only within 10 s of a strong biometric or the phone's PIN/pattern (see section 12). |
| A replayed or reordered BLE message | Noise transport nonces reject replays and reordering. |

**Not defended.** A compromised laptop can lie about the origin it reports, which is the same trust anchor WebAuthn has in the browser. The phone therefore shows the origin prominently and the user is the last check. A fully compromised phone loses everything. Protecting against that is out of scope.

## 2. Layers

```
Extension (service worker)
   | native messaging, JSON over stdio       (section 8)
Helper (Rust, runs on laptop)
   | application messages, CBOR              (section 6)
   | Noise secure channel                    (section 4, 5)
   | fragmentation                           (section 3)
   | BLE GATT                                (section 3)
Phone app (Android, foreground service)
```

The extension never handles keys. All crypto lives in the helper and the phone.

## 3. Transport: BLE GATT

One service, two characteristics (split from the spike's single characteristic so each has one direction):

| Item | UUID | Properties | Direction |
|---|---|---|---|
| Service | `7d2a0001-5a1b-4c3e-9f10-0a1b2c3d4e5f` | | |
| `REQ` characteristic | `7d2a0002-5a1b-4c3e-9f10-0a1b2c3d4e5f` | Write (with response) | helper to phone |
| `RSP` characteristic | `7d2a0003-5a1b-4c3e-9f10-0a1b2c3d4e5f` | Notify | phone to helper |

(The spike's UUIDs are reused so the same helper scan code works. `0002` changes meaning from "both directions" to "write only".)

**Advertising.** The service UUID only. No name, no identity. Which phone this is gets established by the handshake, not the radio.

**Fragmentation.** A message can be larger than one ATT packet, so each GATT write or notification carries:

```
byte 0:   flags   bit0 = START, bit1 = END   (a single-packet message has both)
byte 1..: payload fragment
```

- Max fragment payload = negotiated ATT MTU minus 3 minus 1, and never more than 511 (Bluetooth's limit of 512 for one value, minus 1). Assume 20 bytes if the MTU is unknown, and expect 244 or more on Windows and recent Android.
- Max reassembled message: 4096 bytes. A fragment that would exceed it aborts the message and the sender is told with an `error`.
- GATT delivers writes and notifications on one characteristic in order, so no sequence number is needed. A START while a message is in progress discards the old partial message.

## 4. Secure channel: Noise

Library: Noise protocol framework, `Noise_..._25519_ChaChaPoly_BLAKE2s`. Rust: the `snow` crate. Do not hand-roll any of this.

**Prologue** (bound into both handshakes): the ASCII bytes `OTP_FROM_PHONE/1`. A version or protocol mismatch makes the handshake fail instead of silently misparsing.

**Pairing handshake: `Noise_XXpsk3`**
- The PSK is the 32-byte one-time secret from the QR code (section 5).
- XX exchanges both static public keys inside the encrypted handshake, so each side learns and stores the other's key.

**Reconnection handshake: `Noise_IK`**
- The helper (initiator) already knows the phone's static key from pairing, so it can open with it.
- The phone checks the helper's static key against its list of paired helpers. An unknown key is rejected silently (no response).
- Each connection derives fresh session keys, so no key reuse across sessions.

**After the handshake:** every message is a Noise transport message. Each handshake message and each transport message is one section 3 message.

## 5. Pairing

1. User opens the extension's pairing page. The extension asks the helper for an offer.
2. The helper generates a 32-byte random `psk` and a random 8-byte `pair_id`, remembers them with a **120 s expiry**, and returns the offer. The extension renders it as a QR code:

   ```
   otp-from-phone://pair?v=1&id=<pair_id b64url>&psk=<psk b64url>&name=<laptop name>

   (The scheme keeps hyphens: URI schemes may not contain underscores.)
   ```
3. User scans it in the phone app. The phone shows "Pair with <laptop name>?" and the user confirms.
4. The phone enters pairing mode: it accepts exactly one `XXpsk3` handshake using that `psk`, for at most 120 s and at most 3 failed attempts.
5. The helper connects over BLE and runs the handshake. Success means both sides now hold each other's static keys. Both store them.
6. The `psk` is discarded and cannot be reused.

**Static keys.** Each side has one long-term X25519 key pair.
- Phone: private key encrypted at rest with an Android Keystore AES-GCM key that does **not** require biometrics, because the channel must work with the screen off.
- Laptop: private key in the OS credential store (Windows DPAPI or Credential Manager; macOS Keychain).

**Unpairing.** Either side can send `unpair` over the channel and delete the peer's key. The phone UI lists paired laptops with a revoke button.

## 6. Application messages

Encoding: CBOR (compact, easy to extend). Every message is a map with:

| Key | Type | Meaning |
|---|---|---|
| `t` | text | message type |
| `id` | uint | request id, unique per session, echoed in the reply |

Unknown keys are ignored so minor versions can add fields. A message type the receiver does not know gets an `error` with `code = "unsupported"`.

### Messages

**`hello`** (both directions, first message after handshake). `{ t, id, proto: 1, app: "<version>" }`. Lets each side log the peer's version and negotiate optional features later. The phone adds `mtu`, the connection's ATT MTU if it knows it: Windows doesn't tell the helper, which sends 20-byte packets until then.

**`get_code`** helper to phone.

| Field | Meaning |
|---|---|
| `origin` | `https://sub.example.com` exactly as the extension read from the tab's **top-level** URL. Must be `https`. |
| `username` | optional hint: the value of the page's username field, if any |
| `icon` | optional bytes: the site's icon, a PNG of at most 48 px and about 3 KB, taken from Chrome's favicon cache. Display only. |

The icon is never used to match or decide anything, and it is never shown for the requesting site on
the approval screen (a look-alike site can send a real site's icon). The phone keeps it only when the request is
approved, under the registrable domain, and shows it in the accounts list. The extension sends it at
most once a month per host.

Phone behaviour:
1. Match `origin` to entries (section 7). No match returns `error: no_match`.
2. Show a notification and approval screen with the origin and, if several entries match, a picker (hint-matched entry preselected).
3. Require biometric (`BiometricPrompt` bound to the secret's Keystore key).
4. Compute the TOTP **at release time**. If fewer than 2 s remain in the period, wait for the next period so the code isn't stale on arrival.
5. Reply `code`.

**`code`** phone to helper. `{ t, id, code: "123456", valid_until: <unix ms>, label: "alice@example.com" }`. `label` lets the extension show which account was used.

**`enroll`** helper to phone, used during setup, after the user scanned the site's QR into the phone and typed the code on the site.

| Field | Meaning |
|---|---|
| `origin` | as above |
| `typed` | the 6 to 8 digits the user typed |
| `username` | optional |

Phone: look only at **unbound** entries. For each, compare `typed` with the code at the previous, current and next period. Exactly one match: show "Bind <entry> to <origin>?" and, on confirm, bind it. Zero or several matches return `error: no_match` or `ambiguous`. Rate-limit: 5 attempts per minute.

**`cancel`** helper to phone. `{ t, id, request }`: the answer to `get_code` number `request` is no longer wanted, so the phone stops asking the user. No reply. The code may already be on its way; the helper then ignores it. (An older phone answers `unsupported` and asks until its timeout.)

**`bound`** phone to helper. `{ t, id, label }`.

**`ping` / `pong`**: keepalive, every 30 s while idle. A missed pong marks the link dead and triggers reconnect (the 3 to 6 s discovery cost from the spike is paid only then).

**`unpair`**: either direction. The receiver deletes the peer's key and closes the link.

**`error`**: `{ t, id, code, message? }` with `code` one of:

| Code | Meaning |
|---|---|
| `no_match` | no entry for this origin |
| `denied` | user declined, or biometric failed or cancelled |
| `timeout` | user did not respond in 60 s |
| `busy` | another request is in progress (phone handles one at a time) |
| `locked_out` | too many failed biometric attempts |
| `rate_limited` | too many `enroll` attempts |
| `unsupported` | unknown message type |
| `malformed` | message failed to parse |

## 7. Entries and origin matching (phone side)

Entry: `{ id, issuer, account, secret, algorithm, digits, period, bindings[] }`, where `bindings[]` holds registrable domains (eTLD+1, via the Public Suffix List). An entry with no bindings is *unbound* (awaiting `enroll`).

Matching rules:
- The request's `origin` must be `https`. (Dev allowance for `http://localhost`, off in release builds.)
- Compute the registrable domain of the host and compare with `bindings[]` by exact string match. No fuzzy or "similar domain" matching, ever.
- Several matches: the user picks. A `username` hint that equals exactly one entry's `account` preselects it but still needs the biometric.
- An alias list (for example `login.microsoftonline.com` serving many sites) is a user-editable local table mapping an extra domain to an entry's bindings.

TOTP secrets are encrypted at rest with an Android Keystore AES-GCM key that requires user authentication (first drafted as per-use with a `CryptoObject`; implemented as a 10 s window after a strong biometric or device credential, see section 12). The key is invalidated by new biometric enrolment, so the app needs an encrypted export for recovery (section 10).

## 8. Native messaging (extension and helper)

JSON over stdio, using Chrome's length-prefixed framing.

| Direction | Message |
|---|---|
| ext to helper | `{ "cmd": "status" }` returns link state: `disconnected`, `connecting`, `connected` |
| ext to helper | `{ "cmd": "pair_begin" }` returns the offer URI to render as QR |
| ext to helper | `{ "cmd": "get_code", "origin": "...", "username": "...", "icon": "<base64 PNG>" }` (username, icon optional) |
| ext to helper | `{ "cmd": "enroll", "origin": "...", "typed": "123456" }` |
| helper to ext | `{ "event": "paired" }`, `{ "event": "link", "state": "..." }`, `{ "event": "code", "id": 1, "code": "...", "label": "..." }`, `{ "event": "error", "id": 1, "code": "..." }` |

Rules that matter for security:
- The **origin is taken by the extension's service worker from the tab it knows about** (`tab.url`, top-level frame only). It is never read from page JavaScript or a content-script message.
- A request is only sent in response to an explicit user action: the context-menu item or a toolbar click. A page script cannot trigger one. The exception is an address where the user turned on automatic requests (section 12).
- Chrome restricts which extension can start the helper through the `allowed_origins` field in the host manifest.

## 9. Session lifecycle (helper)

```
start
  -> load paired phone key
  -> scan for service UUID
  -> connect, discover, subscribe (3 to 6 s; hidden behind "connecting")
  -> IK handshake, hello
  -> ready: ping every 30 s
       link drops -> exponential backoff reconnect (1 s .. 30 s)
       laptop wakes from sleep -> assume link dead, reconnect
```

## 10. Open items and decisions

| # | Decision | Recommendation |
|---|---|---|
| 1 | One shared Rust protocol crate used by both the helper and the Android app (via UniFFI or `cargo-ndk`), or two implementations (Rust `snow` and Java `noise-java`) | Shared crate: one implementation cannot drift from itself. Costs a more complex Android build. Either way, ship test vectors. |
| 2 | CBOR vs JSON for messages | CBOR. With a shared crate the choice is invisible to Android anyway. |
| 3 | Biometric prompt on a locked phone | **Risk to test.** Android 14+ restricts full-screen intents to calling and alarm apps, so the phone may only be able to show a high-priority notification that the user taps. The spike should check what the experience is. |
| 4 | Backup and recovery | Encrypted export file (passphrase, Argon2id) is a minimum before anyone relies on this. Biometric enrolment invalidates the Keystore key, so recovery is a day-one need, not a nice-to-have. |
| 5 | Auto-submit after fill | Off by default. Fill only, for automatic requests too: a site that also submits by itself would see the code twice and refuse it. |

## 11. First implementation milestone

On top of the spike's GATT service: split into `REQ`/`RSP`, add fragmentation, run a hardcoded-key `Noise_IK` handshake, and send `hello` then `get_code` returning a fixed code. That proves the framing and the crypto across Rust and Android before pairing, entries, and biometrics are added.

## 12. Implementation notes (milestone 1)

Decisions made while implementing section 11 that the draft above leaves open or ambiguous:

- **Packet size.** "Assume 20 bytes if the MTU is unknown" is read as a 20-byte *GATT packet* (ATT MTU 23 minus 3), i.e. 1 header byte + 19 payload bytes. In general `packet = MTU - 3`, `payload = packet - 1`.
- **Plaintext limit.** The 4096-byte limit applies to the wire message, so a CBOR message may be at most 4080 bytes (Noise adds a 16-byte tag).
- **Authentication failure is fatal to the session.** A transport message that fails to decrypt (tamper, replay, reorder) resets the link; the phone closes the connection and the helper must run a new `IK` handshake. A message that decrypts but does not parse gets `error: malformed` / `unsupported` and the session continues.
- **Unknown helper on `IK`.** The phone completes message 1 to learn the static key, then stays silent if it is not paired. A handshake that fails to decrypt is also silent.
- **`hello`.** The helper sends it first; the phone replies with its own `hello` echoing the id. Ids are allocated per session by the helper starting at 1.
- **Origin check.** Both ends reject a non-`https` origin (`malformed` from the phone). The dev `http://localhost` allowance is not implemented.
- **Approval is two-step.** On `get_code` the phone engine raises an approval event and holds the request; the host calls approve (with the code) or deny. While one is pending, another `get_code`, from any computer, gets `busy`. The 60 s `timeout` is the host's job (the engine has no clock).
- **Request handles.** The helper's ids restart with every session, so they never leave the engine: the host sees a handle the phone makes up, unique across connections and never reused (it starts at a random number, so not after an app restart either). When a request's connection ends, the engine says so (`RequestCancelled`) and the host closes its approval screen. An approval that arrives too late is an error and releases nothing.
- **Several connections.** Anyone in range can connect, and several computers can be paired, so the engine keeps a separate session, partial message and MTU per connection (named by the central's address). A computer counts as connected only after its first authenticated transport message: `IK` message 1 can be recorded and replayed. It then replaces that computer's own older session, which Android may not have reported dead. The engine remembers at most 8 connections and forgets strangers first.
- **Test vectors.** `frag` and CBOR wire vectors are byte-exact in the unit tests. Noise handshake transcripts cannot be fixed because `snow` draws random ephemeral keys; with a single shared crate that is acceptable.
- **Milestone-1 keys** are the fixed `noise::dev` keys. They are public; nothing here is secure until pairing (section 5) exists.

### Pairing (milestone 2)

- **Roles.** The helper is the `XXpsk3` initiator and the phone the responder. The phone only serves `XXpsk3` while pairing mode is open (after the user confirms the scanned code) and only `IK` otherwise; the two are never mixed. Opening pairing mode drops every current session, and `IK` reconnects are not served while it is open.
- **Counting failures.** Only message 3 proves knowledge of the PSK, so only a failed message 3 counts toward the 3 attempts. Anything that is not a valid message 1 (for example an `IK` message from an already-paired laptop) is dropped without counting. A nearby attacker who completes message 1 can still burn the 3 attempts and close the window (a denial of service on the pairing window, not a way in); the user just scans a fresh code.
- **Confirmation.** The helper reads message 2 and sends message 3 before it can know the phone accepted the PSK. It therefore reports `Paired`, and persists the phone key, only after the phone's first authenticated reply (its `hello`). A rejected pairing never produces a stored key.
- **Expiry and single use.** The engines have no clock. The helper checks the 120 s deadline before each attempt; the phone calls `cancel_pairing` after 120 s. A successful pairing wipes the PSK on both sides, and a reused code gets no response.
- **`pair_id`** is carried in the QR code but not yet used. 
- **Which phone.** Every phone advertises the same service UUID and nothing else, so only the handshake tells ours from someone else's. The helper tries the phones in range one after the other, those that haven't failed first and then the one that failed longest ago, and disconnects from each that isn't ours. It only considers phones heard in the current scan: the platform's device list also holds addresses Android has since rotated away.
- **`unpair`** removes the sender's key from the receiver's list immediately, so the next `IK` attempt from that peer is rejected silently.

### Native messaging (milestone 3)

- **Daemon plus shim.** Section 9's long-lived session runs in `otp_from_phone_helper daemon`. The host Chrome
  starts (`otp_from_phone_helper chrome-extension://…`) is a stateless shim that relays each message to the
  daemon, so the link (and its 30 s pings) survives between clicks and service-worker restarts. If no
  daemon answers, the shim starts one (detached, no window, output to `daemon.log`) and waits up to 5 s.
  `setup` also registers `otp_from_phone_start` (a windowless launcher) under the user's `Run` key, so the
  daemon starts at sign-in and connects before the first click (`autostart on|off`).
  An OS lock on `daemon.lock` keeps it to one daemon. `shutdown` (token-authenticated, used by
  `otp_from_phone_helper stop` and before CLI commands that need Bluetooth) stops it.
- **Accounts and matching (section 7) on the phone.** Accounts come from `otpauth://totp` QR codes or a
  typed setup key (SHA-1/6/30). Binding is done in the app instead of with the `enroll` message.
  The app has a list of about 1,300 services and the domains they sign in on (`websites.tsv`, from
  2factorauth/twofactorauth): an entry whose issuer is on it is bound to that service's main domain when
  it is added, and on approval to another of its domains that asks. For any other service the user types
  the address, right after adding the entry or later from its menu. A
  `get_code` from a registrable domain with no bound entry, and not on the list for one, gets
  `no_match`, after a screen that says so and where to link one. It does not ask whether to link the
  requesting domain (an earlier version did): the user of a phishing site believes it is the real one,
  so asking them there protects nobody. The list can't be fooled that way, as a look-alike isn't on it.
  Only for a domain that already has an entry can "Use another account" add an unbound one to it. A
  phone with no entries at all answers `no_match` immediately. TOTP secrets are sealed with a
  per-use biometric Keystore key and opened through BiometricPrompt's CryptoObject. `enroll` is not
  implemented.
- **Several entries for one domain.** The phone remembers which entry last released a code for each
  domain and offers it first: straight to the biometric prompt, whose second button is "Use another
  account" (opens the picker). With no history yet, the picker comes first. `code` carries an
  optional `multi: true` (omitted when false, so older peers see no change) when the domain has
  several entries; the daemon passes it on as `multiple_accounts`, with `site` (the registrable
  domain).
- **Username hint (opt-in, per site).** Only after a `multiple_accounts` reply does the extension
  offer "remember which account you sign in with here". On acceptance Chrome grants that one site
  (`https://*.<site>/*`, from `optional_host_permissions`) and `watch.js` runs there, noting the value
  of the username/email field of the login form (never a password) in session storage for 15
  minutes. A later `get_code` for that site sends it as `username`; the phone offers the entry whose
  account name matches exactly, else the last used one. The hint only orders the choice: the
  biometric is still required. Declines are remembered per site; the setup page lists both.
- **One authentication per approval.** TOTP secrets use a Keystore key valid for 10 s after a strong
  biometric or device credential (`setUserAuthenticationParameters(10, BIOMETRIC_STRONG |
  DEVICE_CREDENTIAL)`). Locked phone: the request is shown over the lock screen and "Unlock to
  approve" + the unlock is the approval (a tap-only "Send / Use another account" when several
  accounts could be meant). Unlocked phone: one BiometricPrompt is the approval. A recent unlock
  alone never releases a code: the approval screen always needs one of those explicit actions. If
  the window has passed (or the unlock was a weak biometric such as some face unlocks), a
  fingerprint prompt follows. Secrets sealed with the earlier per-use key are re-sealed with the new
  key the first time they are used. This relaxes section 7's "biometric on every use" to "an explicit
  approval backed by an authentication within the last 10 s".
- **Locked phone.** BiometricPrompt over the keyguard is cancelled or never shown on many devices, so
  the approval activity calls `requestDismissKeyguard` (the user's normal unlock) before
  BiometricPrompt. It first shows the request over the lock screen (Deny / Unlock) and unlocks only
  on Unlock: with full-screen intents the activity opens and turns the screen on by itself, and an
  unlock requested with nobody looking is cancelled at once. A cancelled unlock returns to the
  request instead of answering `denied`; an ignored request times out after 60 s.
- **Shim to daemon** is localhost TCP rather than a named pipe: portable and testable. The daemon binds
  `127.0.0.1:0`, writes `{port, token, pid}` to `daemon.json` in the key directory (atomic, `0600` on Unix),
  and requires the 32-byte random token, compared in constant time, on every request. One JSON line each
  way per connection; requests over 64 KB or slower than 5 s are dropped unanswered. The trust boundary
  is the user account, the same as the key files.
- **Implemented commands:** `status` → `{event:"link", state, message}` with state `connecting |
  connected | disconnected | not_paired | pairing` and a sentence for the UI; `get_code` →
  `{event:"code", code, label, valid_until}` or `{event:"error", code, message}`; `pair_begin` →
  `{event:"pair_offer", uri, name, svg, expires_in}` (only while not paired, else `already_paired`);
  `pair_cancel`; `unpair` → `{event:"unpaired", told_phone}`. `enroll` answers `unsupported`.
- **Pairing from the extension.** The daemon runs before any phone is paired. On `pair_begin` it
  issues the section 5 offer (and its QR code as SVG), then retries the `XXpsk3` handshake every few
  seconds until the phone, having scanned the code and opened pairing mode, accepts, or the 120 s
  expire. Attempts before the phone is ready are ignored by it and do not count as failures. The CLI
  `pair` retries the same way, so neither needs an Enter key press any more.
- **Extra error codes** on this hop: `daemon_not_running`, `phone_unreachable` (connect failed), `link_lost`
  (dropped mid-request), `not_paired`, `unauthorized`, `helper_error`, plus the phone's own codes.
- **One request at a time.** A `get_code` while another awaits approval gets `busy` from the daemon
  without reaching the phone. A request that arrives while the link is down cuts the reconnect backoff
  short. If that attempt fails, the request gets `phone_unreachable`.
- **Automatic requests (opt-in, per address).** After filling a clear code box the extension offers to ask
  by itself there next time. On acceptance Chrome grants that exact address (`https://<host>/*`, not the
  whole domain, where other people's pages may live) and `auto.js` runs there. When the page in front of
  the user shows an authenticator code box, it says so once per page; the service worker takes the origin
  from the tab as usual, and asks only if the tab is active. A decline, a timeout or `no_match` pauses
  the address until the user clicks the icon, so a mistake or a page that keeps reloading can't keep the
  phone buzzing. A sign-in from somewhere else can't cause a request: only this computer's browser asks.
  A box labelled as wanting an emailed, texted or recovery code doesn't count, but a page that says so
  only in its text can still cause an unneeded request.
- **Backup file (section 10, item 4).** All accounts with their sites and names, in CBOR, encrypted with
  XChaCha20-Poly1305 under a key from Argon2id (64 MiB, 3 passes) over the user's passphrase (12 characters
  or more). `backup.rs` has the layout. Paired computers and the phone's own key are left out. Android's
  own backup and phone-to-phone copy are off: they would bring data without the Keystore keys it needs.
- **Advertising.** All day, mostly with no computer near, so once a second (Android's low-power mode).
  Four times a second for 2 minutes after a computer was lost or Bluetooth came on, ten times while
  pairing. It goes on while connected, as the phone may not notice that a link died.
- **Giving up.** While the phone asks, the extension checks each second that the tab still exists and
  still shows its code box. When the tab is closed, or the box has been gone for 4 s (the user typed the
  code by hand, or left), it closes the native port. That travels by itself: the shim exits, its
  connection to the daemon closes, and the link task sends `cancel`. Only the wait for the phone is
  interrupted, never a write: half a message would break the encrypted session. For automatic requests,
  giving up twice in a row counts as a decline.
- **Fill.** The extension reads the origin from `tab.url` at click time (activeTab, no host permissions),
  fills only the top frame, and checks `location.origin` again in the page before filling, so a tab that
  navigated to another site while the user was approving is not filled. Field choice (`boxes.js`, shared with `auto.js`): the box the user
  right-clicked; else `autocomplete="one-time-code"`; else the box whose name, id or label says "code"
  most clearly; else a box that says nothing about itself, if it is focused or the only one. Boxes
  that say they are something else (search, email, zip or promo code, ...) are never guessed, focused
  or not. Split one-digit boxes are filled in order. With no candidate the code is shown in an overlay
  to copy, rather than guessed into a wrong field.
