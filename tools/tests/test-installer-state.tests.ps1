#Requires -Version 7.0
# Compile just the installer decisions. All I/O in the extracted Pascal is
# replaced, and only InitializeSetup runs as a real Setup event.
[CmdletBinding()]
param([string] $IsccPath)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if (!$IsWindows) { throw 'This test requires Windows and Inno Setup 6.' }

if (!$IsccPath) {
    $compiler = Get-Command ISCC.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($compiler) { $IsccPath = $compiler.Source }
    foreach ($base in @("$env:LOCALAPPDATA\Programs", $env:ProgramFiles, [Environment]::GetFolderPath('ProgramFilesX86'))) {
        if (!$IsccPath -and $base) {
            $candidate = Join-Path $base 'Inno Setup 6\ISCC.exe'
            if (Test-Path -LiteralPath $candidate -PathType Leaf) { $IsccPath = $candidate }
        }
    }
}
if (!$IsccPath) { throw 'Install Inno Setup 6 or specify -IsccPath.' }
$IsccPath = (Get-Item -LiteralPath $IsccPath).FullName

$source = Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot '../../packaging/windows/yqdesk.iss')
if ($source -notmatch '(?m)^UsePreviousTasks=no\r?$' -or
    $source -notmatch '(?m)^Name: "installservice";.*Flags: unchecked checkablealone; Check: CanInstallService\r?$' -or
    $source -notmatch '(?m)^Name: "installservice\\allowlanudp";.*Flags: unchecked dontinheritcheck; Check: CanInstallService\r?$' -or
    $source -notmatch '(?m)^Name: "allowlanudp";.*Flags: unchecked; Check: HasManagedService\r?$') {
    throw 'Windows Firewall tasks must require separate consent, including on upgrade.'
}
$routines = @(
    'CanInstallService', 'CheckInstallVersion', 'ManagedPathMatches', 'ManagedServiceMatches', 'HasManagedService',
    'PrepareFileChange', 'CheckFileChangeReady', 'RunServiceCommand', 'RestorePendingService', 'UpdateLanFirewall',
    'PrepareToInstall', 'CurStepChanged', 'DeinitializeSetup', 'GetCustomSetupExitCode',
    'CurUninstallStepChanged'
)
$replace = @{}
foreach ($routine in $routines) { $replace[$routine] = 'Spec' + $routine }
foreach ($stub in @(
    'IsAdminInstallMode', 'RegKeyExists', 'RegQueryStringValue', 'HKLM', 'HKA', 'CurrentServiceState',
    'FileExists', 'GetVersionNumbersString', 'Sleep',
    'CloseTrayClient', 'CheckFileLocks', 'ExpandConstant', 'Exec', 'SysErrorMessage',
    'WizardIsTaskSelected', 'WizardSilent', 'LanFirewallCode', 'DirExists', 'SuppressibleMsgBox', 'Abort', 'Log'
)) { $replace[$stub] = 'Fixture' + $stub }

# Fail closed on new calls, preprocessor directives, code sections, and imports.
# Tokenize strings and comments separately so command arguments are unchanged.
$allowed = @(
    'function','procedure','var','begin','end','if','then','else','and','or','not',
    'True','False','Exit','Result','String','Boolean','Cardinal','Integer','CompareText','IntToStr',
    'ServiceExe','RestartPending','ServiceFailed','ServiceKey','ServiceRunning','ServiceStopped','LanRuleFailed','RemoveRule',
    'ServiceStopPending','Attempt','for','to','do','Break',
    'Display','Location','Runner','RegisteredRunner','FileVersion','Normalized','Incoming','IncomingVersion','IncomingDisplay',
    'Installed','ExistingFile','Int64','Legacy','Known','InstallKey','SyncFailed',
    'Pos','Copy','Length','StringChangeEx','AddBackslash','StrToVersion','VersionToStr','ComparePackedVersion',
    'ResultCode','State','ImagePath','Exe','Params','ExpectedState','NeedsRestart','ErrorText','FinalAttempt',
    'CurStep','TSetupStep','ssPostInstall','CurUninstallStep','TUninstallStep','usUninstall',
    'SW_HIDE','ewWaitUntilTerminated','mbError','MB_OK','IDOK'
)
$tokenPattern = "'(?:[^'\r\n]|'')*'|//[^\r\n]*|[a-zA-Z_]\w*|[0-9]+|[\s:=<>;,+()\-]+|."
$code = foreach ($routine in $routines) {
    $blocks = [regex]::Matches($source, "(?ims)^(?:function|procedure)\s+$routine\b.*?^end;[ \t]*\r?$")
    if ($blocks.Count -ne 1) { throw "Expected exactly one definition of $routine." }
    $block = $blocks[0].Value
    if ($block -match '\{[#%]|\(\*') { throw "Unsupported directive or comment in $routine." }
    $tokens = foreach ($match in [regex]::Matches($block, $tokenPattern)) {
        $token = $match.Value
        if ($token.StartsWith('//')) { continue }
        if ($token.StartsWith("'") -and $token.Length -gt 1) { $token }
        elseif ($replace.ContainsKey($token)) { $replace[$token] }
        elseif ($token -in $allowed -or $token -match '^[0-9\s:=<>;,+()\-]+$') { $token }
        else { throw "Review unsupported token '$token' in $routine before running the test." }
    }
    $tokens -join ''
}
$prelude = @'
[Setup]
AppId=StateFixture_UNIQUE_ID
AppName=Isolated state machine fixture
AppVersion=1
PrivilegesRequired=lowest
CreateAppDir=no
Uninstallable=no
CreateUninstallRegKey=no
UsePreviousAppDir=no
UsePreviousGroup=no
UsePreviousTasks=no
UsePreviousSetupType=no
UsePreviousUserInfo=no
UsePreviousLanguage=no
UsePreviousPrivileges=no
DisableDirPage=yes
DisableProgramGroupPage=yes
CloseApplications=no
RestartApplications=no
OutputDir=.
OutputBaseFilename=isolated-state-test
Compression=none
[Code]
const
  FixtureHKLM = 7;
  FixtureHKA = 8;
  InstallKey = 'mock-only-install-key';
  IncomingVersion = '0.5.0.6';
  IncomingDisplay = '0.5.0+6';
  ServiceKey = 'mock-only-key';
  ServiceStopped = 1;
  ServiceStopPending = 3;
  ServiceRunning = 4;
  SystemExe = 'mock system folder\service.exe';
  FixtureLanFirewallCode = 'MOCK ONLY';
  Profile = 'mock profile\YQdesk';
