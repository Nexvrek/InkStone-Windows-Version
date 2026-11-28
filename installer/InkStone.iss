[Setup]
AppId={{0D616BB3-0D03-4BA7-8190-0C8C84F158CB}
AppName=InkStone Windows Version
AppVersion={#AppVersion}
AppPublisher=TigerMaxxin
AppPublisherURL=https://github.com/aaronderek/InkStone-Windows-Version
AppSupportURL=https://github.com/aaronderek/InkStone-Windows-Version/issues
AppUpdatesURL=https://github.com/aaronderek/InkStone-Windows-Version/releases/latest
DefaultDirName={localappdata}\Programs\InkStone
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64os
ArchitecturesInstallIn64BitMode=x64os
MinVersion=10.0.26100
UninstallDisplayIcon={app}\InkStone.App.exe
SetupIconFile=..\app\InkStone.App\Assets\InkStone.ico
WizardStyle=modern
Compression=lzma2
SolidCompression=yes
OutputDir={#OutputDir}
OutputBaseFilename=InkStone-{#AppVersion}{#BuildSuffix}-Windows-x64-Setup
VersionInfoVersion={#AppVersion}.0
VersionInfoProductName=InkStone Windows Version
VersionInfoCompany=TigerMaxxin
VersionInfoCopyright=© TigerMaxxin 2026

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[Files]
Source: "{#PublishDir}\*"; DestDir: "{app}"; Excludes: "*.pdb"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{userprograms}\InkStone Windows Version"; Filename: "{app}\InkStone.App.exe"; WorkingDir: "{app}"
Name: "{userdesktop}\InkStone Windows Version"; Filename: "{app}\InkStone.App.exe"; WorkingDir: "{app}"; Tasks: desktopicon

[Run]
Filename: "{app}\InkStone.App.exe"; Description: "{cm:LaunchProgram,InkStone Windows Version}"; Flags: postinstall nowait skipifsilent
