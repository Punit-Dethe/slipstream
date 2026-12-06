; Inno Setup 6 script for Slipstream (per-user Windows x64 installer).
;
; Build via:
;   .\packaging\package-windows.ps1 -Shelf -Installer
; or directly:
;   iscc /DMyAppVersion=0.1.1 /DStageDir=..\dist\slipstream-0.1.1-windows-x64 packaging\slipstream.iss

#define MyAppName "Slipstream"
#define MyAppPublisher "Slipstream"
#define MyAppURL "https://github.com/Punit-Dethe/slipstream"
#define MyAppExeName "cloudwind-app.exe"

#ifndef MyAppVersion
  #define MyAppVersion "0.1.1"
#endif

#ifndef StageDir
  #define StageDir "..\dist\slipstream-" + MyAppVersion + "-windows-x64"
#endif

[Setup]
; Stable AppId for upgrade-in-place across future Slipstream releases.
AppId={{94759D5B-ADB8-4112-A5F7-8CFF930C4C2F}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}
AppUpdatesURL={#MyAppURL}/releases
VersionInfoVersion={#MyAppVersion}.0
VersionInfoProductName={#MyAppName}
VersionInfoProductVersion={#MyAppVersion}
VersionInfoCompany={#MyAppPublisher}
VersionInfoDescription={#MyAppName} Installer

; Per-user install under %LOCALAPPDATA%\Programs\Slipstream — no admin rights needed.
PrivilegesRequired=lowest
DefaultDirName={localappdata}\Programs\{#MyAppName}
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible

SetupIconFile=..\assets\brand\slipstream.ico
UninstallDisplayName={#MyAppName}
UninstallDisplayIcon={app}\{#MyAppExeName}

; Custom code stops only Slipstream binaries running from {app} so dev/portable copies are untouched.
CloseApplications=no
RestartApplications=no

OutputDir=..\dist
OutputBaseFilename=slipstream-{#MyAppVersion}-windows-x64-setup
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
DisableWelcomePage=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#StageDir}\cloudwind.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\cloudwind-app.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\cloudwind-desktop.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\THIRD_PARTY_LICENSES.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Parameters: "--open"; WorkingDir: "{app}"; IconFilename: "{app}\{#MyAppExeName}"; Comment: "Slipstream clipboard shelf and LAN transfer"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Parameters: "--open"; WorkingDir: "{app}"; IconFilename: "{app}\{#MyAppExeName}"; Comment: "Slipstream clipboard shelf and LAN transfer"; Tasks: desktopicon

[Run]
Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
; Clean up any renamed backup binaries inside the install dir, never user data in %USERPROFILE%\.config\cloudwind.
Type: files; Name: "{app}\*.old.exe"

[Code]
procedure StopSlipstreamInDir(const Dir: String);
var
  EscDir, Params: String;
  ResultCode: Integer;
begin
  if (Dir = '') or (not DirExists(Dir)) then
    Exit;

  EscDir := Dir;
  StringChangeEx(EscDir, '''', '''''', True);

  Params :=
    '-NoProfile -NonInteractive -WindowStyle Hidden -Command "' +
    '$d = [IO.Path]::GetFullPath(''' + EscDir + ''').TrimEnd(''\'') + ''\''; ' +
    '$procs = Get-Process -Name ''cloudwind-app'',''cloudwind-desktop'',''cloudwind'' -ErrorAction SilentlyContinue | ' +
    'Where-Object { $_.Path -and $_.Path.StartsWith($d, [StringComparison]::OrdinalIgnoreCase) }; ' +
    'foreach ($p in $procs) { try { $null = $p.CloseMainWindow() } catch {} }; ' +
    'if ($procs) { Start-Sleep -Milliseconds 700; ' +
    '$procs | Where-Object { -not $_.HasExited } | Stop-Process -Force -ErrorAction SilentlyContinue; ' +
    'Start-Sleep -Milliseconds 300 }"';

  Exec('powershell.exe', Params, '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
end;

procedure RemoveStartupEntryIfInDir(const ValueName, Dir: String);
var
  Val, Prefix: String;
begin
  if RegQueryStringValue(HKEY_CURRENT_USER, 'Software\Microsoft\Windows\CurrentVersion\Run', ValueName, Val) then
  begin
    Prefix := LowerCase(AddBackslash(Dir));
    if Pos(Prefix, LowerCase(Val)) > 0 then
    begin
      RegDeleteValue(HKEY_CURRENT_USER, 'Software\Microsoft\Windows\CurrentVersion\Run', ValueName);
    end;
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopSlipstreamInDir(ExpandConstant('{app}'));
  Result := '';
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  InstallDir: String;
begin
  if CurUninstallStep = usUninstall then
  begin
    InstallDir := ExpandConstant('{app}');
    StopSlipstreamInDir(InstallDir);
    RemoveStartupEntryIfInDir('Cloudwind', InstallDir);
    RemoveStartupEntryIfInDir('Slipstream', InstallDir);
  end;
end;