var
  RestartPending, ServiceFailed: Boolean;
  ServiceExe: String;
  FixtureIsAdminInstallMode, Selected, Seed, Registered, Aborted: Boolean;
  FixtureWizardSilent, FreshLanSelected, ExistingLanSelected, LanRuleFailed: Boolean;
  Current, LockChecks, Dialogs, TrayChecks, Waits: Integer;
  RecordVersion, RegisteredDirectory, OldVersion, DestinationVersion, VersionLog: String;
  AppExe, RegisteredPath, TrayError, LockError, FailedCommand, IgnoreCommand, LaunchError: String;
  Commands, Scenario: String;
  Passed: Integer;

procedure Require(Condition: Boolean; Detail: String);
begin
  if not Condition then RaiseException(Scenario + ' / ' + Detail + ' / commands=' + Commands);
end;

procedure FixtureLog(Text: String);
begin
  // Production log messages cannot produce test result markers.
  if (Pos('YQdesk upgrade ', Text) = 1) or (Pos('YQdesk repair ', Text) = 1) then
    VersionLog := Text;
end;

function FixtureRegKeyExists(Root: Integer; Key: String): Boolean;
begin
  if (Root = FixtureHKA) and (Key = InstallKey) then
  begin
    Result := RecordVersion <> '';
    Exit;
  end;
  Require((Root = FixtureHKLM) and (Key = ServiceKey), 'unexpected key');
  Result := Registered;
end;

function FixtureRegQueryStringValue(Root: Integer; Key, Name: String; var Data: String): Boolean;
begin
  if (Root = FixtureHKA) and (Key = InstallKey) then
  begin
    if Name = 'DisplayVersion' then Data := RecordVersion
    else if Name = 'InstallLocation' then Data := RegisteredDirectory
    else RaiseException('unexpected version value');
    Result := True;
    Exit;
  end;
  Require(FixtureRegKeyExists(Root, Key) and (Name = 'ImagePath'), 'unexpected value');
  Data := RegisteredPath;
  Result := True;
end;

function FixtureFileExists(Name: String): Boolean;
begin
  Require(Name = 'target\yqdesk_flutter.exe', 'unexpected file check');
  Result := DestinationVersion <> '';
end;

function FixtureGetVersionNumbersString(Name: String; var Value: String): Boolean;
begin
  if Name = 'old\yqdesk_flutter.exe' then Value := OldVersion
  else if Name = 'target\yqdesk_flutter.exe' then Value := DestinationVersion
  else RaiseException('unexpected version check');
  Result := (Value <> '') and (Value <> 'unreadable');
end;

function FixtureCurrentServiceState: Cardinal;
begin
  Result := Current;
end;

procedure FixtureSleep(Milliseconds: Integer);
begin
  Require(Milliseconds = 250, 'unexpected poll period');
  Require((Current = ServiceStopPending) or ((Current = ServiceStopped) and Registered and
    ((IgnoreCommand = 'uninstall') or (FailedCommand = 'delayed removal'))), 'unexpected wait');
  Waits := Waits + 1;
  if FailedCommand = 'pending stop' then Current := ServiceStopped;
  if (FailedCommand = 'delayed removal') and (Waits = 2) then
  begin
    Registered := False;
    Current := 0;
  end;
end;

function FixtureCloseTrayClient: String;
begin
  TrayChecks := TrayChecks + 1;
  if FailedCommand = 'service started during quit' then Current := ServiceRunning;
  if FailedCommand = 'service stopped during quit' then Current := ServiceStopped;
  if FailedCommand = 'redirect during quit' then RegisteredPath := 'other';
  Result := TrayError;
end;

function FixtureCheckFileLocks: String;
begin
  LockChecks := LockChecks + 1;
  Require(Current <> ServiceRunning, 'checking files before stop');
  if FailedCommand = 'restart during locks' then Current := ServiceRunning;
  if FailedCommand = 'redirect during locks' then RegisteredPath := 'other';
  if FailedCommand = 'registration during locks' then Registered := True;
  Result := LockError;
end;

