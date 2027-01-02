; Inno Setup 6 script for Perch, earlier Slipstream (per-user Windows x64 installer).
;
; Build via:
;   .\packaging\package-windows.ps1 -Shelf -Installer
; or directly:
;   iscc /DMyAppVersion=0.2.3 /DStageDir=..\dist\slipstream-0.2.3-windows-x64 packaging\slipstream.iss

#define MyAppName "Perch"
#define MyAppPublisher "Perch"
; The folder, registry keys and firewall rules keep the first name, so an update finds what is installed.
#define OldAppName "Slipstream"
#define MyAppURL "https://github.com/Punit-Dethe/slipstream"
#define MyAppExeName "cloudwind-app.exe"
#define FirewallKey "Software\Slipstream\Installer"

#ifndef MyAppVersion
  #define MyAppVersion "0.2.3"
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
DefaultDirName={localappdata}\Programs\{#OldAppName}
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

Name: "privatefirewall"; Description: "Allow {#MyAppName} transfers and discovery on Private networks (Windows will ask for administrator approval)"; Flags: unchecked

[Files]
Source: "{#StageDir}\cloudwind.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\cloudwind-app.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\cloudwind-desktop.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\THIRD_PARTY_LICENSES.md"; DestDir: "{app}"; Flags: ignoreversion

[InstallDelete]
Type: files; Name: "{autoprograms}\{#OldAppName}.lnk"
Type: files; Name: "{autodesktop}\{#OldAppName}.lnk"

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"; IconFilename: "{app}\{#MyAppExeName}"; Comment: "{#MyAppName} clipboard shelf and LAN transfer"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"; IconFilename: "{app}\{#MyAppExeName}"; Comment: "{#MyAppName} clipboard shelf and LAN transfer"; Tasks: desktopicon

[Run]
Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
; Clean up any renamed backup binaries inside the install dir, never user data in %USERPROFILE%\.config\cloudwind.
Type: files; Name: "{app}\*.old.exe"

[Code]
{ Encode paths as UTF-16 code units so the elevated PowerShell command treats them only as data. }
function PowerShellPath(const Path: String): String;
var
  I: Integer;
  CodeUnits: String;
begin
  CodeUnits := '';
  for I := 1 to Length(Path) do
  begin
    if I > 1 then
      CodeUnits := CodeUnits + ',';
    CodeUnits := CodeUnits + IntToStr(Ord(Path[I]));
  end;
  Result := '(-join ([char[]]@(' + CodeUnits + ')))';
end;

function ConfigurePrivateFirewall(const ProgramPath, PreviousPath: String): Boolean;
var
  Script, SystemDir: String;
  ResultCode: Integer;
begin
  SystemDir := ExpandConstant('{sys}');
  Script :=
    '$ErrorActionPreference = ''Stop''; $env:PSModulePath = Join-Path $PSHOME ''Modules''; ' +
    '$program = ' + PowerShellPath(ProgramPath) + '; ' +
    '$previous = ' + PowerShellPath(PreviousPath) + '; ' +
    '$group = ''Slipstream installer LAN''; ' +
    '$created = @(); ' +
    'try { ' +
    '  $names = foreach ($path in @($previous, $program)) { ' +
    '    if ($path) { (''Slipstream LAN ('' + $path + '')''); (''Slipstream mDNS ('' + $path + '')'') } }; ' +
    '  $old = @(Get-NetFirewallRule -PolicyStore PersistentStore | Where-Object ' +
    '    { $_.Group -eq $group -and $_.DisplayName -in $names }); ' +
    '  if ($program) { ' +
    '    $created += New-NetFirewallRule -PolicyStore PersistentStore -Group $group ' +
    '      -DisplayName (''Slipstream LAN ('' + $program + '')'') -Program $program ' +
    '      -Direction Inbound -Action Allow -Enabled True -Profile Private ' +
    '      -Protocol TCP -LocalPort 47615 -RemoteAddress LocalSubnet; ' +
    '    $created += New-NetFirewallRule -PolicyStore PersistentStore -Group $group ' +
    '      -DisplayName (''Slipstream mDNS ('' + $program + '')'') -Program $program ' +
    '      -Direction Inbound -Action Allow -Enabled True -Profile Private ' +
    '      -Protocol UDP -LocalPort 5353 -RemoteAddress LocalSubnet ' +
    '  } ' +
    '} catch { $created | Remove-NetFirewallRule -ErrorAction SilentlyContinue; exit 1 }; ' +
    'try { $old | Remove-NetFirewallRule; exit 0 } catch { exit 1 }';

  Result := ShellExec('runas', SystemDir + '\WindowsPowerShell\v1.0\powershell.exe',
    '-NoProfile -NonInteractive -Command "' + Script + '"', SystemDir,
    SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Result := Result and (ResultCode = 0);
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  ProgramPath, PreviousPath: String;
  RuleVersion: Cardinal;
begin
  if CurStep <> ssPostInstall then
    Exit;
  ProgramPath := ExpandConstant('{app}\{#MyAppExeName}');
  PreviousPath := '';
  RuleVersion := 0;
  RegQueryStringValue(HKEY_CURRENT_USER, '{#FirewallKey}', 'FirewallProgram', PreviousPath);
  RegQueryDWordValue(HKEY_CURRENT_USER, '{#FirewallKey}', 'FirewallRuleVersion', RuleVersion);

  if WizardSilent then
  begin
    if (PreviousPath <> '') and ((CompareText(PreviousPath, ProgramPath) <> 0) or (RuleVersion < 2)) then
      Log('Run Setup interactively to update the Slipstream Private network firewall rules.');
    Exit;
  end;
  if not WizardIsTaskSelected('privatefirewall') then
  begin
    if (PreviousPath = '') or ((CompareText(PreviousPath, ProgramPath) = 0) and (RuleVersion >= 2)) then
      Exit;
    if MsgBox('Update the {#MyAppName} firewall rules for transfers and discovery? Windows will ask for administrator approval.',
      mbConfirmation, MB_YESNO) <> IDYES then
      Exit;
  end;
  if ConfigurePrivateFirewall(ProgramPath, PreviousPath) then
  begin
    RegWriteStringValue(HKEY_CURRENT_USER, '{#FirewallKey}', 'FirewallProgram', ProgramPath);
    RegWriteDWordValue(HKEY_CURRENT_USER, '{#FirewallKey}', 'FirewallRuleVersion', 2);
  end
  else
    MsgBox('{#MyAppName} is installed. To allow phone transfers, run Setup again and approve the Private network firewall option. See Settings > General for manual steps.',
      mbInformation, MB_OK);
end;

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

var
  Stopped: Boolean;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Stopped := True;
  StopSlipstreamInDir(ExpandConstant('{app}'));
  Result := '';
end;

{ The app updates itself with /PERCHUPDATE=1 (docs/UPDATES.md). It is started again whether that went
  well or not, so nobody is left without it. }
procedure DeinitializeSetup();
var
  AppExe: String;
  ResultCode: Integer;
begin
  if (not Stopped) or (ExpandConstant('{param:PERCHUPDATE|0}') <> '1') then
    Exit;
  AppExe := ExpandConstant('{app}\{#MyAppExeName}');
  Exec(AppExe, '', ExtractFileDir(AppExe), SW_SHOWNORMAL, ewNoWait, ResultCode);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  InstallDir, FirewallProgram: String;
begin
  if CurUninstallStep = usUninstall then
  begin
    InstallDir := ExpandConstant('{app}');
    StopSlipstreamInDir(InstallDir);
    if RegQueryStringValue(HKEY_CURRENT_USER, '{#FirewallKey}', 'FirewallProgram', FirewallProgram) then
    begin
      if not UninstallSilent then
      begin
        if ConfigurePrivateFirewall('', FirewallProgram) then
        begin
          RegDeleteValue(HKEY_CURRENT_USER, '{#FirewallKey}', 'FirewallProgram');
          RegDeleteValue(HKEY_CURRENT_USER, '{#FirewallKey}', 'FirewallRuleVersion');
        end
        else
          MsgBox('To finish firewall cleanup, open Windows Defender Firewall with Advanced Security > Inbound Rules and delete the Slipstream LAN and Slipstream mDNS rules for ' +
            FirewallProgram + '. Administrator approval is required.', mbInformation, MB_OK);
      end
      else
        Log('Remove the Slipstream LAN and Slipstream mDNS inbound rules as administrator after silent uninstall: ' + FirewallProgram);
    end;
    RemoveStartupEntryIfInDir('Cloudwind', InstallDir);
    RemoveStartupEntryIfInDir('Slipstream', InstallDir);
  end;
end;
