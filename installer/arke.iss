; ArkeX's installer (Inno Setup 6.7.4 or later; 6.6 brought dark mode).
;
;   iscc /DAppVersion=0.4.0 /DArch=x64 /DSourceExe=..\dist\arkex-0.4.0.exe /O..\dist installer\arke.iss
;
; `cargo xtask build` runs this when Inno Setup is installed. It installs for the current user by
; default (%LOCALAPPDATA%\Programs\ArkeX, no administrator approval); the first dialog also offers
; "all users" (Program Files). Besides the files it only writes the uninstall entry Windows lists
; under Settings > Apps, and for all users ArkeX's COM class (see [Registry]).
;
; ArkeX's own updater runs a newer setup with /VERYSILENT /SUPPRESSMSGBOXES /NORESTART
; /NOREDIRECTIONGUARD, and /LAUNCH to start ArkeX again when it is done (with /BACKGROUND: in the
; background, no window). Without /LAUNCH (ArkeX was quit) nothing starts; the next start is the new
; version.
;
; RedirectionGuard (#406): Inno Setup 6.7.0 and later turn on this Windows mitigation for Setup,
; and a process with it can't follow junctions a standard user made (Scoop's `current`: os error
; 448). 6.7.0 to 6.7.3 pass it on to the ArkeX started by [Run], and so does 6.7.4 when Setup didn't
; have to ask for elevation, as in a per-user install; ArkeX then starts itself again through the
; desktop shell (crates/app/src/platform/windows/redirection_guard.rs). An update is per-user and
; silent, so the updater turns the mitigation off for it (/NOREDIRECTIONGUARD); an install started
; by hand keeps it.
; Uninstalling runs `arkex.exe --uninstall --quiet` first, which undoes what ArkeX changed itself
; (the search service, "Open folders in ArkeX", saved passwords, its data folders). Settings are
; kept or removed as asked; /KEEPSETTINGS or /REMOVESETTINGS answer for the in-app "Remove ArkeX".

; 6.7.0 to 6.7.3 pass RedirectionGuard on to the programs [Run] starts (see above).
#if Ver < EncodeVer(6,7,4)
  #error Inno Setup 6.7.4 or later is needed (6.7.0 to 6.7.3 pass RedirectionGuard on to ArkeX, #406)
#endif

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef Arch
  #define Arch "x64"
#endif
; Previews only: /DWizardMode=light or dark; releases follow Windows (dynamic).
#ifndef WizardMode
  #define WizardMode "dynamic"
#endif
#ifndef SourceExe
  #error Pass /DSourceExe=<path to arkex.exe>
#endif
#if Arch == "arm64"
  #define ArchSuffix "-arm64"
  #define ArchAllowed "arm64"
#else
  #define ArchSuffix ""
  #define ArchAllowed "x64compatible"
#endif