function FixtureExpandConstant(Value: String): String;
begin
  if Value = '{commonpf64}\YQdesk\yq-service.exe' then Result := SystemExe
  else if Value = '{sys}\WindowsPowerShell\v1.0\powershell.exe' then Result := 'mock powershell'
  else if Value = '{sys}' then Result := 'mock native system'
  else if Value = '{app}\yq-service.exe' then Result := AppExe
  else if Value = '{app}\yqdesk_flutter.exe' then Result := 'target\yqdesk_flutter.exe'
  else if Value = '{localappdata}\YQdesk' then Result := Profile
  else RaiseException('Unknown fixture path ' + Value);
end;

function FixtureDirExists(Value: String): Boolean;
begin
  Require(not Registered, 'upgrade must not consult the installing administrator profile');
  Require(Value = Profile, 'unexpected seed path');
  Result := Seed;
end;

function FixtureWizardIsTaskSelected(Name: String): Boolean;
begin
  if Name = 'installservice' then Result := Selected
  else if Name = 'installservice\allowlanudp' then Result := FreshLanSelected
  else if Name = 'allowlanudp' then Result := ExistingLanSelected
  else RaiseException('unexpected task');
end;

function FixtureExec(FileName, Args, WorkDir: String; Show: Integer; Wait: TExecWait; var Code: Integer): Boolean;
var
  Command: String;
begin
  if FileName = 'mock powershell' then
  begin
    Require(FixtureIsAdminInstallMode and (Show = SW_HIDE) and (Wait = ewWaitUntilTerminated) and
      (WorkDir = 'mock native system'), 'firewall command mode');
    if Registered then
    begin
      Require(not FixtureWizardSilent and (FreshLanSelected or ExistingLanSelected), 'missing firewall consent');
      Command := 'Enable';
    end
    else Command := 'Remove';
    Require(Args = '-NoLogo -NoProfile -NonInteractive -Command "& { MOCK ONLY} -' + Command + '"', 'firewall arguments');
    Commands := Commands + Command + ';';
    Code := 0;
    if FailedCommand = Command then Code := 1;
    Result := LaunchError <> Command;
    Exit;
  end;
  Require((Show = SW_HIDE) and (Wait = ewWaitUntilTerminated) and (WorkDir = ''), 'command mode');
  Command := Args;
  if Pos('install', Args) = 1 then
  begin
    Require(Selected and FixtureIsAdminInstallMode and not Registered, 'unexpected install');
    if Seed then Require(Args = 'install --seed-from "' + Profile + '"', 'seed argument')
    else Require(Args = 'install', 'unexpected seed argument');
    Command := 'install';
  end;
  if (Command = 'upgrade-binaries') or (Command = 'install') then Require(FileName = AppExe, 'client executable')
  else Require(FileName = SystemExe, 'service executable');
  Commands := Commands + Command + ';';
  if LaunchError = Command then begin Code := 2; Result := False; Exit; end;
  Code := 0;
  Result := True;
  if FailedCommand = Command then begin Code := 1; Exit; end;
  if ((FailedCommand = 'pending stop') or (FailedCommand = 'stuck stop')) and (Command = 'stop') then
  begin
    Code := 1;
    Current := ServiceStopPending;
    Exit;
  end;
  if (FailedCommand = 'late stop') and (Command = 'stop') then Code := 1;
  if (FailedCommand = 'delayed removal') and (Command = 'uninstall') then Exit;
  if (FailedCommand = 'unreadable after stop') and (Command = 'stop') then
  begin
    Current := 0;
    Exit;
  end;
  if IgnoreCommand = Command then Exit;
  if Command = 'stop' then Current := ServiceStopped
  else if Command = 'start' then Current := ServiceRunning
  else if Command = 'upgrade-binaries' then Require(Current = ServiceStopped, 'upgrade while running')
  else if Command = 'install' then begin Current := ServiceRunning; Registered := True; end
  else if Command = 'uninstall' then
  begin
    Require(Current = ServiceStopped, 'uninstall while running');
    Current := 0;
    Registered := False;
  end
  else RaiseException('Unknown command ' + Command);
end;

function FixtureSysErrorMessage(Code: Integer): String;
begin
  Result := IntToStr(Code);
end;

function FixtureSuppressibleMsgBox(Text: String; Kind: TMsgBoxType; Buttons, DefaultButton: Integer): Integer;
begin
  if FailedCommand = 'upgrade-binaries' then Require(Current = ServiceRunning, 'upgrade dialog before restore');
  Dialogs := Dialogs + 1;
  Result := DefaultButton;
end;

procedure FixtureAbort;
begin
  Aborted := True;
end;
'@

$tests = @'
procedure ResetCase(Name: String; State: Integer);
begin
  Scenario := Name;
  RestartPending := False;
  ServiceFailed := False;
  ServiceExe := '';
  Current := State;
  Registered := State <> 0;
  FixtureIsAdminInstallMode := True;
  FixtureWizardSilent := False;
  FreshLanSelected := False;
  ExistingLanSelected := False;
  LanRuleFailed := False;
  Selected := False;
  Seed := False;
  Aborted := False;
  AppExe := SystemExe;
  RegisteredPath := '"' + SystemExe + '" --service';
  Commands := '';
  TrayError := '';
  LockError := '';
  FailedCommand := '';
  IgnoreCommand := '';
  LaunchError := '';
  Dialogs := 0;
  LockChecks := 0;
  TrayChecks := 0;
  Waits := 0;
  RecordVersion := '';
  RegisteredDirectory := 'old';
  OldVersion := '';
  DestinationVersion := '';
  VersionLog := '';
end;

