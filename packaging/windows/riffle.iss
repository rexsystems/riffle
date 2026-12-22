; Inno Setup script. Built by the release workflow:
;   iscc /DVersion=1.2.3 /DProgram=path\to\riffle.exe packaging\windows\riffle.iss
[Setup]
AppId={{6A2C7B0E-6E0B-4B57-9C5B-4D1F9A3E7C21}
AppName=Riffle
AppVersion={#Version}
AppPublisher=RexSystems
AppPublisherURL=https://github.com/rexsystems/riffle
DefaultDirName={autopf}\Riffle
DisableProgramGroupPage=yes
DisableDirPage=auto
UninstallDisplayIcon={app}\riffle.exe
SetupIconFile=..\..\assets\riffle.ico
LicenseFile=..\..\LICENSE
Compression=lzma2/max
SolidCompression=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
OutputDir=..\..\dist
OutputBaseFilename=Riffle-{#Version}-windows-x64-setup
WizardStyle=modern
CloseApplications=yes

[Files]
Source: "{#Program}"; DestDir: "{app}"; DestName: "riffle.exe"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Riffle"; Filename: "{app}\riffle.exe"
Name: "{autodesktop}\Riffle"; Filename: "{app}\riffle.exe"; Tasks: desktop

[Tasks]
Name: desktop; Description: "Icon on the desktop"; Flags: unchecked

[Run]
; Without these, Windows blocks the other computers until someone answers a
; dialog that a background program can't show. Private networks only.
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""Riffle"""; Flags: runhidden
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall add rule name=""Riffle"" dir=in action=allow program=""{app}\riffle.exe"" profile=private,domain enable=yes"; Flags: runhidden
Filename: "{app}\riffle.exe"; Description: "Open Riffle"; Flags: nowait postinstall skipifsilent runasoriginaluser

[UninstallRun]
Filename: "{app}\riffle.exe"; Parameters: "stop"; Flags: runhidden; RunOnceId: "Stop"
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""Riffle"""; Flags: runhidden; RunOnceId: "Firewall"

[Registry]
; Entries the app itself makes when asked to start at sign-in.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "Riffle Host"; Flags: dontcreatekey uninsdeletevalue
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "Riffle"; Flags: dontcreatekey uninsdeletevalue

[Code]
procedure CurStepChanged(Step: TSetupStep);
var
  Code: Integer;
begin
  { An update can't replace a running program. }
  if (Step = ssInstall) and FileExists(ExpandConstant('{app}\riffle.exe')) then
    Exec(ExpandConstant('{app}\riffle.exe'), 'stop', '', SW_HIDE, ewWaitUntilTerminated, Code);
end;
