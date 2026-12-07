[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][string]$Compiler,
    [Parameter(Mandatory=$true)][string]$OutputDirectory
)
$ErrorActionPreference='Stop'
$compilerPath=(Resolve-Path -LiteralPath $Compiler).Path
if(!(Test-Path -LiteralPath $compilerPath -PathType Leaf)){throw 'ISCC.exe not found'}
New-Item -ItemType Directory -Force $OutputDirectory|Out-Null
$outputPath=(Resolve-Path -LiteralPath $OutputDirectory).Path
& $compilerPath "/O$outputPath" (Join-Path $PSScriptRoot 'windows-installer\v1.01\Volleyball-Studio.iss')
if($LASTEXITCODE){throw "Installer compiler failed: $LASTEXITCODE"}
$setup=Join-Path $outputPath 'Volleyball-Studio-Setup-v1.01.exe'
if(!(Test-Path -LiteralPath $setup -PathType Leaf)){throw 'Installer output missing'}
& (Join-Path $PSScriptRoot 'ci\test_windows_installer_icon.ps1') -Installer $setup
Get-FileHash -LiteralPath $setup -Algorithm SHA256