procedure FinishCase(Expected: String; State: Integer);
begin
  Require(Commands = Expected, 'expected ' + Expected);
  Require(Current = State, 'unexpected state');
  Passed := Passed + 1;
  Log('YQ-FIXTURE OK ' + Scenario);
end;

function TryPrepare: String;
var
  Reboot: Boolean;
begin
  Reboot := False;
  Result := SpecPrepareToInstall(Reboot);
  Require(not Reboot, 'requested reboot');
end;

procedure CompleteSetup(ExpectedCode: Integer);
begin
  Require(TryPrepare = '', 'prepare failed');
  SpecCurStepChanged(ssInstall);
  Require((LockChecks = 1) and (Current <> ServiceRunning), 'install before checks');
  SpecCurStepChanged(ssPostInstall);
  Require(SpecGetCustomSetupExitCode = ExpectedCode, 'exit code');
  Require(not RestartPending, 'pending at end of install');
  SpecDeinitializeSetup;
end;

procedure RequireVersionBlock;
begin
  Require(TryPrepare <> '', 'accepted unsafe build');
  Require((TrayChecks = 0) and (LockChecks = 0) and not RestartPending, 'side effects before rejection');
  FinishCase('', ServiceRunning);
end;

procedure RunCases;
begin
  ResetCase('prior release upgrade', ServiceRunning);
  RecordVersion := '0.3.0';
  OldVersion := '0.3.0.99';
  CompleteSetup(0);
  Require(VersionLog = 'YQdesk upgrade 0.3.0.99 to 0.5.0+6', 'upgrade not recorded');
  FinishCase('stop;start;', ServiceRunning);

  ResetCase('legacy same release upgrade', ServiceRunning);
  RecordVersion := '0.5.0';
  OldVersion := '0.5.0.5';
  CompleteSetup(0);
  Require(VersionLog = 'YQdesk upgrade 0.5.0.5 to 0.5.0+6', 'legacy build ignored');
  FinishCase('stop;start;', ServiceRunning);

  ResetCase('registered same release upgrade', ServiceStopped);
  RecordVersion := '0.5.0+5';
  CompleteSetup(0);
  Require(VersionLog = 'YQdesk upgrade 0.5.0.5 to 0.5.0+6', 'registered build ignored');
  FinishCase('', ServiceStopped);

  ResetCase('repair missing client', ServiceStopped);
  RecordVersion := '0.5.0+6';
  CompleteSetup(0);
  Require(VersionLog = 'YQdesk repair 0.5.0+6', 'repair not recorded');
  FinishCase('', ServiceStopped);

  ResetCase('legacy build downgrade with different destination', ServiceRunning);
  RecordVersion := '0.5.0';
  OldVersion := '0.5.0.10';
  RequireVersionBlock;

  ResetCase('registered numeric downgrade', ServiceRunning);
  RecordVersion := '0.5.0+10';
  RequireVersionBlock;

  ResetCase('registered release downgrade', ServiceRunning);
  RecordVersion := '0.6.0+1';
  RequireVersionBlock;

  ResetCase('newer target than registration', ServiceRunning);
  RecordVersion := '0.5.0+5';
  DestinationVersion := '0.5.0.7';
  RequireVersionBlock;

  ResetCase('changed destination after incomplete registration update', ServiceRunning);
  RecordVersion := '0.5.0+5';
  OldVersion := '0.5.0.7';
  DestinationVersion := '0.5.0.5';
  RequireVersionBlock;

  ResetCase('original runner ahead of stale user registration', ServiceRunning);
  FixtureIsAdminInstallMode := False;
  RecordVersion := '0.5.0+6';
  OldVersion := '0.5.0.10';
  RequireVersionBlock;

  ResetCase('newer registration still blocks after partial rollback', ServiceRunning);
  RecordVersion := '0.5.0+7';
  OldVersion := '0.5.0.5';
  RequireVersionBlock;

  ResetCase('upgrade sees newer original runner than registration', ServiceStopped);
  RecordVersion := '0.5.0+3';
  OldVersion := '0.5.0.5';
  CompleteSetup(0);
  Require(VersionLog = 'YQdesk upgrade 0.5.0.5 to 0.5.0+6', 'ignored original runner');
  FinishCase('', ServiceStopped);

  ResetCase('unreadable runner at unrelated target', ServiceRunning);
  RecordVersion := '0.5.0+5';
  DestinationVersion := 'unreadable';
  RequireVersionBlock;

  ResetCase('repair damaged registered runner', ServiceStopped);
  RecordVersion := '0.5.0+6';
  RegisteredDirectory := 'target';
  DestinationVersion := 'unreadable';
  CompleteSetup(0);
  Require(VersionLog = 'YQdesk repair 0.5.0+6', 'runner damage blocked repair');
  FinishCase('', ServiceStopped);

  ResetCase('user scope newer unregistered target', ServiceRunning);
  FixtureIsAdminInstallMode := False;
  DestinationVersion := '0.5.0.7';
  RequireVersionBlock;

  ResetCase('missing legacy runner', ServiceRunning);
  RecordVersion := '0.5.0';
  RequireVersionBlock;

  ResetCase('legacy version disagreement', ServiceRunning);
  RecordVersion := '0.5.0';
  OldVersion := '0.3.0.3';
  RequireVersionBlock;

  ResetCase('malformed registration', ServiceRunning);
  RecordVersion := '0.5.0+65536';
  RequireVersionBlock;

  ResetCase('running upgrade', ServiceRunning);
  CompleteSetup(0);
  FinishCase('stop;start;', ServiceRunning);

  ResetCase('locked files restore before retry prompt', ServiceRunning);
  LockError := 'busy';
  Require(TryPrepare = LockError, 'lock ignored');
  Require(not RestartPending, 'restore deferred');
  FinishCase('stop;start;', ServiceRunning);

  ResetCase('stopped upgrade', ServiceStopped);
  CompleteSetup(0);
  FinishCase('', ServiceStopped);

  ResetCase('restart failure and teardown recovery', ServiceRunning);
  Require(TryPrepare = '', 'prepare failed');
  FailedCommand := 'start';
  SpecCurStepChanged(ssPostInstall);
  Require(RestartPending and (Current = ServiceStopped), 'lost retry');
  Require((Dialogs = 1) and (SpecGetCustomSetupExitCode = 10), 'missing failure');
  FailedCommand := '';
  SpecDeinitializeSetup;
  Require(not RestartPending, 'pending after retry');
  FinishCase('stop;start;start;', ServiceRunning);

  ResetCase('cancel after prepare', ServiceRunning);
  Require(TryPrepare = '', 'prepare failed');
  SpecDeinitializeSetup;
  FinishCase('stop;start;', ServiceRunning);

  ResetCase('stop reports success but still running', ServiceRunning);
  IgnoreCommand := 'stop';
  Require(TryPrepare <> '', 'stop state ignored');
  Require((LockChecks = 0) and not RestartPending, 'continued install');
  FinishCase('stop;', ServiceRunning);

  ResetCase('stop command unavailable', ServiceRunning);
  LaunchError := 'stop';
  Require(TryPrepare <> '', 'launch failure ignored');
  Require((LockChecks = 0) and not RestartPending, 'continued install');
  FinishCase('stop;', ServiceRunning);

  ResetCase('stop failed as SCM finished', ServiceRunning);
  FailedCommand := 'late stop';
  Require(TryPrepare <> '', 'nonzero stop ignored');
  Require((LockChecks = 0) and not RestartPending, 'late stop was not recovered');
  FinishCase('stop;start;', ServiceRunning);

  ResetCase('stop failed while running', ServiceRunning);
  FailedCommand := 'stop';
  Require(TryPrepare <> '', 'stop failure ignored');
  Require((LockChecks = 0) and not RestartPending, 'continued install');
  FinishCase('stop;', ServiceRunning);

  ResetCase('SCM finishes after a failed stop', ServiceRunning);
  FailedCommand := 'pending stop';
  Require(TryPrepare <> '', 'nonzero stop ignored');
  Require((LockChecks = 0) and not RestartPending and (Waits = 1), 'late stop ignored');
  FinishCase('stop;start;', ServiceRunning);

  ResetCase('SCM stuck stopping', ServiceRunning);
  FailedCommand := 'stuck stop';
  Require(Pos('still stopping', TryPrepare) > 0, 'missing manual recovery instructions');
  Require((LockChecks = 0) and (Waits = 20), 'unbounded stop or changed files');
  FinishCase('stop;', ServiceStopPending);

  ResetCase('slow stop finishes before retry', ServiceRunning);
  FailedCommand := 'stuck stop';
  Require((TryPrepare <> '') and RestartPending, 'lost late restart intent');
  Current := ServiceStopped;
  FailedCommand := '';
  CompleteSetup(0);
  FinishCase('stop;start;', ServiceRunning);

  ResetCase('slow stop finishes as setup closes', ServiceRunning);
  FailedCommand := 'stuck stop';
  Require((TryPrepare <> '') and (Waits = 20), 'stop deadline changed');
  SpecDeinitializeSetup;
  Require(not RestartPending, 'teardown skipped bounded start command');
  FinishCase('stop;start;', ServiceRunning);

  ResetCase('delayed stop followed by a new version block', ServiceRunning);
  FailedCommand := 'stuck stop';
  Require(TryPrepare <> '', 'pending stop accepted');
  Current := ServiceStopped;
  RecordVersion := '0.5.0+7';
  Require(TryPrepare <> '', 'newer registration overwritten');
  Require((LockChecks = 0) and not RestartPending, 'did not recover before version prompt');
  FinishCase('stop;start;', ServiceRunning);

  ResetCase('SCM unavailable after stop then readable on cancellation', ServiceRunning);
  FailedCommand := 'unreadable after stop';
  Require((TryPrepare <> '') and (LockChecks = 0), 'continued with unknown state');
  Current := ServiceStopped;
  SpecDeinitializeSetup;
  FinishCase('stop;start;', ServiceRunning);

  ResetCase('manual recovery during stop prompt', ServiceRunning);
  FailedCommand := 'stuck stop';
  Require(TryPrepare <> '', 'pending stop accepted');
  Current := ServiceRunning;
  SpecDeinitializeSetup;
  Require(not RestartPending, 'manual recovery ignored');
  FinishCase('stop;', ServiceRunning);

  ResetCase('registration redirected during retry prompt', ServiceRunning);
  FailedCommand := 'stuck stop';
  Require(TryPrepare <> '', 'pending stop accepted');
  Current := ServiceStopped;
  RegisteredPath := 'other';
  Require(TryPrepare <> '', 'redirected registration accepted');
  SpecDeinitializeSetup;
  Require(LockChecks = 0, 'changed files after service redirect');
  FinishCase('stop;', ServiceStopped);

  ResetCase('registration removed during retry prompt', ServiceRunning);
  FailedCommand := 'stuck stop';
  Require(TryPrepare <> '', 'pending stop accepted');
  Current := 0;
  Registered := False;
  Require(TryPrepare <> '', 'missing registration accepted');
  SpecDeinitializeSetup;
  Require(LockChecks = 0, 'changed files without service registration');
  FinishCase('stop;', 0);

  ResetCase('lock recovery fails then retry succeeds', ServiceRunning);
  LockError := 'busy';
  FailedCommand := 'start';
  Require(TryPrepare = LockError, 'ignored lock failure');
  Require(RestartPending and (SpecGetCustomSetupExitCode = 10), 'missed recovery failure');
  LockError := '';
  FailedCommand := '';
  Require(TryPrepare = '', 'failed to retry installation');
  Require(LockChecks = 2, 'skipped second lock check');
  SpecCurStepChanged(ssPostInstall);
  Require((SpecGetCustomSetupExitCode = 0) and not RestartPending, 'stale failure after recovery');
  FinishCase('stop;start;start;', ServiceRunning);

  ResetCase('ordinary user lock does not manage service', 0);
  FixtureIsAdminInstallMode := False;
  LockError := 'busy';
  Require(TryPrepare = LockError, 'user lock ignored');
  Require((LockChecks = 1) and not RestartPending, 'user requested service start');
  FinishCase('', 0);

  ResetCase('start returns zero but remains stopped', ServiceRunning);
  Require(TryPrepare = '', 'prepare failed');
  IgnoreCommand := 'start';
  SpecCurStepChanged(ssPostInstall);
  Require(RestartPending and (SpecGetCustomSetupExitCode = 10), 'start state ignored');
  FinishCase('stop;start;', ServiceStopped);

  ResetCase('unmanaged executable', ServiceRunning);
  RegisteredPath := 'other';
  Require(TryPrepare <> '', 'custom service path accepted');
  Require(TrayChecks = 0, 'closed client before checking service');
  FinishCase('', ServiceRunning);

  ResetCase('transitional state', 2);
  Require(TryPrepare <> '', 'transitional state accepted');
  FinishCase('', 2);

  ResetCase('client busy', ServiceRunning);
  TrayError := 'busy';
  Require(TryPrepare = TrayError, 'client ignored');
  FinishCase('', ServiceRunning);

  ResetCase('service started while closing tray', ServiceStopped);
  FailedCommand := 'service started during quit';
  Require((TryPrepare <> '') and (LockChecks = 0), 'continued after unexpected start');
  FinishCase('', ServiceRunning);

  ResetCase('manual stop while closing tray', ServiceRunning);
  FailedCommand := 'service stopped during quit';
  Require((TryPrepare <> '') and (LockChecks = 0), 'ignored manual stop');
  SpecDeinitializeSetup;
  FinishCase('', ServiceStopped);

  ResetCase('service redirected while closing tray', ServiceRunning);
  FailedCommand := 'redirect during quit';
  Require((TryPrepare <> '') and (LockChecks = 0), 'continued after redirect');
  FinishCase('', ServiceRunning);

  ResetCase('service already restarted during lock check', ServiceRunning);
  FailedCommand := 'restart during locks';
  Require((TryPrepare <> '') and (LockChecks = 1), 'upgraded a running service');
  Require(not RestartPending, 'attempted duplicate service restart');
  FinishCase('stop;', ServiceRunning);

  ResetCase('new registration during lock check', 0);
  FailedCommand := 'registration during locks';
  Require((TryPrepare <> '') and (LockChecks = 1), 'ignored concurrent registration');
  FinishCase('', 0);

  ResetCase('uninstall registration changed during lock check', ServiceRunning);
  FailedCommand := 'redirect during locks';
  SpecCurUninstallStepChanged(usUninstall);
  Require(Aborted and Registered and (LockChecks = 1), 'removed changed service');
  FinishCase('stop;', ServiceStopped);

  ResetCase('custom client path with another administrator profile', ServiceRunning);
  AppExe := 'alternate client\service.exe';
  Seed := True;
  CompleteSetup(0);
  FinishCase('stop;upgrade-binaries;start;', ServiceRunning);

  ResetCase('custom client stopped', ServiceStopped);
  AppExe := 'alternate client\service.exe';
  Seed := True;
  CompleteSetup(0);
  FinishCase('upgrade-binaries;', ServiceStopped);

  ResetCase('failed binary upgrade still restores', ServiceRunning);
  AppExe := 'alternate client\service.exe';
  FailedCommand := 'upgrade-binaries';
  CompleteSetup(10);
  Require(Dialogs = 1, 'upgrade failure hidden');
  FinishCase('stop;upgrade-binaries;start;', ServiceRunning);

  ResetCase('service redirected before upgrade', ServiceRunning);
  AppExe := 'alternate client\service.exe';
  Require(TryPrepare = '', 'prepare failed');
  RegisteredPath := 'other';
  SpecCurStepChanged(ssPostInstall);
  Require((SpecGetCustomSetupExitCode = 10) and (Dialogs = 1), 'redirected service not reported');
  SpecDeinitializeSetup;
  FinishCase('stop;', ServiceStopped);

  ResetCase('service manually started before upgrade', ServiceStopped);
  AppExe := 'alternate client\service.exe';
  Require(TryPrepare = '', 'prepare failed');
  Current := ServiceRunning;
  SpecCurStepChanged(ssPostInstall);
  Require((SpecGetCustomSetupExitCode = 10) and (Dialogs = 1), 'concurrent start not reported');
  SpecDeinitializeSetup;
  FinishCase('', ServiceRunning);

  ResetCase('uninstall not confirmed', ServiceRunning);
  SpecCurUninstallStepChanged(usAppMutexCheck);
  Require((LockChecks = 0) and not Aborted, 'acted before confirmation');
  FinishCase('', ServiceRunning);

  ResetCase('uninstall blocked', ServiceRunning);
  LockError := 'busy';
  SpecCurUninstallStepChanged(usUninstall);
  Require(Aborted and (Dialogs = 1), 'missing abort');
  FinishCase('stop;start;', ServiceRunning);

  ResetCase('uninstall failed', ServiceRunning);
  FailedCommand := 'uninstall';
  SpecCurUninstallStepChanged(usUninstall);
  Require(Aborted and (Dialogs = 1), 'missing abort');
  FinishCase('stop;uninstall;start;', ServiceRunning);

  ResetCase('uninstall command unavailable', ServiceRunning);
  LaunchError := 'uninstall';
  SpecCurUninstallStepChanged(usUninstall);
  Require(Aborted and (Dialogs = 1), 'missing abort');
  FinishCase('stop;uninstall;start;', ServiceRunning);

  ResetCase('uninstall confirmed', ServiceRunning);
  SpecCurUninstallStepChanged(usUninstall);
  Require(not Aborted and not Registered and (LockChecks = 1), 'uninstall failed');
  Require(not RestartPending, 'removed service still pending');
  FinishCase('stop;uninstall;Remove;', 0);

  ResetCase('delayed service removal', ServiceRunning);
  FailedCommand := 'delayed removal';
  SpecCurUninstallStepChanged(usUninstall);
  Require(not Aborted and not Registered and not RestartPending and (Waits = 2), 'removal not confirmed');
  FinishCase('stop;uninstall;Remove;', 0);

  ResetCase('uninstall exits zero without removing service', ServiceRunning);
  IgnoreCommand := 'uninstall';
  SpecCurUninstallStepChanged(usUninstall);
  Require(Aborted and Registered and (Waits = 20) and (Dialogs = 1), 'stale registration ignored');
  FinishCase('stop;uninstall;start;', ServiceRunning);

  ResetCase('failed removal preserves stopped service', ServiceStopped);
  IgnoreCommand := 'uninstall';
  SpecCurUninstallStepChanged(usUninstall);
  Require(Aborted and Registered and (Waits = 20), 'stale registration ignored');
  FinishCase('uninstall;', ServiceStopped);

  ResetCase('no service selected', 0);
  CompleteSetup(0);
  FinishCase('', 0);

  ResetCase('first install with seed', 0);
  Selected := True;
  Seed := True;
  CompleteSetup(0);
  FinishCase('install;', ServiceRunning);

  ResetCase('first install without seed', 0);
  Selected := True;
  CompleteSetup(0);
  FinishCase('install;', ServiceRunning);

  ResetCase('non-admin', 0);
  Selected := True;
  FreshLanSelected := True;
  FixtureIsAdminInstallMode := False;
  CompleteSetup(0);
  FinishCase('', 0);

  ResetCase('firewall opt-in requires service', 0);
  FreshLanSelected := True;
  CompleteSetup(0);
  FinishCase('', 0);

  ResetCase('firewall opt-in on first service install in custom folder', 0);
  AppExe := 'other client folder\service.exe';
  Selected := True;
  FreshLanSelected := True;
  CompleteSetup(0);
  FinishCase('install;Enable;', ServiceRunning);

  ResetCase('failed service install skips firewall', 0);
  Selected := True;
  FreshLanSelected := True;
  FailedCommand := 'install';
  CompleteSetup(10);
  FinishCase('install;', 0);

  ResetCase('firewall opt-in on existing managed service', ServiceRunning);
  ExistingLanSelected := True;
  Require(SpecHasManagedService, 'existing service not offered LAN option');
  CompleteSetup(0);
  FinishCase('stop;start;Enable;', ServiceRunning);

  ResetCase('silent upgrade keeps current firewall policy', ServiceRunning);
  FixtureWizardSilent := True;
  ExistingLanSelected := True;
  CompleteSetup(0);
  FinishCase('stop;start;', ServiceRunning);

  ResetCase('silent fresh setup ignores firewall overrides', 0);
  FixtureWizardSilent := True;
  Selected := True;
  FreshLanSelected := True;
  CompleteSetup(0);
  FinishCase('install;', ServiceRunning);

  ResetCase('redirected service has no LAN option', ServiceStopped);
  RegisteredPath := 'other';
  Require(not SpecHasManagedService, 'offered firewall task on unmanaged service');
  FinishCase('', ServiceStopped);

  ResetCase('firewall opt-in failure is visible', ServiceRunning);
  ExistingLanSelected := True;
  FailedCommand := 'Enable';
  CompleteSetup(11);
  Require(Dialogs = 1, 'silent firewall failure');
  FinishCase('stop;start;Enable;', ServiceRunning);

  ResetCase('firewall removal failure does not reverse uninstall', ServiceStopped);
  LaunchError := 'Remove';
  SpecCurUninstallStepChanged(usUninstall);
  Require(not Aborted and not Registered and (Dialogs = 1), 'missing cleanup warning');
  FinishCase('uninstall;Remove;', 0);
