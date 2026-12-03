#define MainName "Volleyball-Studio-v1.01-setup-windows-x64.zip"
#define CudaName "Volleyball-Studio-v1.01-cuda-x64.zip"
#define MainHash "68b5c523159497f3ef15d1b05c78708c32438e5614efc2b485eded0268c03ffe"
#define CudaHash "b213bbfe222d3d392150ea06ebd53e4803c5193c256689e3f8924e4da89856a2"
#define BaseURL "https://github.com/Amazomic/volleyball_studio/releases/download/v1.01/"
[Setup]
AppId=VolleyballStudio.Windows
AppName=Volleyball Studio
AppVersion=1.01
AppPublisher=Volleyball Studio
AppPublisherURL=https://github.com/Amazomic/volleyball_studio
DefaultDirName={localappdata}\Programs\Volleyball Studio
DefaultGroupName=Volleyball Studio
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.22000
WizardStyle=modern
SetupIconFile=volleyball.ico
UninstallDisplayIcon={app}\volleyball.ico
OutputDir=..\publish
OutputBaseFilename=Volleyball-Studio-Setup-v1.01
ArchiveExtraction=full
Compression=lzma2
SolidCompression=yes
CloseApplications=yes
RestartApplications=no
ExtraDiskSpaceRequired=2400000000
[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "russian"; MessagesFile: "compiler:Languages\Russian.isl"
[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"
[Files]
Source: "{src}\{#MainName}"; DestDir: "{app}"; ExternalSize: 1680000000; Hash: "{#MainHash}"; Flags: external extractarchive recursesubdirs createallsubdirs ignoreversion; Check: LocalMain
Source: "{#BaseURL}{#MainName}"; DestName: "{#MainName}"; DestDir: "{app}"; ExternalSize: 1680000000; Hash: "{#MainHash}"; Flags: external download extractarchive recursesubdirs createallsubdirs ignoreversion; Check: not LocalMain
Source: "{src}\{#CudaName}"; DestDir: "{app}"; ExternalSize: 1410029152; Hash: "{#CudaHash}"; Flags: external extractarchive recursesubdirs createallsubdirs ignoreversion; Check: LocalCuda
Source: "{#BaseURL}{#CudaName}"; DestName: "{#CudaName}"; DestDir: "{app}"; ExternalSize: 1410029152; Hash: "{#CudaHash}"; Flags: external download extractarchive recursesubdirs createallsubdirs ignoreversion; Check: not LocalCuda
Source: "Start-VolleyballStudio.ps1"; DestDir: "{app}"; Flags: ignoreversion
Source: "volleyball.ico"; DestDir: "{app}"; Flags: ignoreversion
[Icons]
Name: "{autoprograms}\Volleyball Studio"; Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File ""{app}\Start-VolleyballStudio.ps1"""; WorkingDir: "{app}"; IconFilename: "{app}\volleyball.ico"
Name: "{autodesktop}\Volleyball Studio"; Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File ""{app}\Start-VolleyballStudio.ps1"""; WorkingDir: "{app}"; IconFilename: "{app}\volleyball.ico"; Tasks: desktopicon
[Run]
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File ""{app}\Start-VolleyballStudio.ps1"""; Description: "{cm:LaunchProgram,Volleyball Studio}"; Flags: postinstall nowait skipifsilent
[Code]
function LocalMain: Boolean;
begin
 Result := FileExists(ExpandConstant('{src}\{#MainName}'));
end;
function LocalCuda: Boolean;
begin
 Result := FileExists(ExpandConstant('{src}\{#CudaName}'));
end;