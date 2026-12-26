[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][ValidatePattern('^v?[0-9]+\.[0-9]{2}$')][string]$Version,
    [string]$NotesFile,
    [string]$Compiler = $env:VOLLEY_RELEASE_ISCC,
    [string]$WorkDirectory,
    [string]$DeploymentRoot = $env:VOLLEY_STUDIO_DEPLOY_ROOT,
    [string]$CacheDirectory,
    [switch]$Rehearse,
    [switch]$Plan,
    [switch]$Detached,
    [switch]$Resume,
    [string]$LogFile
)
$ErrorActionPreference='Stop'
$root=Split-Path -Parent $PSScriptRoot
$tag='v'+$Version.TrimStart('v')
if(!$WorkDirectory){
    $WorkDirectory=Join-Path $env:LOCALAPPDATA ("VolleyballStudio\release-work\"+$tag)
    if(!$Resume -and ((Test-Path -LiteralPath $WorkDirectory) -or (Test-Path -LiteralPath ($WorkDirectory+'.launch')))){
        $WorkDirectory+='-'+[Guid]::NewGuid().ToString('N').Substring(0,12)
    }
}
if(!$Plan){Write-Output "RELEASE_WORK=$WorkDirectory"}
if(!$Compiler){
    $cmd=Get-Command ISCC.exe -ErrorAction SilentlyContinue
    if($cmd){$Compiler=$cmd.Source}
    else{
        foreach($candidate in @("$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe","${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe")){
            if(Test-Path -LiteralPath $candidate){$Compiler=$candidate;break}
        }
    }
}
. (Join-Path $PSScriptRoot 'release\preflight.ps1')
$arguments=@((Join-Path $PSScriptRoot 'release\release_volley.py'),'--version',$tag,'--repo',$root,'--work',$WorkDirectory)
if($NotesFile){$NotesFile=[IO.Path]::GetFullPath($NotesFile)}
if($Compiler){$arguments+=@('--compiler',$Compiler)}
if(!$DeploymentRoot){$DeploymentRoot=Join-Path $env:LOCALAPPDATA 'SentinelX\workspace\volley-native-deploy'}
if($DeploymentRoot){$arguments+=@('--deployment-root',$DeploymentRoot)}
if(!$CacheDirectory){$CacheDirectory=Join-Path $env:LOCALAPPDATA 'VolleyballStudio\release-cache'}
$arguments+=@('--cache',$CacheDirectory)
if($Rehearse){$arguments+='--rehearse'}
if($Plan){$arguments+='--plan'}
if($Resume){
    if($Plan -or $Rehearse){throw 'Resume cannot be combined with Plan or Rehearse'}
    $arguments+='--resume'
}
if($LogFile){$arguments+=@('--log-file',[IO.Path]::GetFullPath($LogFile))}
if($Detached){
    $WorkDirectory=[IO.Path]::GetFullPath($WorkDirectory)
    if($Resume){
        if(!(Test-Path -LiteralPath (Join-Path $WorkDirectory 'evidence.json') -PathType Leaf)){throw 'Resume requires saved evidence.json'}
    }elseif(Test-Path -LiteralPath $WorkDirectory){throw 'Release work directory exists; preserve evidence and choose a new directory'}
    $parent=Split-Path -Parent $WorkDirectory
    $leaf=Split-Path -Leaf $WorkDirectory
    $suffix=if($Resume){'.resume-'+[Guid]::NewGuid().ToString('N').Substring(0,12)+'.launch'}else{'.launch'}
    $runDirectory=Join-Path $parent ($leaf+$suffix)
    if(Test-Path -LiteralPath $runDirectory){throw 'Release launch record exists; choose a new work directory'}
    New-Item -ItemType Directory -Path $runDirectory -ErrorAction Stop | Out-Null
    $log=Join-Path $runDirectory 'release.log'
    $result=Join-Path $runDirectory 'release.exit'
    $taskName='VolleyballStudio-Release-'+$tag+'-'+[Guid]::NewGuid().ToString('N').Substring(0,12)
    $quote={param([string]$s) "'"+$s.Replace("'","''")+"'"}
    $parameters=@{
        Version=$tag
        WorkDirectory=$WorkDirectory; DeploymentRoot=[IO.Path]::GetFullPath($DeploymentRoot)
        CacheDirectory=[IO.Path]::GetFullPath($CacheDirectory)
    }
    if($NotesFile){$parameters.NotesFile=$NotesFile}
    if($Compiler){$parameters.Compiler=[IO.Path]::GetFullPath($Compiler)}
    $call="& "+(& $quote $PSCommandPath)
    foreach($entry in $parameters.GetEnumerator()){
        $call+=" -"+$entry.Key+" "+(& $quote $entry.Value)
    }
    if($Plan){$call+=' -Plan'}
    if($Rehearse){$call+=' -Rehearse'}
    if($Resume){$call+=' -Resume'}
    $call+=' -LogFile '+(& $quote $log)
    $command=@(
        '$ErrorActionPreference=''Stop'''
        '$env:PYTHONUTF8=''1'''
        '$env:PYTHONUNBUFFERED=''1'''
        ('$Host.UI.RawUI.WindowTitle='+(& $quote ("Volleyball Studio "+$tag+" - Release")))
        'try {'
        $call
        ("[IO.File]::WriteAllText("+(& $quote $result)+",'0')")
        'Write-Host "Release completed successfully."'
        'exit 0'
        '} catch {'
        ("[IO.File]::WriteAllText("+(& $quote $result)+",'1')")
        'Write-Host ($_ | Out-String)'
        'exit 1'
        '}'
    ) -join [Environment]::NewLine
    $encoded=[Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($command))
    $action=New-ScheduledTaskAction -Execute 'powershell.exe' -Argument "-NoProfile -ExecutionPolicy Bypass -EncodedCommand $encoded" -WorkingDirectory $root
    $principal=New-ScheduledTaskPrincipal -UserId ([Security.Principal.WindowsIdentity]::GetCurrent().Name) -LogonType Interactive
    $settings=New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -MultipleInstances IgnoreNew -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
    Set-Content -LiteralPath (Join-Path $runDirectory 'task-name.txt') -Value $taskName -Encoding ASCII
    Register-ScheduledTask -TaskName $taskName -Action $action -Principal $principal -Settings $settings | Out-Null
    Start-ScheduledTask -TaskName $taskName
    Write-Output "RELEASE_TASK=$taskName"
    Write-Output "LOG=$log"
    Write-Output "RESULT=$result"
    return
}
$mutex=New-Object Threading.Mutex($false,'Local\VolleyballStudio.Release')
$locked=$false
$preparedNotes=$null
try {
    try{$locked=$mutex.WaitOne(0)}catch [Threading.AbandonedMutexException]{$locked=$true}
    if(!$locked){throw 'Another release is running'}
    $env:GH_PROMPT_DISABLED='1'
    $env:GIT_TERMINAL_PROMPT='0'
    $env:GCM_INTERACTIVE='Never'
    $env:PYTHONUTF8='1'
    if(!$Plan -and !$Resume){
        Assert-ReleaseEnvironment
        $changes=Get-ReleaseChanges $root $tag $NotesFile
        $preparedNotes=[IO.Path]::GetTempFileName()
        [IO.File]::WriteAllText($preparedNotes,$changes,[Text.UTF8Encoding]::new($false))
        $arguments+=@('--notes',$preparedNotes)
    }
    & python -u -B @arguments
    if($LASTEXITCODE -ne 0){throw "Release failed (exit $LASTEXITCODE). Inspect release-work; do not move tags or bypass failed gates."}
}finally{
    if($locked){$mutex.ReleaseMutex()}
    $mutex.Dispose()
    if($preparedNotes){[IO.File]::Delete($preparedNotes)}
}
