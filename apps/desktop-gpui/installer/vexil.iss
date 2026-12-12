#ifndef AppVersion
  #define AppVersion "1.0.0"
#endif
#ifndef SourceDir
  #define SourceDir "..\target\release\package"
#endif
#ifndef OutputDir
  #define OutputDir "..\target\installer"
#endif

[Setup]
AppId={{6C1B7E64-3F0A-4D7C-9E52-5A1F0B8D7C21}
AppName=Vexil
AppVersion={#AppVersion}
AppVerName=Vexil {#AppVersion}
AppPublisher=Vexil
AppPublisherURL=https://github.com/tulsie-narine/vexil
AppSupportURL=https://github.com/tulsie-narine/vexil/issues
AppUpdatesURL=https://github.com/tulsie-narine/vexil/releases
DefaultDirName={autopf}\Vexil
DefaultGroupName=Vexil
DisableProgramGroupPage=yes
PrivilegesRequired=admin
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputDir={#OutputDir}
OutputBaseFilename=VexilSetup-{#AppVersion}
SetupIconFile=..\icons\icon.ico
UninstallDisplayIcon={app}\Vexil.exe
UninstallDisplayName=Vexil
VersionInfoVersion={#AppVersion}
VersionInfoProductName=Vexil
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "{#SourceDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\Vexil"; Filename: "{app}\Vexil.exe"
Name: "{autodesktop}\Vexil"; Filename: "{app}\Vexil.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\Vexil.exe"; Description: "{cm:LaunchProgram,Vexil}"; Flags: nowait postinstall skipifsilent
