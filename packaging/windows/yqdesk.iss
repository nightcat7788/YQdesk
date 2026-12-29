; YQdesk Windows Installer Script (Inno Setup 6)
; Builds a clean x64 installer bundling Flutter client + yq_ffi.dll + yq-service.exe + yq-cli.exe
; with optional unattended Windows Service installation and safe upgrade stop/restart.

#ifndef AppVersion
  #error Use packaging/windows/package.ps1 to validate and supply AppVersion.
#endif
#ifndef PackageDir
  #error Use packaging/windows/package.ps1 to supply a clean PackageDir.
#endif

#ifndef PayloadManifest
  #error Use packaging/windows/package.ps1 to supply the portable payload manifest.
#endif

[Setup]
AppId={{8F6E1C2A-3D49-4B8F-9A71-7E2D4C1B9F03}
AppName=YQdesk
AppVersion={#AppVersion}
VersionInfoVersion={#AppVersion}
AppVerName=YQdesk {#AppVersion}
AppPublisher=YQdesk
AppPublisherURL=https://github.com/nightcat7788/YQdesk
AppSupportURL=https://github.com/nightcat7788/YQdesk/issues
DefaultDirName={autopf}\YQdesk
DefaultGroupName=YQdesk
AllowNoIcons=yes
UsePreviousTasks=no
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=admin
PrivilegesRequiredOverridesAllowed=dialog
OutputDir=..\..\dist\installer
OutputBaseFilename=YQdesk-Setup-{#AppVersion}-x64
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no
UninstallDisplayIcon={app}\yqdesk_flutter.exe

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut for YQdesk"; GroupDescription: "Additional shortcuts:"
Name: "installservice"; Description: "Allow unattended access by installing YQdeskService, which runs even when signed out"; GroupDescription: "Unattended Remote Access:"; Flags: unchecked; Check: CanInstallService

[Files]
Source: "{#PayloadManifest}"; Flags: dontcopy noencryption
Source: "{#PackageDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs

[Icons]
Name: "{group}\YQdesk"; Filename: "{app}\yqdesk_flutter.exe"
Name: "{group}\Uninstall YQdesk"; Filename: "{uninstallexe}"
Name: "{autodesktop}\YQdesk"; Filename: "{app}\yqdesk_flutter.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\yqdesk_flutter.exe"; Description: "Launch YQdesk now"; Flags: nowait postinstall skipifsilent

[Code]
const
  ClientMutex = 'Local\YQdeskFlutterSingleInstance';
  ServiceKey = 'SYSTEM\CurrentControlSet\Services\YQdeskService';
  ServiceStopped = 1;
  ServiceRunning = 4;

type
  TServiceStatus = record
    ServiceType, CurrentState, ControlsAccepted, Win32ExitCode: Cardinal;
    ServiceSpecificExitCode, CheckPoint, WaitHint: Cardinal;
  end;

var
  RestartPending, ServiceFailed: Boolean;
  ServiceExe: String;

function OpenSCManager(Machine, Database: Cardinal; Access: Cardinal): THandle;
  external 'OpenSCManagerW@advapi32.dll stdcall';
function OpenService(Manager: THandle; Name: String; Access: Cardinal): THandle;
  external 'OpenServiceW@advapi32.dll stdcall';
function QueryServiceStatus(Service: THandle; var Status: TServiceStatus): Boolean;
  external 'QueryServiceStatus@advapi32.dll stdcall';
function CloseServiceHandle(Handle: THandle): Boolean;
  external 'CloseServiceHandle@advapi32.dll stdcall';

// Build verification extracts only to Setup's private temporary directory.
// Do not install, close the tray, touch the service, or run any bundle code.
function InitializeSetup: Boolean;
var
  I, Count: Integer;
  Rows: TArrayOfString;
  Expected, FileName, TmpDir: String;
begin
  Result := True;
  for I := 1 to ParamCount do
    if CompareText(ParamStr(I), '/YQVERIFY') = 0 then
      Result := False;
  if Result then Exit;
  try
    TmpDir := ExpandConstant('{tmp}\');
    ExtractTemporaryFile('yqdesk-payload.sha256');
    if not LoadStringsFromFile(TmpDir + 'yqdesk-payload.sha256', Rows) then
      RaiseException('Missing payload manifest');
    Count := ExtractTemporaryFiles('{app}\*');
    if (Count = 0) or (Count <> GetArrayLength(Rows)) then
      RaiseException('Unexpected installer file count: ' + IntToStr(Count));
    for I := 0 to Count - 1 do
    begin
      Expected := Copy(Rows[I], 1, 64);
      FileName := Copy(Rows[I], 67, Length(Rows[I]));
      if CompareText(GetSHA256OfFile(TmpDir + '{app}\' + FileName), Expected) <> 0 then
        RaiseException('Embedded file mismatch: ' + FileName);
    end;
    Log('YQdesk verified ' + IntToStr(Count) + ' embedded files');
  except
    Log('YQdesk payload check failed: ' + GetExceptionMessage);
  end;
end;

function CanInstallService: Boolean;
begin
  Result := IsAdminInstallMode and (not RegKeyExists(HKLM, ServiceKey));
end;

function CurrentServiceState: Cardinal;
var
  Manager, Service: THandle;
  Status: TServiceStatus;
begin
  Result := 0;
  Manager := OpenSCManager(0, 0, 1); // SC_MANAGER_CONNECT
  if Manager = 0 then Exit;
  Service := OpenService(Manager, 'YQdeskService', 4); // SERVICE_QUERY_STATUS
  if Service <> 0 then
  begin
    if QueryServiceStatus(Service, Status) then Result := Status.CurrentState;
    CloseServiceHandle(Service);
  end;
  CloseServiceHandle(Manager);
end;

// AppMutex would stop Setup before PrepareToInstall can reach the tray client.
function CloseTrayClient: String;
var
  QuitMsg: Cardinal;
  Attempt: Integer;
begin
  Result := '';
  if not CheckForMutexes(ClientMutex) then Exit;
  QuitMsg := RegisterWindowMessage('YQdeskQuitMainWindow');
  if QuitMsg <> 0 then
  begin
    PostBroadcastMessage(QuitMsg, 0, 0);
    for Attempt := 1 to 100 do
    begin
      Sleep(100);
      if not CheckForMutexes(ClientMutex) then Exit;
    end;
  end;
  Result := 'YQdesk is still running. Choose Quit from its system tray menu and retry.';
end;

// Probe DELETE sharing without modifying a file. Windows can report a
// successful uninstall even when all deletion attempts hit a sharing violation.
function OpenForRemoval(Name: String; Access, Sharing, Security, Disposition, Flags, Template: Cardinal): THandle;
  external 'CreateFileW@kernel32.dll stdcall';
function CloseFileProbe(Handle: THandle): Boolean;
  external 'CloseHandle@kernel32.dll stdcall';

function FirstBusyFile: String;
var
  Names, Name, Path: String;
  Separator: Integer;
  Handle: THandle;
begin
  Result := '';
  Names := '{#PayloadNames}|';
  while Names <> '' do
  begin
    Separator := Pos('|', Names);
    Name := Copy(Names, 1, Separator - 1);
    Delete(Names, 1, Separator);
    Path := AddBackslash(ExpandConstant('{app}')) + Name;
    if FileExists(Path) then
    begin
      // DELETE, share read/write/delete, OPEN_EXISTING. No delete-on-close.
      Handle := OpenForRemoval(Path, $10000, 7, 0, 3, 0, 0);
      if Handle = THandle(-1) then
      begin
        Result := Name;
        Exit;
      end;
      CloseFileProbe(Handle);
    end;
  end;
end;

function CheckFileLocks: String;
var
  Attempt: Integer;
  Busy: String;
begin
  Result := '';
  for Attempt := 0 to 20 do
  begin
    Busy := FirstBusyFile;
    if Busy = '' then Exit;
    if Attempt < 20 then Sleep(250);
  end;
  Log('YQdesk blocked by busy file: ' + Busy);
  Result := 'Cannot replace or remove ' + Busy + '. Close applications using it, check permissions and retry.';
end;

function PrepareFileChange: String;
var
  ResultCode: Integer;
  State: Cardinal;
  ImagePath: String;
begin
  if not RestartPending then ServiceExe := '';
  Result := CloseTrayClient;
  if Result <> '' then Exit;
  // The service's stop command waits for SERVICE_STOPPED with its own deadline.
  if not IsAdminInstallMode then Exit;
  if not RegKeyExists(HKLM, ServiceKey) then Exit;
  ServiceExe := ExpandConstant('{commonpf64}\YQdesk\yq-service.exe');
  if not RegQueryStringValue(HKLM, ServiceKey, 'ImagePath', ImagePath) or
     ((CompareText(ImagePath, '"' + ServiceExe + '" --service') <> 0) and
      (CompareText(ImagePath, ServiceExe + ' --service') <> 0)) then
  begin
    Result := 'YQdeskService uses a custom service path. Manage it separately before changing this installation.';
    Exit;
  end;
  State := CurrentServiceState;
  if State = ServiceStopped then Exit;
  if State <> ServiceRunning then
  begin
    Result := 'Cannot verify YQdeskService state. Wait until it is running or stopped and retry.';
    Exit;
  end;
  if not Exec(ServiceExe, 'stop', '', SW_HIDE, ewWaitUntilTerminated, ResultCode) then
    Result := 'Could not run the YQdesk service stop command. ' + SysErrorMessage(ResultCode)
  else
  begin
    // The old command can time out just as SCM finishes the stop. Restore
    // the original running state even when this operation must be rejected.
    State := CurrentServiceState;
    if State = ServiceStopped then RestartPending := True;
    if (ResultCode <> 0) or (State <> ServiceStopped) then
      Result := 'Could not confirm a clean YQdeskService stop. Check Windows Services and retry.';
  end;
end;

function RunServiceCommand(Exe, Params: String; ExpectedState: Cardinal): Boolean;
var
  ResultCode: Integer;
begin
  Result := False;
  if Exec(Exe, Params, '', SW_HIDE, ewWaitUntilTerminated, ResultCode) then
    if ResultCode = 0 then Result := CurrentServiceState = ExpectedState;
  if Result then Exit;
  ServiceFailed := True;
  Log('YQdeskService command failed or unexpected SCM state, exit ' + IntToStr(ResultCode));
  SuppressibleMsgBox('YQdeskService did not reach the expected state. Check Windows Services.',
    mbError, MB_OK, IDOK);
end;

procedure RestorePendingService;
begin
  if RestartPending then
    if RunServiceCommand(ServiceExe, 'start', ServiceRunning) then
    begin
      RestartPending := False;
      Log('YQdeskService restored to running state');
    end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := PrepareFileChange;
  if Result = '' then Result := CheckFileLocks;
  // A retry dialog can stay open indefinitely. Resume before showing it.
  if Result <> '' then RestorePendingService;
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  Params: String;
begin
  if CurStep <> ssPostInstall then Exit;
  if ServiceExe <> '' then
  begin
    // Services always run from Program Files, even for a custom client folder.
    // Sync binaries without --seed-from to preserve the machine identity.
    if CompareText(ExpandConstant('{app}\yq-service.exe'), ServiceExe) <> 0 then
      RunServiceCommand(ExpandConstant('{app}\yq-service.exe'), 'sync', ServiceStopped);
    RestorePendingService;
  end
  else if CanInstallService and WizardIsTaskSelected('installservice') then
  begin
    ServiceExe := ExpandConstant('{app}\yq-service.exe');
    Params := 'install';
    if DirExists(ExpandConstant('{localappdata}\YQdesk')) then
      Params := Params + ' --seed-from "' + ExpandConstant('{localappdata}\YQdesk') + '"';
    RunServiceCommand(ServiceExe, Params, ServiceRunning);
  end;
end;

procedure DeinitializeSetup;
begin
  // A cancelled or rolled back upgrade must not strand a running service.
  RestorePendingService;
end;

function GetCustomSetupExitCode: Integer;
begin
  if ServiceFailed then Result := 10 else Result := 0;
end;

// Only stop/remove the service after the user confirms uninstallation.
// [UninstallRun] ignores nonzero child exit codes and can strand a live service.
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  ErrorText: String;
  ResultCode: Integer;
begin
  if CurUninstallStep <> usUninstall then Exit;
  ErrorText := PrepareFileChange;
  if ErrorText = '' then ErrorText := CheckFileLocks;
  if (ErrorText = '') and (ServiceExe <> '') then
  begin
    if not Exec(ServiceExe, 'uninstall', '', SW_HIDE, ewWaitUntilTerminated, ResultCode) then
      ErrorText := 'Failed to launch the YQdeskService uninstaller. ' + SysErrorMessage(ResultCode)
    else if ResultCode <> 0 then
      ErrorText := 'YQdeskService could not be removed. Check Windows Services and retry.';
  end;
  if ErrorText <> '' then
  begin
    RestorePendingService;
    Log('YQdesk uninstall cancelled: ' + ErrorText);
    SuppressibleMsgBox(ErrorText, mbError, MB_OK, IDOK);
    Abort;
  end;
end;
