; Airhop installer for Windows (Inno Setup 6).
; Build:  ISCC /DAppVersion=<version> /DBinDir=..\..\target\release airhop.iss   (see build-installer.ps1)

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef BinDir
  #define BinDir "..\..\target\release"
#endif

#define AppName "Airhop"
#define ServiceName "AirhopService"

[Setup]
AppId={{6F0B7C0A-3A55-4C5B-9E0B-7A1D3C8F2B41}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher=Airhop
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
; the service and the hotspot rules need administrator rights
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputDir=..\..\target\installer
OutputBaseFilename=Airhop-{#AppVersion}-windows-x64-setup
SetupIconFile=airhop.ico
UninstallDisplayIcon={app}\airhop-gui.exe
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ChangesEnvironment=yes
LicenseFile=..\..\LICENSE

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; GroupDescription: "Shortcuts:"
Name: "addtopath"; Description: "Add the command-line tool (airhop) to PATH"; GroupDescription: "Command line:"; Flags: unchecked

[Files]
Source: "{#BinDir}\airhop-gui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\airhop-daemon.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\airhop.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "airhop.ico"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\airhop-gui.exe"; IconFilename: "{app}\airhop.ico"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\airhop-gui.exe"; IconFilename: "{app}\airhop.ico"; Tasks: desktopicon

[Run]
Filename: "{app}\airhop-gui.exe"; Description: "Open Airhop"; Flags: nowait postinstall skipifsilent runasoriginaluser

[Code]
const
  Svc = '{#ServiceName}';

function Sc(const Params: String): Integer;
var
  Code: Integer;
begin
  if not Exec(ExpandConstant('{sys}\sc.exe'), Params, '', SW_HIDE, ewWaitUntilTerminated, Code) then
    Code := -1;
  Result := Code;
end;

function ServiceExists: Boolean;
begin
  Result := Sc('query ' + Svc) <> 1060; { 1060 = no such service }
end;

function ServiceStopped: Boolean;
var
  Code: Integer;
begin
  Result := Exec(ExpandConstant('{sys}\cmd.exe'), '/c sc query ' + Svc + ' | find "STOPPED"', '', SW_HIDE, ewWaitUntilTerminated, Code) and (Code = 0);
end;

{ Stops the service and waits (up to ~30 s) until it has stopped: stopping removes the hotspot's firewall rules. }
procedure StopService;
var
  I: Integer;
begin
  if not ServiceExists then Exit;
  Sc('stop ' + Svc);
  for I := 1 to 60 do
  begin
    if ServiceStopped then Break;
    Sleep(500);
  end;
end;

procedure InstallService;
begin
  Sc('delete ' + Svc);
  Sc('create ' + Svc + ' binPath= "\"' + ExpandConstant('{app}') + '\airhop-daemon.exe\" --windows-service" start= auto DisplayName= "Airhop hotspot service"');
  Sc('description ' + Svc + ' "Runs the Airhop hotspot with its kill switch. The Airhop app talks to this service."');
  Sc('failure ' + Svc + ' reset= 86400 actions= restart/5000/restart/5000/restart/30000');
  Sc('start ' + Svc);
end;

procedure ChangePath(const Dir: String; Add: Boolean);
var
  Path: String;
  P: Integer;
begin
  if not RegQueryStringValue(HKLM, 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment', 'Path', Path) then
    Path := '';
  P := Pos(';' + Uppercase(Dir) + ';', ';' + Uppercase(Path) + ';');
  if Add and (P = 0) then
  begin
    if (Path <> '') and (Path[Length(Path)] <> ';') then Path := Path + ';';
    RegWriteExpandStringValue(HKLM, 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment', 'Path', Path + Dir);
  end
  else if (not Add) and (P > 0) then
  begin
    Delete(Path, P, Length(Dir) + 1);
    RegWriteExpandStringValue(HKLM, 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment', 'Path', Path);
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssInstall then
    StopService  { an upgrade replaces the running files }
  else if CurStep = ssPostInstall then
  begin
    InstallService;
    if WizardIsTaskSelected('addtopath') then
      ChangePath(ExpandConstant('{app}'), True);
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
  begin
    StopService;
    Sc('delete ' + Svc);
    ChangePath(ExpandConstant('{app}'), False);
  end
  else if CurUninstallStep = usPostUninstall then
    { the saved hotspot password and device history }
    DelTree(ExpandConstant('{commonappdata}\Airhop'), True, True, True);
end;
