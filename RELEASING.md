# Releasing

## Every release

1. Set the same version in `Cargo.toml` (`[workspace.package] version`) and `extension/manifest.json`.
   If the extension now needs the new helper, also raise `MIN_HELPER_VERSION` in `extension/setup.js`.
2. Commit, then tag and push:

       git tag v0.5.0
       git push origin main v0.5.0

3. GitHub Actions (*Release* workflow) tests, builds `OTP_from_phone_Setup.exe` and
   `OTP_from_phone_extension-<version>.zip`, and publishes them as a GitHub release. The extension's
   download button always points at the latest release, so nothing else needs updating.
4. Chrome Web Store: *Developer Dashboard -> your item -> Package -> Upload new package*, choose the
   release's extension zip, submit for review.
5. Phone app (when it changed): bump `versionCode`/`versionName` in `android/app/build.gradle.kts`,
   build a signed bundle in Android Studio, upload it in Play Console.

## Once, before the first public release

- **Repository:** create it as public at https://github.com/xiancong88/otp_from_phone and push. The
  setup page's *Download for Windows* button points there (`HELPER_DOWNLOAD` in
  `extension/setup.js`); update that if the repository moves.
- **Chrome Web Store** (US$5 once): upload the extension zip from a first release. The listing must
  say the extension needs the free Windows helper and link to the releases page.
- **Store extension id:** the store assigns the extension a new id. Put it in `STORE_EXTENSION_ID` in
  `helper/src/nmhost.rs`, release again: the helper then accepts both the store copy and your unpacked
  developer copy.
- **Code signing (optional, free for open source):** apply at https://signpath.org, then add their
  GitHub action to `.github/workflows/release.yml` where it says so. Unsigned installers work, but
  Windows shows *Windows protected your PC* (users click *More info -> Run anyway*).
- **winget (optional):** submit a manifest for the installer to https://github.com/microsoft/winget-pkgs
  so people can run `winget install` (wingetcreate does it for you).
