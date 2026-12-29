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
$routines = @(
    'CanInstallService', 'PrepareFileChange', 'RunServiceCommand', 'RestorePendingService',
    'PrepareToInstall', 'CurStepChanged', 'DeinitializeSetup', 'GetCustomSetupExitCode',
    'CurUninstallStepChanged'
)
$replace = @{}
foreach ($routine in $routines) { $replace[$routine] = 'Spec' + $routine }
foreach ($stub in @(
    'IsAdminInstallMode', 'RegKeyExists', 'RegQueryStringValue', 'HKLM', 'CurrentServiceState',
    'CloseTrayClient', 'CheckFileLocks', 'ExpandConstant', 'Exec', 'SysErrorMessage',
    'WizardIsTaskSelected', 'DirExists', 'SuppressibleMsgBox', 'Abort', 'Log'
)) { $replace[$stub] = 'Fixture' + $stub }

# Fail closed on new calls, preprocessor directives, code sections, and imports.
# Tokenize strings and comments separately so command arguments are unchanged.
$allowed = @(
    'function','procedure','var','begin','end','if','then','else','and','or','not',
    'True','False','Exit','Result','String','Boolean','Cardinal','Integer','CompareText','IntToStr',
    'ServiceExe','RestartPending','ServiceFailed','ServiceKey','ServiceRunning','ServiceStopped',
    'ResultCode','State','ImagePath','Exe','Params','ExpectedState','NeedsRestart','ErrorText',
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
  ServiceKey = 'mock-only-key';
  ServiceStopped = 1;
  ServiceRunning = 4;
  SystemExe = 'mock system folder\service.exe';
  Profile = 'mock profile\YQdesk';
var
  RestartPending, ServiceFailed: Boolean;
  ServiceExe: String;
  FixtureIsAdminInstallMode, Selected, Seed, Registered, Aborted: Boolean;
  Current, LockChecks, Dialogs: Integer;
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
end;

function FixtureRegKeyExists(Root: Integer; Key: String): Boolean;
begin
  Require((Root = FixtureHKLM) and (Key = ServiceKey), 'unexpected key');
  Result := Registered;
end;

function FixtureRegQueryStringValue(Root: Integer; Key, Name: String; var Data: String): Boolean;
begin
  Require(FixtureRegKeyExists(Root, Key) and (Name = 'ImagePath'), 'unexpected value');
  Data := RegisteredPath;
  Result := True;
end;

function FixtureCurrentServiceState: Cardinal;
begin
  Result := Current;
end;

function FixtureCloseTrayClient: String;
begin
  Result := TrayError;
end;

function FixtureCheckFileLocks: String;
begin
  LockChecks := LockChecks + 1;
  Require(Current <> ServiceRunning, 'checking files before stop');
  Result := LockError;
end;

function FixtureExpandConstant(Value: String): String;
begin
  if Value = '{commonpf64}\YQdesk\yq-service.exe' then Result := SystemExe
  else if Value = '{app}\yq-service.exe' then Result := AppExe
  else if Value = '{localappdata}\YQdesk' then Result := Profile
  else RaiseException('Unknown fixture path ' + Value);
end;

function FixtureDirExists(Value: String): Boolean;
begin
  Require(Value = Profile, 'unexpected seed path');
  Result := Seed;
end;

function FixtureWizardIsTaskSelected(Name: String): Boolean;
begin
  Require(Name = 'installservice', 'unexpected task');
  Result := Selected;
end;

function FixtureExec(FileName, Args, WorkDir: String; Show: Integer; Wait: TExecWait; var Code: Integer): Boolean;
var
  Command: String;
begin
  Require((Show = SW_HIDE) and (Wait = ewWaitUntilTerminated) and (WorkDir = ''), 'command mode');
  Command := Args;
  if Pos('install', Args) = 1 then
  begin
    Require(Selected and FixtureIsAdminInstallMode and not Registered, 'unexpected install');
    if Seed then Require(Args = 'install --seed-from "' + Profile + '"', 'seed argument')
    else Require(Args = 'install', 'unexpected seed argument');
    Command := 'install';
  end;
  if (Command = 'sync') or (Command = 'install') then Require(FileName = AppExe, 'client executable')
  else Require(FileName = SystemExe, 'service executable');
  Commands := Commands + Command + ';';
  if LaunchError = Command then begin Code := 2; Result := False; Exit; end;
  Code := 0;
  Result := True;
  if FailedCommand = Command then begin Code := 1; Exit; end;
  if (FailedCommand = 'late stop') and (Command = 'stop') then Code := 1;
  if IgnoreCommand = Command then Exit;
  if Command = 'stop' then Current := ServiceStopped
  else if Command = 'start' then Current := ServiceRunning
  else if Command = 'sync' then Require(Current = ServiceStopped, 'sync while running')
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

procedure RunCases;
begin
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

  ResetCase('start returns zero but remains stopped', ServiceRunning);
  Require(TryPrepare = '', 'prepare failed');
  IgnoreCommand := 'start';
  SpecCurStepChanged(ssPostInstall);
  Require(RestartPending and (SpecGetCustomSetupExitCode = 10), 'start state ignored');
  FinishCase('stop;start;', ServiceStopped);

  ResetCase('unmanaged executable', ServiceRunning);
  RegisteredPath := 'other';
  Require(TryPrepare <> '', 'custom service path accepted');
  FinishCase('', ServiceRunning);

  ResetCase('transitional state', 2);
  Require(TryPrepare <> '', 'transitional state accepted');
  FinishCase('', 2);

  ResetCase('client busy', ServiceRunning);
  TrayError := 'busy';
  Require(TryPrepare = TrayError, 'client ignored');
  FinishCase('', ServiceRunning);

  ResetCase('custom client path', ServiceRunning);
  AppExe := 'alternate client\service.exe';
  Seed := True;
  CompleteSetup(0);
  FinishCase('stop;sync;start;', ServiceRunning);

  ResetCase('custom client stopped', ServiceStopped);
  AppExe := 'alternate client\service.exe';
  CompleteSetup(0);
  FinishCase('sync;', ServiceStopped);

  ResetCase('failed sync still restores', ServiceRunning);
  AppExe := 'alternate client\service.exe';
  FailedCommand := 'sync';
  CompleteSetup(10);
  Require(Dialogs = 1, 'sync failure hidden');
  FinishCase('stop;sync;start;', ServiceRunning);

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
  FinishCase('stop;uninstall;', 0);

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
  FixtureIsAdminInstallMode := False;
  CompleteSetup(0);
  FinishCase('', 0);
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