end;

function InitializeSetup: Boolean;
begin
  Result := False;
  try
    RunCases;
    Log('YQ-FIXTURE DONE ' + IntToStr(Passed));
  except
    Log('YQ-FIXTURE FAILED ' + GetExceptionMessage);
  end;
end;
'@

$id = [guid]::NewGuid().ToString('N')
$pascal = @($prelude.Replace('UNIQUE_ID', $id); $code; $tests) -join [Environment]::NewLine
if ($pascal -match '(?im)^\s*#|\b(?:external|Exec|ShellExec|RegKeyExists|RegQueryStringValue)\b|^\s*\[(?!Setup\]|Code\])') {
    throw 'Unexpected section, import or real operation in test source.'
}
$expected = [regex]::Matches($tests, "(?m)^\s*ResetCase\('").Count
$parentDir = Get-Item -LiteralPath ([IO.Path]::GetTempPath())
$name = "yq-iss-state-$id"
$root = (New-Item -ItemType Directory -Path (Join-Path $parentDir.FullName $name)).FullName
try {
    # Compile the embedding step separately and compare its literal output.
    # Never run this compiler probe or load the real script in the fixture.
    $helper = [regex]::Match($source, '(?ms)^function LanFirewallCode: String;.*?^end;').Value
    $symbols = 'function LanFirewallCode String begin Result define LanFile FileOpen AddBackslash SourcePath lan firewall ps1 if error Missing endif sub IncludeLanLine LanLine FileRead Pos Use only single quotes in emit StringChange endsub for FileEof expr FileClose end' -split ' '
    foreach ($word in [regex]::Matches($helper, '[a-zA-Z_]\w*').Value) {
        if ($word -notin $symbols) { throw "Unexpected embedding directive or symbol: $word" }
    }
    $scriptPath = Join-Path $root 'lan-firewall.ps1'
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot '../../packaging/windows/lan-firewall.ps1') -Destination $scriptPath
    $probe = Join-Path $root 'compile-only.iss'
    $stub = $prelude.Substring(0, $prelude.IndexOf('[Code]')).Replace('isolated-state-test', 'compile-only')
    $tasks = [regex]::Matches($source, '(?m)^Name: "(?:installservice(?:\\allowlanudp)?|allowlanudp)";[^#\r\n]+\r?$').Value
    if ($tasks.Count -ne 3) { throw 'Unexpected LAN opt-in task declarations.' }
    @($stub, '[Tasks]', $tasks, '[Code]',
      'function CanInstallService: Boolean; begin Result := False; end;',
      'function HasManagedService: Boolean; begin Result := False; end;',
      $helper, '#expr SaveToFile(AddBackslash(SourcePath) + "compiled.iss")') |
        Set-Content -LiteralPath $probe -Encoding utf8BOM
    $output = & $IsccPath /Q "/O$root" $probe 2>&1
    if ($LASTEXITCODE -ne 0) { throw "LAN helper compilation failed. $output" }
    $generated = Get-Content -LiteralPath (Join-Path $root 'compiled.iss') -Raw
    $lines = Get-Content -LiteralPath $scriptPath
    $expectedLines = foreach ($line in $lines) { "'" + $line.Replace("'", "''") + "' + #13#10 +" }
    $actualLines = foreach ($line in ($generated -split '\r?\n')) { if ($line -match ' #13#10 \+$') { $line.Trim() } }
    if (!$helper -or ($actualLines -join "`n") -cne ($expectedLines -join "`n")) { throw 'Embedded LAN script differs from standalone source.' }

    $iss = Join-Path $root 'isolated.iss'
    $logFile = Join-Path $root 'fixture.log'
    Set-Content -LiteralPath $iss -Value $pascal -Encoding utf8BOM
    $output = & $IsccPath /Q "/O$root" $iss 2>&1
    if ($LASTEXITCODE -ne 0) { throw "Fixture compilation failed. $output" }

    $start = [Diagnostics.ProcessStartInfo]::new((Join-Path $root 'isolated-state-test.exe'))
    $start.WorkingDirectory = $root
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.WindowStyle = 'Hidden'
    $start.Environment['TEMP'] = $root
    $start.Environment['TMP'] = $root
    $start.Arguments = '/SP- /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /NOCANCEL /LOG="' + $logFile + '"'
    $process = [Diagnostics.Process]::Start($start)
    try {
        $process.WaitForExit()
        $exitCode = $process.ExitCode
    } finally { $process.Dispose() }

    # Returning False intentionally cancels Setup. A log marker, not a zero
    # process exit code, proves the assertions actually ran.
    $log = Get-Content -LiteralPath $logFile -Raw
    $markers = [regex]::Matches($log, 'YQ-FIXTURE [^\r\n]*').Value
    if (!$expected -or $markers -notcontains "YQ-FIXTURE DONE $expected" -or
        @($markers -like 'YQ-FIXTURE OK *').Count -ne $expected) {
        throw "Fixture failed (exit $exitCode). $markers"
    }
    Write-Output "PASS $expected isolated installer service scenarios"
} finally {
    $folder = Get-Item -LiteralPath $root -Force
    if ($folder.Parent.FullName.TrimEnd('\') -ne $parentDir.FullName.TrimEnd('\') -or
        $folder.Name -ne $name -or ($folder.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'Refusing to remove an unexpected fixture directory.'
    }
    Remove-Item -LiteralPath $folder.FullName -Recurse -Force
}
