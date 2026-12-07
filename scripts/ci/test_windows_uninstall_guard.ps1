param([string]$SourceRoot=(Join-Path $PSScriptRoot '..\..'))
$ErrorActionPreference='Stop'
$setup=Get-Content (Join-Path $SourceRoot 'scripts\windows-installer\v1.01\Volleyball-Studio.iss') -Raw
if($setup -notmatch 'CurUninstallStepChanged' -or $setup -notmatch 'usAppMutexCheck' -or $setup -notmatch 'DeinitializeUninstall' -or $setup -notmatch '\[UninstallDelete\]'){throw 'Uninstaller has no pre-removal guard or cache cleanup'}
$entries=@($setup -split '\r?\n' | Where-Object {$_ -match '^Type:'})
if(@($entries | Where-Object {$_ -match 'installer-cache'}).Count -lt 3){throw 'Missing download cache cleanup'}
if(@($entries | Where-Object {$_ -match 'filesandordirs|\\v1\.01\\data|\{app\}\\\*'}).Count){throw 'Unsafe recursive deletion or project-data removal'}
if($setup -notmatch 'Source: "Stop-InstalledStudio.ps1"; DestDir: "\{app\}"'){throw 'Shutdown helper unavailable after installation'}
'PASS uninstall hook and scoped cleanup contract'