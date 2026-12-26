[Setup]
AppId=RsTerminal.xhufang
AppName=RsTerminal
AppVersion={#ReleaseVersion}
AppPublisher=xhufang
AppPublisherURL=https://github.com/xhufang/RsTerminal
VersionInfoVersion={#BaseVersion}
DefaultDirName={localappdata}\Programs\RsTerminal
PrivilegesRequired=lowest
UsePreviousAppDir=yes
DisableDirPage=auto
DisableProgramGroupPage=yes
ArchitecturesAllowed={#AppArchitecture}
ArchitecturesInstallIn64BitMode={#AppArchitecture}
MinVersion=10.0.17763
SetupIconFile=..\design\RsTerminal-Icon.ico
UninstallDisplayIcon={app}\rs-terminal.exe
CloseApplications=yes
RestartApplications=no
WizardStyle=modern
OutputBaseFilename=RsTerminal_{#ReleaseVersion}_{#PackageArchitecture}-setup

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[Files]
Source: "{#AppBinary}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\src\assets\JetBrainsMono-OFL.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\RsTerminal"; Filename: "{app}\rs-terminal.exe"
Name: "{autodesktop}\RsTerminal"; Filename: "{app}\rs-terminal.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\rs-terminal.exe"; Description: "{cm:LaunchProgram,RsTerminal}"; Flags: nowait postinstall skipifsilent

[Code]
const
  RunKey = 'Software\Microsoft\Windows\CurrentVersion\Run';

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Command: String;
begin
  if (CurUninstallStep = usUninstall) and
     RegQueryStringValue(HKCU, RunKey, 'RsTerminal', Command) and
     (CompareText(Command, ExpandConstant('"{app}\rs-terminal.exe"')) = 0) then
    RegDeleteValue(HKCU, RunKey, 'RsTerminal');
end;
