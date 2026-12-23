; Windows installer for the OTP from phone helper (Inno Setup 6: https://jrsoftware.org/isinfo.php).
;
; Installs for the current user only (no admin prompt) into %LOCALAPPDATA%\otp_from_phone, the same place
; `otp_from_phone_helper setup` uses, then registers the helper with Chrome and Edge, starts it at sign-in
; and starts it now. The extension itself comes from the Chrome Web Store.
;
; Build (the release workflow does this):
;   cargo build -p otp_from_phone_helper --release
;   iscc /DAppVersion=0.5.0 installer\otp_from_phone.iss
; Output: installer\Output\OTP_from_phone_Setup.exe

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#define Bin "..\target\release"

[Setup]
; Keep this AppId forever: Windows uses it to recognise upgrades and the uninstaller.
AppId={{6F3B2C1E-8A4D-4E7B-9C2F-0B5D7E1A9C34}
AppName=OTP from phone
AppVersion={#AppVersion}
AppVerName=OTP from phone helper {#AppVersion}
AppPublisher=OTP from phone
AppPublisherURL=https://buymeacoffee.com/xiancong88g
VersionInfoVersion={#AppVersion}
DefaultDirName={localappdata}\otp_from_phone
DisableDirPage=yes
DisableProgramGroupPage=yes
DisableReadyPage=yes
PrivilegesRequired=lowest
OutputBaseFilename=OTP_from_phone_Setup
SetupIconFile=otp.ico
UninstallDisplayIcon={app}\otp_from_phone_helper.exe
UninstallDisplayName=OTP from phone helper
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; The helper's own steps below replace files that may be running; we stop it first instead.
CloseApplications=no

[Files]
Source: "{#Bin}\otp_from_phone_helper.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Bin}\otp_from_phone_start.exe"; DestDir: "{app}"; Flags: ignoreversion

[Run]
Filename: "{app}\otp_from_phone_helper.exe"; Parameters: "install-host --browser chrome"; Flags: runhidden; StatusMsg: "Connecting to Chrome…"
Filename: "{app}\otp_from_phone_helper.exe"; Parameters: "install-host --browser edge"; Flags: runhidden; StatusMsg: "Connecting to Edge…"
Filename: "{app}\otp_from_phone_helper.exe"; Parameters: "autostart on"; Flags: runhidden
Filename: "{app}\otp_from_phone_helper.exe"; Parameters: "start"; Flags: runhidden; StatusMsg: "Starting…"

[UninstallRun]
Filename: "{app}\otp_from_phone_helper.exe"; Parameters: "autostart off"; Flags: runhidden; RunOnceId: "autostart"
Filename: "{app}\otp_from_phone_helper.exe"; Parameters: "stop"; Flags: runhidden; RunOnceId: "stop"
Filename: "{app}\otp_from_phone_helper.exe"; Parameters: "uninstall-host --browser chrome"; Flags: runhidden; RunOnceId: "chrome"
Filename: "{app}\otp_from_phone_helper.exe"; Parameters: "uninstall-host --browser edge"; Flags: runhidden; RunOnceId: "edge"

[UninstallDelete]
; Left by `otp_from_phone_helper setup` (developer installs); the pairing keys in %APPDATA%\otp_from_phone stay,
; so reinstalling keeps the phone paired.
Type: filesandordirs; Name: "{app}\extension"

[Messages]
FinishedLabelNoIcons=The helper is installed and running. Go back to the extension's setup page in Chrome: it continues by itself.

[Code]
// An earlier version's background helper holds its files open: stop it before copying.
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code: Integer;
begin
  if FileExists(ExpandConstant('{app}\otp_from_phone_helper.exe')) then
    Exec(ExpandConstant('{app}\otp_from_phone_helper.exe'), 'stop', '', SW_HIDE, ewWaitUntilTerminated, Code);
  Result := '';
end;
