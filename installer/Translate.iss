; Inno Setup 6 script for Translate (Pure Rust)
; Build: ISCC.exe /DAppVersion=0.3.2 installer\Translate.iss

#ifndef AppVersion
  #define AppVersion "0.3.2"
#endif

#define AppName "Translate"
#define AppPublisher "Rickyevo"
#define AppURL "https://github.com/Rickyevo/translate"
#define AppExeName "Translate.exe"
#define SourceDir "..\release\Translate-" + AppVersion + "-win-x64"

[Setup]
AppId={{B7F8C912-3D4A-4E6B-9F21-7C8A5D2E1046}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppPublisher}
AppPublisherURL={#AppURL}
AppSupportURL={#AppURL}/issues
AppUpdatesURL={#AppURL}/releases
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableDirPage=no
UsePreviousAppDir=yes
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\release
OutputBaseFilename=Translate-{#AppVersion}-Setup
SetupIconFile=..\assets\icons\app\translate.ico
UninstallDisplayIcon={app}\{#AppExeName}
UninstallDisplayName={#AppName}
Compression=lzma2/fast
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
CloseApplicationsFilter=Translate.exe,TranslateInject.exe
RestartApplications=no
ShowLanguageDialog=auto
LanguageDetectionMethod=uilanguage

[Languages]
Name: "chinesesimplified"; MessagesFile: "Languages\ChineseSimplified.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "japanese"; MessagesFile: "compiler:Languages\Japanese.isl"
Name: "korean"; MessagesFile: "compiler:Languages\Korean.isl"

[CustomMessages]
chinesesimplified.AutoStartTask=开机自动启动 Translate
english.AutoStartTask=Start Translate when Windows starts
japanese.AutoStartTask=Windows 起動時に Translate を自動起動する
korean.AutoStartTask=Windows 시작 시 Translate 자동 실행
chinesesimplified.LaunchApp=立即启动 Translate
english.LaunchApp=Launch Translate
japanese.LaunchApp=Translate を起動する
korean.LaunchApp=Translate 실행

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"
Name: "autostart"; Description: "{cm:AutoStartTask}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#SourceDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExeName}"; WorkingDir: "{app}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExeName}"; WorkingDir: "{app}"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "Translate"; ValueData: """{app}\{#AppExeName}"""; Flags: uninsdeletevalue; Tasks: autostart

[Run]
Filename: "{app}\{#AppExeName}"; Description: "{cm:LaunchApp}"; WorkingDir: "{app}"; Flags: nowait postinstall skipifsilent
