# OTP from phone

Fill two-factor sign-in codes in Chrome from your Android phone. Click the extension on a code page,
approve on your phone with your fingerprint, and the code is filled in. Phone and laptop talk directly
over Bluetooth, end-to-end encrypted: no server, no account, no internet needed.

## Install

1. **Chrome extension:** from the Chrome Web Store. Its setup page opens and walks you through the rest.
2. **Windows helper:** the setup page's *Download for Windows* button (or the latest
   [release](../../releases/latest)'s `OTP_from_phone_Setup.exe`). It installs for your user only, with
   no admin rights, lets Chrome talk to Bluetooth, and starts by itself when you sign in. Remove it any
   time from Windows *Settings -> Apps*.
3. **Phone app:** OTP from phone on Google Play. Pair it from the setup page's QR code.

## Build from source

See [BUILD.md](BUILD.md); releases: [RELEASING.md](RELEASING.md); design: [PROTOCOL.md](PROTOCOL.md).

    crates/otp_from_phone_proto   fragmentation, Noise (snow), CBOR messages, pairing, sans-IO helper/phone engines
    crates/otp_from_phone_ffi     UniFFI bridge exposing the phone engine to Kotlin
    helper/               Windows/desktop BLE central using the engine (btleplug); also the daemon
                          that holds the phone link and the native-messaging host for the extension
    extension/            Chrome MV3 extension: click -> code from the phone -> filled
    android/              phone app: GATT server, accounts, codes, approvals  (see android/README.md)
    installer/            Windows installer for the helper (Inno Setup)
    tools/extension-tests the extension in a real browser: which box it fills, when it asks
    tools/update-websites.py  refreshes the app's list of services and their websites
    tools/uniffi-bindgen  Kotlin binding generator (outside the workspace)
    tools/web-bluetooth-spike  the original Web Bluetooth spike, kept for reference

    cargo test --workspace

## Support

OTP from phone is free, with no ads and no tracking. If it saves you time, you can support its
development:

- ☕ [Buy me a coffee](https://buymeacoffee.com/xiancong88g)

Thank you!

## Licence

Copyright (C) 2026 Xiancong Yong.

This program is free software: you can redistribute it and/or modify it under the terms of the GNU
General Public License as published by the Free Software Foundation, either version 3 of the License,
or (at your option) any later version. It is distributed WITHOUT ANY WARRANTY; see [LICENSE](LICENSE).

**Additional permission (GPL section 7):** you may link and distribute the Android app with Google Play
services, Google Play Billing and Google ML Kit libraries, and convey the result, even though those
libraries are not under the GPL.

The list of services and their websites comes from
[2factorauth/twofactorauth](https://github.com/2factorauth/twofactorauth) (MIT; its licence is in the file).

**Name and logo:** the licence covers the code, not the name "OTP from phone" or its icon. If you
publish a modified version, give it your own name and icon so people can tell it apart from this one.
