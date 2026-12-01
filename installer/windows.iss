#define AppName "everything-rs"
#ifndef AppVersion
  #define AppVersion "1.0.0"
#endif

[Setup]
AppId={{59DA7157-F8A8-4F98-A44A-4DB8EC1F2059}
AppName={#AppName}
AppVersion={#AppVersion}
DefaultDirName={autopf}\everything-rs
DefaultGroupName=everything-rs
UninstallDisplayName={#AppName}
UninstallDisplayIcon={app}\everything-rs.exe
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64
ArchitecturesInstallIn64BitMode=x64
DisableProgramGroupPage=yes
CreateUninstallRegKey=yes
OutputDir=..\dist
OutputBaseFilename=everything-rs-setup-{#AppVersion}
WizardStyle=modern
Compression=lzma2
SolidCompression=yes

[Files]
Source: "..\dist\everything-rs.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\everything-rs"; Filename: "{app}\everything-rs.exe"; WorkingDir: "{app}"
