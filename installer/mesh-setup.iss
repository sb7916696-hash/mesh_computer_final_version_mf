; Mesh-Compute Windows Inno Setup Script
; Builds standalone installer: MeshComputeSetup.exe
; Supported OS: Windows 7 SP1, Windows 8, Windows 8.1, Windows 10, Windows 11 (x64)

#define MyAppName "Mesh-Compute"
#define MyAppVersion "2.0.0"
#define MyAppPublisher "Mesh-Compute Project"
#define MyAppURL "https://github.com/mesh-compute/mesh-compute"
#define MyAppExeName "mesh-desktop.exe"
#define SourceDir "C:\meshcomputer(final-version-mf)"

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
OutputBaseFilename=MeshComputeSetup-v2.0.0
SetupIconFile={#SourceDir}\apps\desktop\src-tauri\icons\icon.ico
Compression=lzma2/fast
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

[Dirs]
; Application data directories
Name: "{commonappdata}\MeshCompute"; Permissions: users-full
Name: "{commonappdata}\MeshCompute\data"; Permissions: users-full
Name: "{commonappdata}\MeshCompute\logs"; Permissions: users-full
Name: "{commonappdata}\MeshCompute\workspaces"; Permissions: users-full
Name: "{app}\config"; Permissions: users-full
Name: "{app}\workloads"; Permissions: users-full

[Files]
; Core Binaries and Native WebView2 Loader DLL
Source: "{#SourceDir}\target\release\mesh-desktop.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\target\release\mesh-daemon.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\target\release\mesh-agent.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\target\release\mesh.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\target\release\mesh-launch.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\target\release\WebView2Loader.dll"; DestDir: "{app}"; Flags: ignoreversion

; Redistributable WebView2 Runtime Bootstrapper (Available for Windows 7 / 8 if needed)
Source: "{#SourceDir}\installer\MicrosoftEdgeWebview2Setup.exe"; DestDir: "{app}\redist"; DestName: "WebView2Setup.exe"; Flags: ignoreversion

; Launchers and Scripts
Source: "{#SourceDir}\mesh-launcher.vbs"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\start-mesh.cmd"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\start-mesh.ps1"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\apps\desktop\src-tauri\icons\icon.ico"; DestDir: "{app}"; DestName: "icon.ico"; Flags: ignoreversion

; Configurations
Source: "{#SourceDir}\config\agent.toml"; DestDir: "{app}\config"; Flags: ignoreversion
Source: "{#SourceDir}\config\default.toml"; DestDir: "{app}\config"; Flags: ignoreversion
Source: "{#SourceDir}\installer\register-permissions.ps1"; DestDir: "{app}\config"; Flags: ignoreversion

; Workloads and Test Suite
Source: "{#SourceDir}\workloads\*"; DestDir: "{app}\workloads"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
; Start Menu Shortcuts
Name: "{group}\{#MyAppName}"; Filename: "{app}\mesh-desktop.exe"; IconFilename: "{app}\icon.ico"; Comment: "Mesh-Compute Distributed Cluster Control Plane"
Name: "{group}\Mesh-Compute CLI"; Filename: "cmd.exe"; Parameters: "/K ""{app}\mesh.exe --help"""; IconFilename: "{app}\icon.ico"; Comment: "Mesh-Compute Command Line Interface"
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
; Configure all Windows Firewall rules (Coordinator, gRPC, Discovery, LLM RPC, and Desktop/Agent binaries) once under Admin setup
Filename: "powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File ""{app}\config\register-permissions.ps1"" -InstallDir ""{app}"""; Flags: runhidden waituntilterminated
; Launch Mesh-Compute GUI cleanly at the end of setup
Filename: "{app}\mesh-desktop.exe"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent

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

// Clean up background daemon/agent processes and firewall rules on uninstall
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  ResultCode: Integer;
begin
  if CurUninstallStep = usUninstall then begin
    Exec('taskkill.exe', '/F /IM mesh-daemon.exe /T', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Exec('taskkill.exe', '/F /IM mesh-agent.exe /T', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Exec('taskkill.exe', '/F /IM mesh-launch.exe /T', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Exec('taskkill.exe', '/F /IM mesh-desktop.exe /T', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Exec('powershell.exe', '-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File "' + ExpandConstant('{app}\config\register-permissions.ps1') + '" -Uninstall', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  end;
end;
