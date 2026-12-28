; YQdesk Windows Installer Script (Inno Setup 6)
; Builds a clean x64 installer bundling Flutter client + yq_ffi.dll + yq-service.exe + yq-cli.exe
; with optional unattended Windows Service installation and safe upgrade stop/restart.

#ifndef AppVersion
  #define AppVersion "0.3.0"
#endif
#ifndef FlutterReleaseDir
  #define FlutterReleaseDir "..\..\app_flutter\build\windows\x64\runner\Release"
#endif
#ifndef RustReleaseDir
  #define RustReleaseDir "..\..\target\release"
#endif

[Setup]
AppId={{8F6E1C2A-3D49-4B8F-9A71-7E2D4C1B9F03}
AppName=YQdesk
AppVersion={#AppVersion}
AppVerName=YQdesk {#AppVersion}
AppPublisher=YQdesk
AppPublisherURL=https://github.com/nightcat7788/YQdesk
AppSupportURL=https://github.com/nightcat7788/YQdesk/issues
DefaultDirName={autopf}\YQdesk
DefaultGroupName=YQdesk
AllowNoIcons=yes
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
Name: "installservice"; Description: "Install and start unattended background service (YQdeskService)"; GroupDescription: "Unattended Remote Access:"; Check: IsAdminInstallMode

[Files]
Source: "{#FlutterReleaseDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "{#RustReleaseDir}\yq-service.exe"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "{#RustReleaseDir}\yq-cli.exe"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "..\..\vendor\gnb-win64\*"; DestDir: "{app}\gnb"; Flags: ignoreversion skipifsourcedoesntexist

[Icons]
Name: "{group}\YQdesk"; Filename: "{app}\yqdesk_flutter.exe"
Name: "{group}\Uninstall YQdesk"; Filename: "{uninstallexe}"
Name: "{autodesktop}\YQdesk"; Filename: "{app}\yqdesk_flutter.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\yq-service.exe"; Parameters: "install"; Flags: runhidden waituntilterminated; Tasks: installservice; Check: FileExists(ExpandConstant('{app}\yq-service.exe'))
Filename: "sc.exe"; Parameters: "start YQdeskService"; Flags: runhidden waituntilterminated; Tasks: installservice; Check: FileExists(ExpandConstant('{app}\yq-service.exe'))
Filename: "{app}\yqdesk_flutter.exe"; Description: "Launch YQdesk now"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "sc.exe"; Parameters: "stop YQdeskService"; Flags: runhidden waituntilterminated; RunOnceId: "StopYQdeskService"
Filename: "{app}\yq-service.exe"; Parameters: "uninstall"; Flags: runhidden waituntilterminated; RunOnceId: "UninstallYQdeskService"; Check: FileExists(ExpandConstant('{app}\yq-service.exe'))

[Code]
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ResultCode: Integer;
begin
  Result := '';
  // Gracefully stop running unattended service before overwriting binaries.
  Exec('sc.exe', 'stop YQdeskService', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(600);
end;
