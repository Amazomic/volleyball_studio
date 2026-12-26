param(
    [Parameter(Mandatory=$true)][string]$PreviousInstaller,
    [Parameter(Mandatory=$true)][string]$Installer,
    [Parameter(Mandatory=$true)][string]$TestRoot,
    [Parameter(Mandatory=$true)][ValidatePattern('^[0-9a-fA-F]{64}$')][string]$ExpectedHash,
    [Parameter(Mandatory=$true)][ValidatePattern('^v[0-9]+\.[0-9]{2}$')][string]$Version
)
$ErrorActionPreference='Stop'
$reg='HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\VolleyballStudio.Windows_is1'
$links=@((Join-Path ([Environment]::GetFolderPath('DesktopDirectory')) 'Volleyball Studio.lnk'),(Join-Path ([Environment]::GetFolderPath('Programs')) 'Volleyball Studio.lnk'))
if((Test-Path $reg) -or @($links|Where-Object {Test-Path $_}).Count){throw 'Use a clean Windows test account; existing installations are protected'}
if(Test-Path $TestRoot){throw 'TestRoot must not exist'}
New-Item -ItemType Directory $TestRoot|Out-Null
$TestRoot=(Resolve-Path $TestRoot).Path
$target=Join-Path $TestRoot 'Installed Studio'
$data=Join-Path $TestRoot 'legacy-fixture'
$localData=Join-Path $target '.volleyball-studio\data'
$markerHash=$null
function Install-Version([string]$Path,[string]$Label){
    $p=Start-Process $Path -ArgumentList @('/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART','/CURRENTUSER','/LANG=english','/TASKS=desktopicon',('/DIR="'+$target+'"'),('/LOG="'+$TestRoot+'\'+$Label+'.log"')) -Wait -PassThru
    if($p.ExitCode){throw "$Label failed: $($p.ExitCode)"}
}
function Launch-Version([string]$Label){
    $p=Start-Process "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -ArgumentList @('-NoProfile','-ExecutionPolicy','Bypass','-File',('"'+$target+'\Start-VolleyballStudio.ps1"'),'-NoBrowser','-ProbeDevice','cpu') -PassThru -RedirectStandardOutput "$TestRoot\$Label.out" -RedirectStandardError "$TestRoot\$Label.err"
    if(!$p.WaitForExit(240000)){throw 'Launch timed out'}
    if($p.ExitCode){throw (Get-Content "$TestRoot\$Label.err" -Raw)}
    $url=(Get-Content "$TestRoot\$Label.out" -Tail 1).Trim()
    if($url -notmatch '^http://127\.0\.0\.1:\d+/studio$'){throw "Unexpected URL: $url"}
    return ($url -replace '/studio$','')
}
try{
    Install-Version $PreviousInstaller 'old-install'
    New-Item -ItemType Directory -Path $data | Out-Null
    $ports=[Net.NetworkInformation.IPGlobalProperties]::GetIPGlobalProperties().GetActiveTcpListeners().Port
    $port=8875..8895 | Where-Object {$ports -notcontains $_} | Select-Object -First 1
    if(!$port){throw 'No available test port'}
    $env:VOLLEY_REPOSITORY_ROOT=$target
    $env:VOLLEY_RUST_DATA_ROOT=$data
    $env:VOLLEY_RUST_BIND="127.0.0.1:$port"
    $env:VOLLEY_DEV_UI_ROOT=$null
    $base="http://$env:VOLLEY_RUST_BIND"
    $old=Start-Process "$target\volley-app.exe" -WorkingDirectory $target -WindowStyle Hidden -PassThru -RedirectStandardOutput "$TestRoot\old-launch.out" -RedirectStandardError "$TestRoot\old-launch.err"
    for($i=0;$i -lt 100;$i++){
        if($old.HasExited){throw 'Previous application stopped'}
        try{
            if((Invoke-RestMethod "$base/internal/rewrite-status" -TimeoutSec 2).pid -eq $old.Id){break}
        }catch{}
        Start-Sleep -Milliseconds 250
    }
    if($i -eq 100){throw 'Previous application unavailable'}
    $s=Invoke-RestMethod "$base/internal/rewrite-status" -TimeoutSec 5
    $oldPid=$s.pid
    if($oldPid -ne $old.Id -or !$s.shutdown_safe -or @($s.active_jobs).Count){throw 'Old server not idle'}
    Set-Content "$data\upgrade-sentinel.txt" 'fixture data preserved' -Encoding ASCII
    $markerHash=(Get-FileHash "$data\upgrade-sentinel.txt").Hash
    Install-Version $Installer 'new-upgrade'
    if(Get-Process -Id $oldPid -ErrorAction SilentlyContinue){throw 'Old process still running'}
    if((Get-FileHash "$target\volley-app.exe").Hash -ne $ExpectedHash){throw 'Upgrade binary mismatch'}
    if((Get-FileHash "$data\upgrade-sentinel.txt").Hash -ne $markerHash){throw 'Data lost on upgrade'}
    if(!(Select-String -Path "$TestRoot\new-upgrade.log" -Pattern 'Safe installed Studio shutdown check: 0' -Quiet)){throw 'Upgrade guard not exercised'}
    $base=Launch-Version 'new-launch'
    $s=Invoke-RestMethod "$base/internal/rewrite-status" -TimeoutSec 5
    if((Get-CimInstance Win32_Process -Filter "ProcessId=$($s.pid)").ExecutablePath -ne "$target\volley-app.exe"){throw 'Wrong new process'}
    if(!(Test-Path "$localData\.cpu-verified-$Version")){throw 'New CPU preflight missing'}
    if((Invoke-WebRequest "$base/studio" -UseBasicParsing -TimeoutSec 5).StatusCode -ne 200){throw 'New Studio HTTP failed'}
    Copy-Item -LiteralPath "$data\upgrade-sentinel.txt" -Destination $localData
    Install-Version $Installer 'local-upgrade'
    if((Get-FileHash "$localData\upgrade-sentinel.txt").Hash -ne $markerHash){throw 'Local data lost on upgrade'}
    'PASS previous release upgrade, guarded shutdown, new binary, preserved data and CPU model sessions'
}finally{
    if(Test-Path "$target\unins000.exe"){
        $p=Start-Process "$target\unins000.exe" -ArgumentList @('/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART',('/LOG="'+$TestRoot+'\uninstall.log"')) -Wait -PassThru
        if($p.ExitCode){throw "Cleanup uninstall failed: $($p.ExitCode)"}
        $deadline=(Get-Date).AddSeconds(30)
        while((Test-Path $target) -and (Get-Date) -lt $deadline){Start-Sleep -Milliseconds 250}
        if((Test-Path $target) -or (Test-Path $reg) -or @($links|Where-Object {Test-Path $_}).Count){throw 'Uninstall did not finish'}
        if($markerHash -and (Get-FileHash "$data\upgrade-sentinel.txt").Hash -ne $markerHash){throw 'Uninstall lost data'}
    }
}