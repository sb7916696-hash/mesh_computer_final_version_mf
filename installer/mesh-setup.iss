; Mesh-Compute Windows Inno Setup Script
; Builds standalone installer: MeshComputeSetup.exe
; Supported OS: Windows 7 SP1, Windows 8, Windows 8.1, Windows 10, Windows 11 (x64)

#define MyAppName "Mesh-Compute"
#define MyAppVersion "1.0.0"
#define MyAppPublisher "Mesh-Compute Project"
#define MyAppURL "https://github.com/mesh-compute/mesh-compute"
#define MyAppExeName "mesh-desktop.exe"
; Repo root, resolved from this .iss file (installer/..), so the script is portable.
#define SourceDir ExtractFileDir(ExtractFileDir(SourcePath))

[Setup]
AppId={{5E4B9D21-7A3C-4E1B-94C0-8B39B219FA77}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}
AppUpdatesURL={#MyAppURL}
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
AllowNoIcons=yes
OutputDir={#SourceDir}\installer\dist
OutputBaseFilename=MeshComputeSetup-v{#MyAppVersion}
SetupIconFile={#SourceDir}\apps\desktop\src-tauri\icons\icon.ico
Compression=lzma2/fast
LZMAUseSeparateProcess=no
LZMANumBlockThreads=2
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=6.1sp1
PrivilegesRequired=admin
ChangesEnvironment=yes
UninstallDisplayIcon={app}\icon.ico
DisableProgramGroupPage=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"
Name: "addtopath"; Description: "Add Mesh-Compute CLI to System PATH (recommended)"; GroupDescription: "System Integration:"; Flags: checkedonce
Name: "quietfirewall"; Description: "Stop Windows asking about every program that opens a port. It still blocks them. Applies to all programs on this laptop"; GroupDescription: "System Integration:"; Flags: unchecked
Name: "virtualdisplay"; Description: "Add a virtual display, so streamed games run off your screen (installs a display driver)"; GroupDescription: "Game streaming:"
Name: "installmoonlight"; Description: "Install the Moonlight player on this PC (lets this desktop play games from other Mesh-Compute hosts)"; GroupDescription: "Players:"; Flags: checkedonce

[Dirs]
; Application data directories
Name: "{commonappdata}\MeshCompute"; Permissions: users-full
Name: "{commonappdata}\MeshCompute\data"; Permissions: users-full
Name: "{commonappdata}\MeshCompute\logs"; Permissions: users-full
Name: "{commonappdata}\MeshCompute\workspaces"; Permissions: users-full
; Holds scripts that run as administrator, so only administrators may change it.
Name: "{app}\config"
Name: "{app}\workloads"; Permissions: users-full
; Sunshine writes its own config (credentials, apps.json, sunshine.conf) into
; `config` beside its executable. It runs as the logged-in user, not as admin,
; so that folder must stay writable after setup elevates.
Name: "{app}\sunshine\config"; Permissions: users-full

[Files]
; Virtual display driver (MIT, signed by SignPath Foundation) and FFmpeg (GPL),
; which reads that display for the stream.
Source: "{#SourceDir}\installer\redist\vdd\*"; DestDir: "{app}\vdd"; Flags: ignoreversion
Source: "{#SourceDir}\installer\virtual-display.ps1"; DestDir: "{app}\config"; Flags: ignoreversion
Source: "{#SourceDir}\installer\redist\ffmpeg\*"; DestDir: "{app}\ffmpeg"; Flags: ignoreversion
; Core binaries. Tauri links WebView2Loader statically on x64, so no loader
; DLL ships with the app; the WebView2 runtime itself is handled below.
Source: "{#SourceDir}\target\release\mesh-desktop.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\target\release\mesh-daemon.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\target\release\mesh-agent.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\target\release\mesh.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\target\release\mesh-launch.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\target\release\mesh-guest.exe"; DestDir: "{app}"; Flags: ignoreversion

; Redistributable WebView2 Runtime Bootstrapper (Available for Windows 7 / 8 if needed)
Source: "{#SourceDir}\installer\MicrosoftEdgeWebview2Setup.exe"; DestDir: "{app}\redist"; DestName: "WebView2Setup.exe"; Flags: ignoreversion

; Launchers and Scripts
Source: "{#SourceDir}\mesh-launcher.vbs"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\start-mesh.cmd"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\start-mesh-server.cmd"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\start-mesh.ps1"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\apps\desktop\src-tauri\icons\icon.ico"; DestDir: "{app}"; DestName: "icon.ico"; Flags: ignoreversion

; Configurations
Source: "{#SourceDir}\config\agent.toml"; DestDir: "{app}\config"; Flags: ignoreversion
Source: "{#SourceDir}\config\default.toml"; DestDir: "{app}\config"; Flags: ignoreversion
Source: "{#SourceDir}\installer\register-permissions.ps1"; DestDir: "{app}\config"; Flags: ignoreversion

; Stream host: the official Sunshine x64 portable build, placed beside the
; daemon as `{app}\sunshine`. Mesh-Compute starts and stops it on demand (it
; is not installed as a service); the daemon looks for this copy first.
Source: "{#SourceDir}\installer\redist\sunshine\*"; DestDir: "{app}\sunshine"; Flags: ignoreversion recursesubdirs createallsubdirs

; llama.cpp runtime (llama-server + ggml-rpc-server) used by the LLM harness
; and the layer-split path; the daemon finds it in `{app}\llama.cpp`.
Source: "{#SourceDir}\installer\redist\llama.cpp\*"; DestDir: "{app}\llama.cpp"; Flags: ignoreversion recursesubdirs createallsubdirs

; Mobile app for phones and tablets: one all-in-one Mesh-Compute APK with
; built-in cloud gaming player and touch controls (no separate Moonlight app
; required). Copy to the phone and install.
Source: "{#SourceDir}\installer\redist\android\*"; DestDir: "{app}\mobile"; Flags: ignoreversion

; Moonlight player installer for Windows; run from [Run] unless deselected in
; the Players task above.
Source: "{#SourceDir}\installer\redist\windows\MoonlightSetup-6.2.0.exe"; DestDir: "{app}\redist"; DestName: "MoonlightSetup.exe"; Flags: ignoreversion

; Licences of the programs included here
Source: "{#SourceDir}\installer\licenses\*"; DestDir: "{app}\licenses"; Flags: ignoreversion

; Shares one Python job between the laptops
Source: "{#SourceDir}\python\mesh.py"; DestDir: "{app}\python"; Flags: ignoreversion

; Workloads and Test Suite
Source: "{#SourceDir}\workloads\*"; DestDir: "{app}\workloads"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
; Start Menu Shortcuts
Name: "{group}\{#MyAppName}"; Filename: "{app}\mesh-desktop.exe"; IconFilename: "{app}\icon.ico"; Comment: "Mesh-Compute Distributed Cluster Control Plane"
Name: "{group}\Mesh-Compute Server (No GUI)"; Filename: "{app}\start-mesh-server.cmd"; IconFilename: "{app}\icon.ico"; Comment: "Run Mesh-Compute coordinator, LLM server, and game stream server in console log mode without GUI"
Name: "{group}\Mesh-Compute CLI"; Filename: "cmd.exe"; Parameters: "/K ""{app}\mesh.exe --help"""; IconFilename: "{app}\icon.ico"; Comment: "Mesh-Compute Command Line Interface"
Name: "{group}\Mesh-Compute Mobile App (APK)"; Filename: "{app}\mobile"; Comment: "Folder with the all-in-one Mesh-Compute Android APK for phones and tablets"
Name: "{group}\{cm:UninstallProgram,{#MyAppName}}"; Filename: "{uninstallexe}"

; Desktop Shortcut (Direct native GUI launch - No console windows, no tabs)
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\mesh-desktop.exe"; IconFilename: "{app}\icon.ico"; Tasks: desktopicon; Comment: "Mesh-Compute Distributed Cluster Control Plane"

[Registry]
; Add to system PATH if task is selected
Root: HKLM; Subkey: "SYSTEM\CurrentControlSet\Control\Session Manager\Environment"; \
    ValueType: expandsz; ValueName: "Path"; ValueData: "{olddata};{app}"; \
    Tasks: addtopath; Check: NeedsAddPath(ExpandConstant('{app}'))

; Register Application Path for Start/Run dialog
Root: HKLM; Subkey: "SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\mesh.exe"; \
    ValueType: string; ValueName: ""; ValueData: "{app}\mesh.exe"; Flags: uninsdeletekey
Root: HKLM; Subkey: "SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\mesh.exe"; \
    ValueType: string; ValueName: "Path"; ValueData: "{app}"; Flags: uninsdeletekey
Root: HKLM; Subkey: "SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\mesh-desktop.exe"; \
    ValueType: string; ValueName: ""; ValueData: "{app}\mesh-desktop.exe"; Flags: uninsdeletekey

[Run]
; Older versions let everyone change this folder. Before anything in it is run.
Filename: "{sys}\icacls.exe"; Parameters: """{app}\config"" /reset /T /C /Q"; Flags: runhidden waituntilterminated
; Lets this laptop run other laptops' programs. Built into Windows; left on at uninstall because other apps may use it.
Filename: "powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -Command ""Enable-WindowsOptionalFeature -Online -FeatureName Client-ProjFS -NoRestart"""; StatusMsg: "Switching on Windows Projected File System..."; Flags: runhidden waituntilterminated
; Install the WebView2 runtime if the machine does not already have it. Without
; it, mesh-desktop starts but renders a blank window. This must run before the
; app launch below, and it is skipped when the runtime is already present.
Filename: "{app}\redist\WebView2Setup.exe"; Parameters: "/silent /install"; \
    StatusMsg: "Installing the Microsoft Edge WebView2 Runtime..."; \
    Flags: runhidden waituntilterminated; Check: not WebView2RuntimeInstalled
; Configure every Windows Firewall rule once, as Administrator, during setup:
; coordinator, gRPC, discovery, the local LLM API, the llama.cpp RPC range that
; a layer split needs (TCP 50052-50064), Sunshine's stream ports 47984/47989/
; 47990/48010 + UDP 47998-48000/48002/48010 (plus a program rule for the bundled
; sunshine.exe), and the app/llama.cpp binaries. Doing it here means the first
; launch from the Start menu is already reachable; the app re-checks at start-up
; and re-asks if anything is missing.
Filename: "powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File ""{app}\config\register-permissions.ps1"" -InstallDir ""{app}"" -Questions {code:Questions}"; StatusMsg: "Configuring Windows Firewall rules, LAN discovery ports, and app permissions..."; Flags: runhidden waituntilterminated
; The virtual display: the driver needs admin, its layout belongs to the user.
Filename: "powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -File ""{app}\config\virtual-display.ps1"" -Action install -InstallDir ""{app}"""; StatusMsg: "Installing the virtual display driver..."; Flags: runhidden waituntilterminated; Tasks: virtualdisplay
Filename: "powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -File ""{app}\config\virtual-display.ps1"" -Action configure -InstallDir ""{app}"""; StatusMsg: "Placing the virtual display..."; Flags: runhidden waituntilterminated runasoriginaluser; Tasks: virtualdisplay
; Install the Moonlight player for Windows when the Players task is kept.
; The bundle is WiX Burn, which accepts /quiet, and brings its own VC++
; runtime payload if the machine lacks one.
Filename: "{app}\redist\MoonlightSetup.exe"; Parameters: "/quiet"; StatusMsg: "Installing the Moonlight player for Windows..."; Flags: runhidden waituntilterminated; Tasks: installmoonlight
; Launch Mesh-Compute GUI cleanly at the end of setup
Filename: "{app}\mesh-desktop.exe"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
; Logs and caches only. Model files, downloaded weights and task outputs are
; deliberately kept: they are the user's data, not installer residue.
Type: filesandordirs; Name: "{commonappdata}\MeshCompute\logs"
Type: filesandordirs; Name: "{commonappdata}\MeshCompute\data\cache"
; Room state. A reinstall must start with no room, no pairing and no node
; identity, or the new app resumes the network the old one created. Models
; and games live outside these folders and are never touched.
Type: filesandordirs; Name: "{%USERPROFILE}\.mesh"
Type: filesandordirs; Name: "{userappdata}\com.meshcompute.app"
Type: filesandordirs; Name: "{localappdata}\com.meshcompute.app"

[Code]

// Helper function to safely check if directory is already in System PATH
function NeedsAddPath(Param: string): boolean;
var
  OrigPath: string;
begin
  if not RegQueryStringValue(HKEY_LOCAL_MACHINE,
    'SYSTEM\CurrentControlSet\Control\Session Manager\Environment',
    'Path', OrigPath)
  then begin
    Result := True;
    exit;
  end;
  // Look for the path surrounded by semicolons
  Result := Pos(';' + UpperCase(Param) + ';', ';' + UpperCase(OrigPath) + ';') = 0;
end;

// True when an Edge WebView2 runtime is installed. Microsoft's own installers
// use the same two registry locations, and `pv` being present (even empty) is
// the documented signal. Checked per-machine and per-user so a runtime installed
// by another app is not installed twice.
function WebView2RuntimeInstalled: Boolean;
var
  Version: string;
begin
  Result :=
    RegQueryStringValue(HKLM, 'SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}', 'pv', Version) or
    RegQueryStringValue(HKLM, 'SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}', 'pv', Version) or
    RegQueryStringValue(HKCU, 'Software\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}', 'pv', Version);
  if Result then
    Result := Version <> '';
end;

// Delete only IFEO subkeys that Mesh-Compute itself created, identified by the
// `MeshManaged` DWORD the Rust code writes. A key with a `Debugger` value but no
// marker belongs to another program (or a debugger the user set up) and is left
// alone. Both the 64-bit and the WOW6432Node IFEO views are swept because a
// 32-bit launcher writes to the second one.
procedure RemoveManagedIfeoKeys;
var
  Bases: array[0..1] of String;
  Base, Full, Sub: String;
  Names: TArrayOfString;
  Managed: Cardinal;
  I, J: Integer;
begin
  Bases[0] := 'SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options';
  Bases[1] := 'SOFTWARE\WOW6432Node\Microsoft\Windows NT\CurrentVersion\Image File Execution Options';
  for I := 0 to 1 do
  begin
    Base := Bases[I];
    if RegGetSubkeyNames(HKLM, Base, Names) then
    begin
      for J := 0 to GetArrayLength(Names) - 1 do
      begin
        Sub := Names[J];
        Full := Base + '\' + Sub;
        if RegQueryDWordValue(HKLM, Full, 'MeshManaged', Managed) and (Managed = 1) then
        begin
          RegDeleteValue(HKLM, Full, 'Debugger');
          RegDeleteValue(HKLM, Full, 'MeshManaged');
          // Fails harmlessly if the key still holds subkeys; an IFEO key with
          // no Debugger value cannot intercept anything either way.
          RegDeleteKeyIfEmpty(HKLM, Full);
        end;
      end;
    end;
  end;
end;

function Questions(Param: String): String;
begin
  if WizardIsTaskSelected('quietfirewall') then Result := 'off' else Result := 'on';
end;

// Clean up background daemon/agent processes, firewall rules and Mesh's own IFEO
// entries on uninstall.
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  ResultCode: Integer;
begin
  if CurUninstallStep = usUninstall then begin
    Exec('taskkill.exe', '/F /IM mesh-daemon.exe /T', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Exec('taskkill.exe', '/F /IM mesh-agent.exe /T', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Exec('taskkill.exe', '/F /IM mesh-launch.exe /T', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Exec('taskkill.exe', '/F /IM mesh-guest.exe /T', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Exec('taskkill.exe', '/F /IM mesh-desktop.exe /T', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    // Stop only the Sunshine copy this installer placed. A Sunshine the user
    // installed elsewhere (or is running by hand) is not ours to kill.
    Exec('powershell.exe', '-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -Command "Get-Process sunshine -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq ''' + ExpandConstant('{app}') + '\sunshine\sunshine.exe'' } | Stop-Process -Force"', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Exec('powershell.exe', '-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File "' + ExpandConstant('{app}\config\register-permissions.ps1') + '" -Uninstall -InstallDir "' + ExpandConstant('{app}') + '"', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Exec('powershell.exe', '-NoProfile -ExecutionPolicy Bypass -File "' + ExpandConstant('{app}\config\virtual-display.ps1') + '" -Action remove -InstallDir "' + ExpandConstant('{app}') + '"', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    RemoveManagedIfeoKeys;
  end;
end;

[UninstallRun]
; Before any file is removed: a program still routed to a deleted shim could not start.
Filename: "{app}\mesh-launch.exe"; Parameters: "--ifeo clear"; Flags: runhidden waituntilterminated; RunOnceId: "MeshIfeoClear"
