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
SetupMutex=VolleyballStudio.Windows.Install
RestartApplications=no
ExtraDiskSpaceRequired=2400000000
[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "russian"; MessagesFile: "compiler:Languages\Russian.isl"
[CustomMessages]
english.UpgradeBusy=Volleyball Studio is processing a task. Finish or cancel the task before updating. Your files have not been changed.
russian.UpgradeBusy=Volleyball Studio выполняет задачу. Завершите или отмените её перед обновлением. Файлы приложения не изменены.
english.UpgradeBlocked=Volleyball Studio could not be safely stopped. Close the installed Studio and run Setup again. Your files have not been changed.
russian.UpgradeBlocked=Не удалось безопасно завершить установленную Volleyball Studio. Закройте её и повторите установку. Файлы приложения не изменены.
english.UpgradeLaunching=Volleyball Studio is starting. Finish launching it and retry Setup.
russian.UpgradeLaunching=Volleyball Studio запускается. Дождитесь окончания запуска и повторите установку.
english.UninstallBusy=Volleyball Studio is processing a task. Finish or cancel the task before uninstalling. No files have been removed.
russian.UninstallBusy=Volleyball Studio выполняет задачу. Завершите или отмените её перед удалением. Файлы не удалены.
english.UninstallBlocked=Volleyball Studio could not be safely stopped. Close the installed Studio and retry removal. No files have been removed.
russian.UninstallBlocked=Не удалось безопасно завершить установленную Volleyball Studio. Закройте её и повторите удаление. Файлы не удалены.
english.MaintenanceBusy=Volleyball Studio Setup or another maintenance operation is running. Please retry after it finishes.
russian.MaintenanceBusy=Выполняется установка или другое обслуживание Volleyball Studio. Повторите после завершения.
english.DeleteStudioData=Uninstalling Volleyball Studio permanently deletes all projects, imported files, settings and caches stored in this installation. Continue?
russian.DeleteStudioData=Все проекты, загруженные файлы, настройки и кэш в этой установке Volleyball Studio будут удалены безвозвратно. Продолжить?
english.MoveLegacy=Move projects from the previous installation into the new installation folder? These local projects will be deleted when you uninstall Volleyball Studio.
russian.MoveLegacy=Перенести проекты предыдущей версии в папку установки? При удалении Volleyball Studio эти локальные проекты будут удалены.
english.MoveFailed=The old data remains in its original folder. Close Studio and move it manually before starting the new version.
russian.MoveFailed=Данные остались в исходной папке. Закройте Studio и перенесите их вручную перед запуском новой версии.
[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"
[Files]
Source: "Get-InstallerPayload.ps1"; Flags: dontcopy
Source: "Stop-InstalledStudio.ps1"; Flags: dontcopy
Source: "Stop-InstalledStudio.ps1"; DestDir: "{app}"; Flags: ignoreversion
Source: "{code:MainArchive}"; DestDir: "{app}"; ExternalSize: 1680000000; Hash: "{#MainHash}"; Flags: external extractarchive recursesubdirs createallsubdirs ignoreversion
Source: "{code:CudaArchive}"; DestDir: "{app}"; ExternalSize: 1410029152; Hash: "{#CudaHash}"; Flags: external extractarchive recursesubdirs createallsubdirs ignoreversion
Source: "Start-VolleyballStudio.ps1"; DestDir: "{app}"; Flags: ignoreversion
Source: "volleyball.ico"; DestDir: "{app}"; Flags: ignoreversion
[Icons]
Name: "{autoprograms}\Volleyball Studio"; Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File ""{app}\Start-VolleyballStudio.ps1"""; WorkingDir: "{app}"; IconFilename: "{app}\volleyball.ico"
Name: "{autodesktop}\Volleyball Studio"; Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File ""{app}\Start-VolleyballStudio.ps1"""; WorkingDir: "{app}"; IconFilename: "{app}\volleyball.ico"; Tasks: desktopicon
[Run]
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File ""{app}\Start-VolleyballStudio.ps1"""; Description: "{cm:LaunchProgram,Volleyball Studio}"; Flags: postinstall nowait skipifsilent
[UninstallDelete]
Type: filesandordirs; Name: "{app}\.volleyball-studio"
Type: files; Name: "{app}\runtime\cuda\.verified-v1.01"
Type: files; Name: "{app}\{#CudaName}"
Type: files; Name: "{app}\{#CudaName}.partial"
Type: dirifempty; Name: "{app}\runtime\cuda"
Type: dirifempty; Name: "{app}\runtime\ort"
Type: dirifempty; Name: "{app}\runtime\openvino"
Type: dirifempty; Name: "{app}\runtime\ffmpeg"
Type: dirifempty; Name: "{app}\runtime"
Type: dirifempty; Name: "{app}\models\openvino"
Type: dirifempty; Name: "{app}\models"
Type: dirifempty; Name: "{app}\licenses"
Type: dirifempty; Name: "{app}"
[Code]
var
 LaunchLock: LongWord;
 LegacyData: String;

function CreateMutexW(Attributes: LongWord; InitialOwner: Boolean; Name: String): LongWord;
 external 'CreateMutexW@kernel32.dll stdcall';
function WaitForSingleObject(Handle: LongWord; Milliseconds: LongWord): LongWord;
 external 'WaitForSingleObject@kernel32.dll stdcall';
function ReleaseMutex(Handle: LongWord): Boolean;
 external 'ReleaseMutex@kernel32.dll stdcall';
function CloseHandle(Handle: LongWord): Boolean;
 external 'CloseHandle@kernel32.dll stdcall';

procedure ReleaseLaunchLock;
begin
 if LaunchLock <> 0 then begin
   ReleaseMutex(LaunchLock);
   CloseHandle(LaunchLock);
   LaunchLock := 0;
 end;
end;

function AcquireLaunchLock: Boolean;
var
 WaitResult: LongWord;
begin
 Result := False;
 if LaunchLock <> 0 then begin
   Result := True;
   exit;
 end;
 LaunchLock := CreateMutexW(0, False, 'Local\VolleyballStudio-v1.01-launch');
 if LaunchLock = 0 then exit;
 WaitResult := WaitForSingleObject(LaunchLock, 30000);
 Result := (WaitResult = 0) or (WaitResult = 128);
 if not Result then begin
   CloseHandle(LaunchLock);
   LaunchLock := 0;
 end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
 if CurStep = ssPostInstall then begin
   if (LegacyData <> '') and (not WizardSilent) and (not DirExists(ExpandConstant('{app}\.volleyball-studio\data'))) then
     if MsgBox(CustomMessage('MoveLegacy') + #13#10 + LegacyData, mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
       if not RenameFile(LegacyData, ExpandConstant('{app}\.volleyball-studio\data')) then
         MsgBox(CustomMessage('MoveFailed') + #13#10 + LegacyData, mbError, MB_OK);
   ReleaseLaunchLock;
 end;
end;

procedure DeinitializeSetup;
begin
 ReleaseLaunchLock;
end;


procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
 ResultCode: Integer;
 Params, Failure: String;
begin
 if CurUninstallStep <> usAppMutexCheck then exit;
 if not UninstallSilent then
   if MsgBox(CustomMessage('DeleteStudioData'), mbConfirmation, MB_YESNO or MB_DEFBUTTON2) <> IDYES then Abort;
 if CheckForMutexes('VolleyballStudio.Windows.Install') or (not AcquireLaunchLock) then begin
   SuppressibleMsgBox(CustomMessage('MaintenanceBusy'), mbError, MB_OK, IDOK);
   Abort;
 end;
 Failure := '';
 ResultCode := -1;
 Params := '-NoProfile -ExecutionPolicy Bypass -File "' +
   ExpandConstant('{app}\Stop-InstalledStudio.ps1') + '" -InstallDirectory "' +
   ExpandConstant('{app}') + '" -Uninstall';
 if not Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
   Params, '', SW_HIDE, ewWaitUntilTerminated, ResultCode) then
   Failure := CustomMessage('UninstallBlocked')
 else if ResultCode = 20 then
   Failure := CustomMessage('UninstallBusy')
 else if ResultCode <> 0 then
   Failure := CustomMessage('UninstallBlocked');
 Log('Safe installed Studio uninstall check: ' + IntToStr(ResultCode));
 if Failure <> '' then begin
   ReleaseLaunchLock;
   SuppressibleMsgBox(Failure, mbError, MB_OK, IDOK);
   Abort;
 end;
end;

procedure DeinitializeUninstall;
begin
 ReleaseLaunchLock;
end;

function CacheDirectory: String;
begin
 Result := ExpandConstant('{app}\.volleyball-studio\installer-cache\v1.01');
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
 if not AcquireLaunchLock then begin
   Result := CustomMessage('UpgradeLaunching');
   exit;
 end;
 LegacyData := '';
 if FileExists(ExpandConstant('{app}\Start-VolleyballStudio.ps1')) and
    (not DirExists(ExpandConstant('{app}\.volleyball-studio'))) and
    DirExists(ExpandConstant('{localappdata}\VolleyballStudio\v1.01\data\projects')) then
   LegacyData := ExpandConstant('{localappdata}\VolleyballStudio\v1.01\data');
 ExtractTemporaryFile('Get-InstallerPayload.ps1');
 Params := '-NoProfile -ExecutionPolicy Bypass -File "' +
   ExpandConstant('{tmp}\Get-InstallerPayload.ps1') + '" -SourceDirectory "' +
   ExpandConstant('{src}') + '" -CacheDirectory "' + CacheDirectory + '" -InstallDirectory "' + ExpandConstant('{app}') + '"';
 if not Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
   Params, '', SW_SHOW, ewWaitUntilTerminated, ResultCode) then
   Result := 'Unable to start payload preparation.'
 else if ResultCode <> 0 then
   Result := 'Payload preparation failed. Run Setup again to resume saved downloads.';
 if Result <> '' then begin
   ReleaseLaunchLock;
   exit;
 end;

 ExtractTemporaryFile('Stop-InstalledStudio.ps1');
 Params := '-NoProfile -ExecutionPolicy Bypass -File "' +
   ExpandConstant('{tmp}\Stop-InstalledStudio.ps1') + '" -InstallDirectory "' +
   ExpandConstant('{app}') + '"';
 if not Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
   Params, '', SW_HIDE, ewWaitUntilTerminated, ResultCode) then
   Result := CustomMessage('UpgradeBlocked')
 else if ResultCode = 20 then
   Result := CustomMessage('UpgradeBusy')
 else if ResultCode <> 0 then
   Result := CustomMessage('UpgradeBlocked');
 Log('Safe installed Studio shutdown check: ' + IntToStr(ResultCode));
 if Result <> '' then ReleaseLaunchLock;
end;
