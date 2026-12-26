param([string]$SourceRoot=(Join-Path $PSScriptRoot '..\..'))
$ErrorActionPreference='Stop'
$setup=Get-Content (Join-Path $SourceRoot 'scripts\windows-installer\v1.01\Volleyball-Studio.iss') -Raw
if($setup -notmatch 'CurUninstallStepChanged' -or $setup -notmatch 'usAppMutexCheck' -or $setup -notmatch 'DeinitializeUninstall' -or $setup -notmatch '\[UninstallDelete\]'){throw 'Uninstaller has no pre-removal guard or cache cleanup'}
$entries=@($setup -split '\r?\n' | Where-Object {$_ -match '^Type:'})
$recursive=@($entries | Where-Object {$_ -match 'filesandordirs'})
if($recursive.Count -ne 1 -or $recursive[0] -ne 'Type: filesandordirs; Name: "{app}\.volleyball-studio"'){throw 'Unexpected application cleanup scope'}
if($setup -notmatch 'DeleteStudioData' -or $setup -notmatch '\{app\}\\\.volleyball-studio\\installer-cache'){throw 'Missing consent or local cache'}
if($entries | Where-Object {$_ -notmatch 'Name: "\{app\}(\\|")'}){throw 'Removal outside application'}
if($setup -notmatch 'Source: "Stop-InstalledStudio.ps1"; DestDir: "\{app\}"'){throw 'Shutdown helper unavailable after installation'}
$fixture=Join-Path ([IO.Path]::GetTempPath()) ('volley-uninstall-'+[guid]::NewGuid().ToString('N'))
$state=Join-Path $fixture '.volleyball-studio'
New-Item -ItemType Directory -Path $state -Force | Out-Null
try{
    $helper=Join-Path $SourceRoot 'scripts\windows-installer\v1.01\Stop-InstalledStudio.ps1'
    & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $helper -InstallDirectory $fixture -Uninstall
    if($LASTEXITCODE -ne 21){throw 'Unowned folder accepted for deletion'}
}finally{
    [IO.Directory]::Delete($state)
    [IO.Directory]::Delete($fixture)
}
'PASS uninstall hook and scoped cleanup contract'