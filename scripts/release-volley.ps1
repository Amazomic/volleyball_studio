[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][ValidatePattern('^v?[0-9]+\.[0-9]{2}$')][string]$Version,
    [string]$NotesFile,
    [string]$Compiler = $env:VOLLEY_RELEASE_ISCC,
    [string]$WorkDirectory,
    [string]$DeploymentRoot = $env:VOLLEY_STUDIO_DEPLOY_ROOT,
    [string]$CacheDirectory,
    [switch]$Rehearse,
    [switch]$Plan
)
$ErrorActionPreference='Stop'
$root=Split-Path -Parent $PSScriptRoot
$tag='v'+$Version.TrimStart('v')
if(!$WorkDirectory){$WorkDirectory=Join-Path $env:LOCALAPPDATA ("VolleyballStudio\release-work\"+$tag)}
if(!$Compiler){
    $cmd=Get-Command ISCC.exe -ErrorAction SilentlyContinue
    if($cmd){$Compiler=$cmd.Source}
    else{
        foreach($candidate in @("$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe","${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe")){
            if(Test-Path -LiteralPath $candidate){$Compiler=$candidate;break}
        }
    }
}
if(!$NotesFile){$NotesFile=Join-Path $root "docs\releases\$tag.md"}
$arguments=@((Join-Path $PSScriptRoot 'release\release_volley.py'),'--version',$tag,'--repo',$root,'--work',$WorkDirectory)
if($NotesFile){$arguments+=@('--notes',$NotesFile)}
if($Compiler){$arguments+=@('--compiler',$Compiler)}
if(!$DeploymentRoot){$DeploymentRoot=Join-Path $env:LOCALAPPDATA 'SentinelX\workspace\volley-native-deploy'}
if($DeploymentRoot){$arguments+=@('--deployment-root',$DeploymentRoot)}
if(!$CacheDirectory){$CacheDirectory=Join-Path $env:LOCALAPPDATA 'VolleyballStudio\release-cache'}
$arguments+=@('--cache',$CacheDirectory)
if($Rehearse){$arguments+='--rehearse'}
if($Plan){$arguments+='--plan'}
$mutex=New-Object Threading.Mutex($false,'Local\VolleyballStudio.Release')
$locked=$false
try {
    try{$locked=$mutex.WaitOne(0)}catch [Threading.AbandonedMutexException]{$locked=$true}
    if(!$locked){throw 'Another release is running'}
    & python -B @arguments
    if($LASTEXITCODE -ne 0){throw "Release failed (exit $LASTEXITCODE). Inspect release-work; do not move tags or bypass failed gates."}
}finally{
    if($locked){$mutex.ReleaseMutex()}
    $mutex.Dispose()
}
