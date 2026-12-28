[CmdletBinding()]
param(
    [ValidateSet("Open","Deploy","Restart","Probe","LauncherProbe")]
    [string]$Action="Open",
    [string]$DeploymentRoot="",
    [ValidatePattern('^[a-f0-9]{32}$')]
    [string]$WorkerId="",
    [ValidatePattern('^127\.0\.0\.1:[0-9]{4,5}$')]
    [string]$Bind="127.0.0.1:8875",
    [int]$RestartFromPid=0,
    [string]$RuntimeDataRoot="",
    [switch]$RuntimeReadOnly,
    [ValidateRange(1,3600)]
    [int]$LockTimeoutSeconds=1800,
    [ValidateRange(0,3600)]
    [int]$IdleTimeoutSeconds=900,
    [ValidateRange(1,12)]
    [int]$MaxBuildAttempts=6,
    [string]$ProbeTrace="",
    [string]$ProbeState="",
    [string]$ProbeVersion="",
    [ValidateRange(0,5000)]
    [int]$ProbeDelayMilliseconds=200
)
$ErrorActionPreference="Stop"
Set-StrictMode -Version Latest

if([string]::IsNullOrWhiteSpace($DeploymentRoot)){
    $source=Split-Path -Parent $PSScriptRoot
    $DeploymentRoot=if($source -like '*\.studio\deploy'){$source}else{Join-Path $source '.studio\deploy'}
}
$root=[System.IO.Path]::GetFullPath($DeploymentRoot).TrimEnd([char[]]@('\','/'))
if($Action -eq "Restart" -and $env:VOLLEY_LAUNCH_PID){
    $RestartFromPid=[int]$env:VOLLEY_LAUNCH_PID
    $RuntimeDataRoot=$env:VOLLEY_LAUNCH_DATA
    $RuntimeReadOnly=$env:VOLLEY_LAUNCH_READONLY -eq "1"
    if($env:VOLLEY_LAUNCH_BIND -notmatch '^127\.0\.0\.1:[0-9]{4,5}$'){throw "Invalid Studio restart bind"}
    $Bind=$env:VOLLEY_LAUNCH_BIND
    $env:VOLLEY_LAUNCH_PID=$null
    $env:VOLLEY_LAUNCH_DATA=$null
    $env:VOLLEY_LAUNCH_BIND=$null
    $env:VOLLEY_LAUNCH_READONLY=$null
}
$bindUrl="http://$Bind"
$env:VOLLEY_STUDIO_BIND=$Bind
if($RestartFromPid -lt 0){throw "Invalid restart PID"}
if($RuntimeReadOnly -and $RuntimeDataRoot){throw "Conflicting runtime data modes"}
if($RuntimeDataRoot){$env:VOLLEY_STUDIO_DATA_ROOT=$RuntimeDataRoot}
if($RestartFromPid -gt 0 -or $RuntimeReadOnly -or $RuntimeDataRoot){
    $env:VOLLEY_STUDIO_RESTART_READONLY=if($RuntimeReadOnly){"1"}else{"0"}
}
if($RestartFromPid -gt 0){
    $env:VOLLEY_STUDIO_RESTART_GENERATION=[guid]::NewGuid().ToString("N")
}
$shaHasher=[System.Security.Cryptography.SHA256]::Create()
try{
    $digest=$shaHasher.ComputeHash([System.Text.Encoding]::UTF8.GetBytes($root.ToLowerInvariant()))
}finally{
    $shaHasher.Dispose()
}
$lockName="Global\VolleyballStudioDeploy_"+([BitConverter]::ToString($digest).Replace("-","").Substring(0,24))
$launchDir=Join-Path $root ".studio-runtime\launches"
function Start-Deferred([string]$reason){
    $id=[guid]::NewGuid().ToString("N")
    $pendingLog=Join-Path $launchDir "$id.log"
    $arguments=@("-NoProfile","-NonInteractive","-ExecutionPolicy","Bypass","-File",('"' + $PSCommandPath + '"'),
        "-WorkerId",$id,"-DeploymentRoot",('"' + $root + '"'),"-Bind",$Bind,"-Action",$Action,"-MaxBuildAttempts",$MaxBuildAttempts,
        "-RestartFromPid",$RestartFromPid)
    if($RuntimeReadOnly){$arguments+="-RuntimeReadOnly"}
    if($RuntimeDataRoot){$arguments+=@("-RuntimeDataRoot",('"' + $RuntimeDataRoot + '"'))}
    if($Action -eq "Probe"){
        $arguments+=@("-ProbeTrace",('"'+$ProbeTrace+'"'),"-ProbeState",('"'+$ProbeState+'"'),
            "-ProbeVersion",$ProbeVersion,"-ProbeDelayMilliseconds",$ProbeDelayMilliseconds)
    }
    $worker=Start-Process -FilePath powershell.exe -ArgumentList $arguments -WindowStyle Hidden -WorkingDirectory $env:TEMP -PassThru
    $timer=[Diagnostics.Stopwatch]::StartNew()
    while($timer.Elapsed.TotalSeconds -lt 10){
        if($worker.HasExited -and $worker.ExitCode -ne 0){throw "Deferred launch failed: $pendingLog"}
        if(Test-Path -LiteralPath $pendingLog){
            Write-Output "QUEUED: PID $($worker.Id) $reason LOG $pendingLog"
            return
        }
        Start-Sleep -Milliseconds 50
    }
    throw "Deferred launch did not acknowledge request: $pendingLog"
}
$mutex=New-Object System.Threading.Mutex($false,$lockName)
$script:ownsLock=$false

function Git-Text([string[]]$Arguments){
    $previous=$ErrorActionPreference
    try{
        $ErrorActionPreference="Continue"
        $output=@(& git -C $root @Arguments 2>&1)
        $exitCode=$LASTEXITCODE
    }finally{
        $ErrorActionPreference=$previous
    }
    if($exitCode -ne 0){throw "git $($Arguments -join ' ') failed (exit $exitCode): $(($output|Out-String).Trim())"}
    $stdout=@($output|Where-Object {$_ -isnot [System.Management.Automation.ErrorRecord] -and $_.ToString() -notmatch '^warning:'})
    return (($stdout|Out-String).Trim())
}

function Confirm-Checkout {
    if(-not (Test-Path -LiteralPath (Join-Path $root "start-volley-ui.cmd"))){
        throw "Missing Studio launcher in deployment clone: $root"
    }
    $branch=Git-Text @("symbolic-ref","--quiet","--short","HEAD")
    if($branch -ne "develop"){throw "Deployment clone must use develop, got: $branch"}
    $modified=Git-Text @("status","--porcelain","--untracked-files=no")
    if($modified){throw "Deployment clone has uncommitted tracked changes"}
}

function Update-Checkout {
    Confirm-Checkout
    [void](Git-Text @("fetch","--quiet","origin","+refs/heads/develop:refs/remotes/origin/develop"))
    $published=Git-Text @("rev-parse","refs/remotes/origin/develop")
    $sha=Git-Text @("rev-parse","HEAD")
    if($sha -ne $published){
        [void](Git-Text @("checkout","--quiet","--no-overwrite-ignore","-B","develop",$published))
        $sha=Git-Text @("rev-parse","HEAD")
    }
    if($sha -ne $published){throw "Deployment develop does not match origin/develop"}
    return $sha
}

function Published-Sha {
    $response=Git-Text @("ls-remote","origin","refs/heads/develop")
    $match=[regex]::Match($response,"^([0-9a-fA-F]{40})\s+refs/heads/develop$")
    if(-not $match.Success){throw "Cannot verify published develop SHA"}
    return $match.Groups[1].Value.ToLowerInvariant()
}

function Get-LiveSha {
    try{
        $response=Invoke-WebRequest -UseBasicParsing -Uri "$bindUrl/studio" -TimeoutSec 5
        if($response.StatusCode -ne 200){return ""}
        $match=[regex]::Match($response.Content,'class="studio-build-commit"\s+title="[^"]*?([0-9a-fA-F]{40})"')
        if($match.Success){return $match.Groups[1].Value.ToLowerInvariant()}
    }catch {
        if($_.Exception -isnot [System.Net.WebException] -and
           $_.Exception.GetType().FullName -notin @("System.Net.Http.HttpRequestException", "Microsoft.PowerShell.Commands.HttpResponseException")){throw}
        return ""
    }
    return ""
}

function Invoke-Launcher([string]$Command){
    $previous=$ErrorActionPreference
    try{
        $ErrorActionPreference="Continue"
        if($Command -eq "/daemon"){
            $launcher=Join-Path $root "start-volley-ui.cmd"
            $arguments='/d /s /c ""'+$launcher+'" /daemon >NUL 2>&1"'
            $process=Start-Process -FilePath $env:ComSpec -ArgumentList $arguments -WindowStyle Hidden -PassThru
            $process.WaitForExit()
            $exitCode=$process.ExitCode
            $output=@("Check Studio runtime logs for daemon startup details")
        }else{
            $output=@(& (Join-Path $root "start-volley-ui.cmd") $Command 2>&1)
            $exitCode=$LASTEXITCODE
        }
    }finally{
        $ErrorActionPreference=$previous
    }
    if($exitCode -ne 0){throw "Studio launcher $Command failed (exit $exitCode): $(($output|Select-Object -Last 12|Out-String).Trim())"}
    Write-Output "Launcher $($Command): OK"
}

function Wait-For-Idle {
    $deadline=if($WorkerId){[DateTime]::MaxValue}else{[DateTime]::UtcNow.AddSeconds($IdleTimeoutSeconds)}
    while($true){
        try{
            $status=Invoke-RestMethod -Uri "$bindUrl/internal/rewrite-status" -TimeoutSec 5
        }catch {
        if($_.Exception -isnot [System.Net.WebException] -and
           $_.Exception.GetType().FullName -notin @("System.Net.Http.HttpRequestException", "Microsoft.PowerShell.Commands.HttpResponseException")){throw}
            return
        }
        if($status.name -notin @("Volleyball Studio - development instance","Volleyball Studio - standalone Rust rewrite (development only)")){
            throw "Port $Bind belongs to an unrecognized service"
        }
        if($status.shutdown_safe -eq $true -and @($status.active_jobs).Count -eq 0){
            $script:waiting=$false
            return
        }
        if(-not $WorkerId){
            throw [OperationCanceledException]::new("Studio busy, jobs=$(@($status.active_jobs).Count), shutdown_safe=$($status.shutdown_safe)")
        }
        if(-not $script:waiting){
            Write-Output "WAITING: Studio busy, jobs=$(@($status.active_jobs).Count), shutdown_safe=$($status.shutdown_safe)"
            $script:waiting=$true
        }
        if([DateTime]::UtcNow -ge $deadline){
            throw "Studio is busy; deployment remains pending (no active job was stopped)"
        }
        Start-Sleep -Seconds 5
    }
}

function Stop-When-Idle {
    $deadline=if($WorkerId){[DateTime]::MaxValue}else{[DateTime]::UtcNow.AddSeconds($IdleTimeoutSeconds)}
    while($true){
        Wait-For-Idle
        try{
            Invoke-Launcher "/stop"
            return
        }catch{
            if($_.Exception.Message -notmatch 'graceful shutdown refused|409|Conflict' -or [DateTime]::UtcNow -ge $deadline){throw}
            Start-Sleep -Milliseconds 500
        }
    }
}

function Get-LivePid {
    try{
        $status=Invoke-RestMethod -Uri "$bindUrl/internal/rewrite-status" -TimeoutSec 5
        return [int]$status.pid
    }catch {
        if($_.Exception -isnot [System.Net.WebException] -and
           $_.Exception.GetType().FullName -notin @("System.Net.Http.HttpRequestException", "Microsoft.PowerShell.Commands.HttpResponseException")){throw}
        return 0
    }
}

function Restart-Satisfied {
    if($RestartFromPid -eq 0){return $true}
    $livePid=Get-LivePid
    return ($livePid -gt 0 -and $livePid -ne $RestartFromPid)
}

function Get-Rollback([int]$pidBefore) {
    if($pidBefore -eq 0){return $null}
    Invoke-Launcher "/status" | Out-Host
    $live=Invoke-RestMethod -Uri "$bindUrl/internal/rewrite-status" -TimeoutSec 5
    $shaBefore=Get-LiveSha
    $ownerPath=Join-Path $root ".studio-runtime\windows-owner.json"
    $owner=Get-Content -LiteralPath $ownerPath -Raw | ConvertFrom-Json
    $binary=[System.IO.Path]::GetFileName([string]$owner.binary)
    if($live.pid -ne $pidBefore -or $owner.pid -ne $pidBefore -or
       $shaBefore -notmatch '^[a-f0-9]{40}$' -or $owner.sha -ne $shaBefore -or
       $binary -notmatch "^volley-app-$shaBefore(?:-restart-[a-f0-9]{32})?\.exe$" -or
       -not (Test-Path -LiteralPath (Join-Path $root ".studio-runtime\bin\$binary") -PathType Leaf)){
        throw "Cannot verify the running Studio executable for rollback"
    }
    $readOnly=$live.isolated_writes_enabled -ne $true
    $dataRoot=if($owner.PSObject.Properties["data_root"]){$owner.data_root}else{$RuntimeDataRoot}
    if(-not $readOnly -and ($dataRoot -notmatch '^[a-zA-Z]:\\' -or
       $dataRoot -match '(^|\\)\.\.(\\|$)' -or
       -not (Test-Path -LiteralPath $dataRoot -PathType Container))){
        throw "The running legacy Studio has no recorded data root; supply its verified -RuntimeDataRoot before deployment"
    }
    return @{
        binary=$binary
        sha=$shaBefore
        readOnly=$readOnly
        dataRoot=$dataRoot
    }
}

function Restore-Previous($rollback) {
    if((Get-LivePid) -gt 0){Stop-When-Idle}
    $readOnly=$env:VOLLEY_STUDIO_RESTART_READONLY
    $dataRoot=$env:VOLLEY_STUDIO_DATA_ROOT
    try{
        $env:VOLLEY_STUDIO_ROLLBACK_BINARY=$rollback.binary
        $env:VOLLEY_STUDIO_RESTART_READONLY=if($rollback.readOnly){"1"}else{"0"}
        $env:VOLLEY_STUDIO_DATA_ROOT=$rollback.dataRoot
        Invoke-Launcher "/daemon"
        if((Get-LiveSha) -ne $rollback.sha -or (Get-LivePid) -le 0){
            throw "Restored Studio did not serve the previous SHA $($rollback.sha)"
        }
        Write-Output "RESTORED: $($rollback.sha) $bindUrl/studio"
    }finally{
        $env:VOLLEY_STUDIO_ROLLBACK_BINARY=$null
        $env:VOLLEY_STUDIO_RESTART_READONLY=$readOnly
        $env:VOLLEY_STUDIO_DATA_ROOT=$dataRoot
    }
}

function Invoke-Deployment {
    for($attempt=1;$attempt -le $MaxBuildAttempts;$attempt++){
        Confirm-Checkout
        Invoke-Launcher "/status"
        if($Action -eq "Restart" -and $RestartFromPid -eq 0){
            $script:RestartFromPid=Get-LivePid
            $env:VOLLEY_STUDIO_RESTART_GENERATION=[guid]::NewGuid().ToString("N")
        }
        $published=Published-Sha
        $local=Git-Text @("rev-parse","HEAD")
        if($local -eq $published -and (Get-LiveSha) -eq $published){
            if((Restart-Satisfied) -and (Published-Sha) -eq $published){
                Write-Output "SKIPPED: Studio already serves $published"
                return
            }
        }
        Wait-For-Idle
        $target=Update-Checkout
        $live=Get-LiveSha
        if($live -eq $target -and (Restart-Satisfied)){
            if((Published-Sha) -eq $target){
                Write-Output "SKIPPED: Studio already serves $target"
                return
            }
            Write-Output "SUPERSEDED: latest develop changed during the queue check"
            continue
        }
        Write-Output "BUILD: $target"
        Invoke-Launcher "/build"
        if((Published-Sha) -ne $target){
            Write-Output "SUPERSEDED: a newer develop commit arrived during build"
            continue
        }

        Wait-For-Idle
        if((Published-Sha) -ne $target){
            Write-Output "SUPERSEDED: a newer develop commit arrived before restart"
            continue
        }

        $previousPid=Get-LivePid
        $rollback=Get-Rollback $previousPid
        if($null -ne $rollback){
            Stop-When-Idle
            if(-not $RuntimeReadOnly -and -not $RuntimeDataRoot){
                $env:VOLLEY_STUDIO_RESTART_READONLY=if($rollback.readOnly){"1"}else{"0"}
                $env:VOLLEY_STUDIO_DATA_ROOT=$rollback.dataRoot
            }
        }
        try{
            Invoke-Launcher "/daemon"
            $deployed=Get-LiveSha
            if($deployed -ne $target){
                throw "Live Studio SHA $deployed does not match built SHA $target"
            }
            $deployedPid=Get-LivePid
            if($deployedPid -le 0 -or $deployedPid -eq $previousPid -or ($RestartFromPid -gt 0 -and $deployedPid -eq $RestartFromPid)){
                throw "Studio did not start a new verified process"
            }
        }catch{
            $startupError=$_
            if($null -ne $rollback){
                try{Restore-Previous $rollback}
                catch{throw "Studio startup failed: $startupError. Rollback also failed: $_"}
            }
            throw $startupError
        }
        if((Published-Sha) -eq $target){
            Write-Output "DEPLOYED: $target $bindUrl/studio PID $deployedPid"
            return
        }
        Write-Output "SUPERSEDED: another published commit requires the next build"
    }
    throw "Develop advanced too often; no outdated build was marked complete"
}

function Invoke-Queue {
    try{
        $script:ownsLock=$mutex.WaitOne(0)
        if(-not $ownsLock){
            if(-not $WorkerId -and $Action -ne "Probe"){throw [OperationCanceledException]::new("another Studio launch is running")}
            Write-Output "WAITING: another Studio launch is running"
            $script:ownsLock=if($WorkerId){$mutex.WaitOne()}else{$mutex.WaitOne([TimeSpan]::FromSeconds($LockTimeoutSeconds))}
        }
    }catch [System.Threading.AbandonedMutexException]{
        $script:ownsLock=$true
    }
    if(-not $ownsLock){throw "Deployment queue wait timed out ($LockTimeoutSeconds seconds)"}

    if($Action -eq "LauncherProbe"){
        Invoke-Launcher "/daemon"
    }elseif($Action -eq "Probe"){
        if(-not $ProbeTrace -or -not $ProbeState -or $ProbeVersion -notmatch '^[a-zA-Z0-9._-]{1,40}$'){
            throw "Probe requires trace, state and safe version"
        }
        $existing=if(Test-Path -LiteralPath $ProbeState){(Get-Content -LiteralPath $ProbeState -Raw).Trim()}else{""}
        if($existing -eq $ProbeVersion){
            Add-Content -LiteralPath $ProbeTrace -Value "skip:$ProbeVersion"
        }else{
            Add-Content -LiteralPath $ProbeTrace -Value "build:$ProbeVersion"
            Start-Sleep -Milliseconds $ProbeDelayMilliseconds
            Set-Content -LiteralPath $ProbeState -Value $ProbeVersion -Encoding ascii
        }
    }else{
        Invoke-Deployment
    }
}
try{
    $script:waiting=$false
    $requestId=if($WorkerId){$WorkerId}else{[guid]::NewGuid().ToString("N")}
    [void][IO.Directory]::CreateDirectory($launchDir)
    $log=Join-Path $launchDir "$requestId.log"
    $ticks=(Get-Process -Id $PID).StartTime.ToUniversalTime().Ticks
    Set-Content -LiteralPath $log -Value "PID $PID $ticks" -Encoding utf8
    try{
        Invoke-Queue | ForEach-Object {
            Add-Content -LiteralPath $log -Value $_ -Encoding utf8
            Write-Output $_
        }
        Add-Content -LiteralPath $log -Value "DONE" -Encoding utf8
        if($Action -eq "Open"){Start-Process "$bindUrl/studio"}
    }catch [OperationCanceledException]{
        if($WorkerId){throw}
        $reason=$_.Exception.Message
        Start-Deferred $reason
        Add-Content -LiteralPath $log -Value "DEFERRED: $reason" -Encoding utf8
    }catch{
        Add-Content -LiteralPath $log -Value ("FAILED: " + ($_.Exception.Message -replace '\s+',' ')) -Encoding utf8
        throw "Studio launch failed: $_ LOG $log"
    }
}finally{
    if($ownsLock){$mutex.ReleaseMutex()}
    $mutex.Dispose()
}
