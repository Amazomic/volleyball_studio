#define MainName "Volleyball-Studio-v1.01-setup-windows-x64.zip"
#define CudaName "Volleyball-Studio-v1.01-cuda-x64.zip"
#define MainHash "68b5c523159497f3ef15d1b05c78708c32438e5614efc2b485eded0268c03ffe"
#define CudaHash "b213bbfe222d3d392150ea06ebd53e4803c5193c256689e3f8924e4da89856a2"

[Setup]
AppId=VolleyballStudio.Windows
AppName=Volleyball Studio
AppVersion=1.01
VersionInfoProductName=Volleyball Studio
VersionInfoProductVersion=1.01.0.0
VersionInfoProductTextVersion=1.01
VersionInfoVersion=1.01.0.0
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
CloseApplications=no
SetupLogging=yes
SetupMutex=VolleyballStudio.Windows.Install
RestartApplications=no
ExtraDiskSpaceRequired=2400000000
[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "russian"; MessagesFile: "compiler:Languages\Russian.isl"
[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"
[Files]
Source: "Get-InstallerPayload.ps1"; Flags: dontcopy
Source: "{code:MainArchive}"; DestDir: "{app}"; ExternalSize: 1680000000; Hash: "{#MainHash}"; Flags: external extractarchive recursesubdirs createallsubdirs ignoreversion
Source: "{code:CudaArchive}"; DestDir: "{app}"; ExternalSize: 1410029152; Hash: "{#CudaHash}"; Flags: external extractarchive recursesubdirs createallsubdirs ignoreversion
Source: "Start-VolleyballStudio.ps1"; DestDir: "{app}"; Flags: ignoreversion
Source: "volleyball.ico"; DestDir: "{app}"; Flags: ignoreversion
[Icons]
Name: "{autoprograms}\Volleyball Studio"; Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File ""{app}\Start-VolleyballStudio.ps1"""; WorkingDir: "{app}"; IconFilename: "{app}\volleyball.ico"
Name: "{autodesktop}\Volleyball Studio"; Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File ""{app}\Start-VolleyballStudio.ps1"""; WorkingDir: "{app}"; IconFilename: "{app}\volleyball.ico"; Tasks: desktopicon
[Run]
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File ""{app}\Start-VolleyballStudio.ps1"""; Description: "{cm:LaunchProgram,Volleyball Studio}"; Flags: postinstall nowait skipifsilent
[Code]
function CacheDirectory: String;
begin
 Result := ExpandConstant('{localappdata}\VolleyballStudio\installer-cache\v1.01');
end;

function ArchivePath(Name: String): String;
begin
 Result := ExpandConstant('{src}\') + Name;
 if not FileExists(Result) then
   Result := CacheDirectory + '\' + Name;
end;

function MainArchive(Param: String): String;
begin
 Result := ArchivePath('{#MainName}');
end;

function CudaArchive(Param: String): String;
begin
 Result := ArchivePath('{#CudaName}');
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
 ResultCode: Integer;
 Params: String;
begin
 Result := '';
 ExtractTemporaryFile('Get-InstallerPayload.ps1');
 Params := '-NoProfile -ExecutionPolicy Bypass -File "' +
   ExpandConstant('{tmp}\Get-InstallerPayload.ps1') + '" -SourceDirectory "' +
   ExpandConstant('{src}') + '" -CacheDirectory "' + CacheDirectory + '"';
 if not Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
   Params, '', SW_SHOW, ewWaitUntilTerminated, ResultCode) then
   Result := 'Unable to start payload preparation.'
 else if ResultCode <> 0 then
   Result := 'Payload preparation failed. Run Setup again to resume saved downloads.';
end;