[Setup]
AppId={{622EBC39-1834-4E42-9646-FC72B78CF1E8}
AppName=ArkeX
AppVersion={#AppVersion}
AppVerName=ArkeX {#AppVersion}
AppPublisher=ArkeX contributors
AppPublisherURL=https://github.com/wmltogether/ArkeX
AppSupportURL=https://github.com/wmltogether/ArkeX/issues
AppUpdatesURL=https://github.com/wmltogether/ArkeX/releases
VersionInfoVersion={#Copy(AppVersion, 1, Pos("-", AppVersion + "-") - 1)}
VersionInfoProductName=ArkeX
VersionInfoDescription=ArkeX setup
DefaultDirName={autopf}\ArkeX
DisableProgramGroupPage=yes
DisableReadyPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed={#ArchAllowed}
ArchitecturesInstallIn64BitMode={#ArchAllowed}
MinVersion=10.0.17763
OutputBaseFilename=arkex-{#AppVersion}{#ArchSuffix}-setup
SetupIconFile=..\crates\app\assets\brand\arke.ico
UninstallDisplayIcon={app}\arkex.exe
UninstallDisplayName=ArkeX
WizardStyle=modern {#WizardMode}
WizardSizePercent=100
WizardImageFile=wizard-100.bmp,wizard-125.bmp,wizard-150.bmp,wizard-175.bmp,wizard-200.bmp
WizardSmallImageFile=wizard-small-100.bmp,wizard-small-125.bmp,wizard-small-150.bmp,wizard-small-175.bmp,wizard-small-200.bmp
; Dynamic mode takes separate images for dark; the transparent ones work on both backgrounds.
WizardImageFileDynamicDark=wizard-100.bmp,wizard-125.bmp,wizard-150.bmp,wizard-175.bmp,wizard-200.bmp
WizardSmallImageFileDynamicDark=wizard-small-100.bmp,wizard-small-125.bmp,wizard-small-150.bmp,wizard-small-175.bmp,wizard-small-200.bmp
WizardImageAlphaFormat=defined
WizardImageStretch=no
WizardImageBackColor=$fbfbfb
WizardImageBackColorDynamicDark=$272727
Compression=lzma2/max
SolidCompression=yes
; ArkeX is asked to quit first (PrepareToInstall); whatever is left is closed by Windows.
CloseApplications=force
CloseApplicationsFilter=arkex.exe
RestartApplications=no

; Traditional and Simplified Chinese when this Inno Setup has them (they ship as unofficial
; translations in some versions).
#define ZhTw FileExists(CompilerPath + "Languages\ChineseTraditional.isl")
#define ZhCn FileExists(CompilerPath + "Languages\ChineseSimplified.isl")

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
#if ZhTw
Name: "zhtw"; MessagesFile: "compiler:Languages\ChineseTraditional.isl"
#endif
#if ZhCn
Name: "zhcn"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"
#endif

[Messages]
; The tasks page starts the install (no Ready page), and its button says so.
en.SelectTasksLabel2=Select the additional tasks you would like Setup to perform while installing [name], then click Install.
#if Arch == "arm64"
; What Setup says on a PC `ArchitecturesAllowed` leaves out (a Windows too old has a message of its
; own). Its usual text blames the version of Windows (#1507).
en.WindowsVersionNotSupported=This is the ARM64 version of ArkeX, for Windows PCs with an ARM processor. This PC needs the other one: arkex-setup.exe, on the same download page.
#if ZhTw
zhtw.WindowsVersionNotSupported=這是 ArkeX 的 ARM64 版，給使用 ARM 處理器的 Windows 電腦。這台電腦要用另一個安裝檔：同一個下載頁的 arkex-setup.exe。
#endif
#if ZhCn
zhcn.WindowsVersionNotSupported=这是 ArkeX 的 ARM64 版，给使用 ARM 处理器的 Windows 电脑。这台电脑要用另一个安装包：同一个下载页的 arkex-setup.exe。
#endif
#endif

[CustomMessages]
en.KeepSettings=Keep your ArkeX settings, pinned folders and workspaces for next time?
#if ZhTw
zhtw.KeepSettings=要保留 ArkeX 的設定、釘選的資料夾和工作區，下次安裝時繼續使用嗎？
#endif
#if ZhCn
zhcn.KeepSettings=要保留 ArkeX 的设置、固定的文件夹和工作区，下次安装时继续使用吗？
#endif

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "arkex.exe"; Flags: ignoreversion

[Icons]
; The installed copy's AppUserModelID (`crates/platform/src/windows/app_id.rs`): pinned from
; these, ArkeX shares the taskbar button of its windows (#589).
Name: "{autoprograms}\ArkeX"; Filename: "{app}\arkex.exe"; AppUserModelID: "wmltogether.ArkeX"
Name: "{autodesktop}\ArkeX"; Filename: "{app}\arkex.exe"; AppUserModelID: "wmltogether.ArkeX"; Tasks: desktopicon

[Registry]
; All users only (#451): "Open folders in ArkeX" points folders at ArkeX's COM class from HKCU, but a
; program running as administrator doesn't read per-user COM classes, so it got "Class not
; registered". The class in HKLM lets it reach ArkeX; RunAs "Interactive User" makes COM start
; arkex.exe as the signed-in user, never as administrator. On its own (the setting off) nothing uses
; it. Uninstalling deletes both keys.
Root: HKLM; Subkey: "Software\Classes\CLSID\{{CB343625-940D-4FF9-934E-BF699D729ED6}"; ValueType: string; ValueName: ""; ValueData: "ArkeX"; Flags: uninsdeletekey; Check: IsAdminInstallMode
Root: HKLM; Subkey: "Software\Classes\CLSID\{{CB343625-940D-4FF9-934E-BF699D729ED6}"; ValueType: string; ValueName: "AppID"; ValueData: "{{CB343625-940D-4FF9-934E-BF699D729ED6}"; Check: IsAdminInstallMode
Root: HKLM; Subkey: "Software\Classes\CLSID\{{CB343625-940D-4FF9-934E-BF699D729ED6}\LocalServer32"; ValueType: string; ValueName: ""; ValueData: """{app}\arkex.exe"""; Check: IsAdminInstallMode
Root: HKLM; Subkey: "Software\Classes\AppID\{{CB343625-940D-4FF9-934E-BF699D729ED6}"; ValueType: string; ValueName: "RunAs"; ValueData: "Interactive User"; Flags: uninsdeletekey; Check: IsAdminInstallMode

[Run]
; Each ArkeX started here says so (`--from-setup`, and 0 in `--after-update 0`): it starts itself
; again through the desktop shell, or the programs it opens stay tied to Setup (#414).
Filename: "{app}\arkex.exe"; Parameters: "--from-setup"; Description: "{cm:LaunchProgram,ArkeX}"; Flags: nowait postinstall skipifsilent runasoriginaluser
; After an update ArkeX reopens the tabs that were open (`--after-update`; 0: the old process is
; already gone, there is nothing to wait for).
Filename: "{app}\arkex.exe"; Parameters: "--after-update 0"; Check: LaunchAfterUpdate; Flags: nowait runasoriginaluser
; Updated while ArkeX ran in the background with no window open: back in the background.
Filename: "{app}\arkex.exe"; Parameters: "--from-setup --background"; Check: LaunchInBackground; Flags: nowait runasoriginaluser

[Code]
var
  KeepSettings: Boolean;

function HasParam(Name: String): Boolean;
begin
  Result := Pos(Uppercase(Name), Uppercase(GetCmdTail)) > 0;
end;

{ ArkeX's updater passes /LAUNCH so the new version starts when the silent update is done. }
function LaunchAfterUpdate: Boolean;
begin
  Result := WizardSilent and HasParam('/LAUNCH') and not HasParam('/BACKGROUND');
end;

{ /LAUNCH /BACKGROUND: ArkeX ran in the background with no window, and goes back to that. }
function LaunchInBackground: Boolean;
begin
  Result := WizardSilent and HasParam('/LAUNCH') and HasParam('/BACKGROUND');
end;

{ Without the Ready page, the page before it starts the install: say so on its button. }
procedure CurPageChanged(CurPageID: Integer);
begin
  if CurPageID = wpSelectTasks then
    WizardForm.NextButton.Caption := SetupMessage(msgButtonInstall);
end;

{ Ask a running ArkeX to quit before its exe is replaced. Nothing happens when none is running. }
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code: Integer;
begin
  Result := '';
  if FileExists(ExpandConstant('{app}\arkex.exe')) then
  begin
    { Returns once ArkeX is gone (up to 10 s); whatever is left is closed by Windows. }
    Exec(ExpandConstant('{app}\arkex.exe'), '--quit', '', SW_HIDE, ewWaitUntilTerminated, Code);
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Params: String;
  Code, I: Integer;
begin
  if CurUninstallStep = usUninstall then
  begin
    if HasParam('/KEEPSETTINGS') then
      KeepSettings := True
    else if HasParam('/REMOVESETTINGS') then
      KeepSettings := False
    else if UninstallSilent then
      KeepSettings := True
    else
      KeepSettings := MsgBox(CustomMessage('KeepSettings'), mbConfirmation, MB_YESNO) = IDYES;
    Params := '--uninstall --quiet';
    if KeepSettings then
      Params := Params + ' --keep-settings';
    Exec(ExpandConstant('{app}\arkex.exe'), Params, '', SW_HIDE, ewWaitUntilTerminated, Code);
    { ArkeX has quit, but Windows may hold its exe a moment longer: wait until it can go. }
    for I := 1 to 30 do
    begin
      if not FileExists(ExpandConstant('{app}\arkex.exe')) then
        Break;
      if DeleteFile(ExpandConstant('{app}\arkex.exe')) then
        Break;
      Sleep(500);
    end;
  end;
end;
