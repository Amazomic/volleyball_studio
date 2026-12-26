[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][string]$Installer,
    [Parameter(Mandatory=$true)][string]$TestRoot,
    [switch]$Cpu
)
$ErrorActionPreference='Stop'
$Installer=(Resolve-Path -LiteralPath $Installer).Path
$reg='HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\VolleyballStudio.Windows_is1'
$links=@(
    (Join-Path ([Environment]::GetFolderPath('DesktopDirectory')) 'Volleyball Studio.lnk'),
    (Join-Path ([Environment]::GetFolderPath('Programs')) 'Volleyball Studio.lnk')
)
if((Test-Path $reg) -or @($links|Where-Object {Test-Path $_}).Count){throw 'Existing Studio installation or shortcuts; use a clean test account'}
if(Test-Path $TestRoot){throw 'TestRoot must not exist'}
New-Item -ItemType Directory $TestRoot|Out-Null
$TestRoot=(Resolve-Path $TestRoot).Path
$target=Join-Path $TestRoot 'Installed Studio'
$data=Join-Path $target '.volleyball-studio\data'
$outside=Join-Path $TestRoot 'keep.txt'
Set-Content -LiteralPath $outside 'unrelated'
$exe=Join-Path $target 'volley-app.exe'
$device=if($Cpu){'cpu'}else{'cuda'}
$serverId=$null
$baseUrl=$null
$installed=$false
try {
    foreach($name in @('runtime\ort','runtime\cuda','runtime\openvino','runtime\ffmpeg','models\openvino','licenses')){
        New-Item -ItemType Directory -Force (Join-Path $target $name)|Out-Null
    }
    $p=Start-Process $Installer -ArgumentList @('/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART','/CURRENTUSER','/LANG=english','/TASKS=desktopicon',('/DIR="'+$target+'"'),('/LOG="'+$TestRoot+'\install.log"')) -Wait -PassThru
    if($p.ExitCode){throw "Installer exit $($p.ExitCode)"}
    $installed=$true
    $cache=Join-Path $target '.volleyball-studio\installer-cache\v1.01'
    New-Item -ItemType Directory -Force $cache|Out-Null
    foreach($suffix in @('.partial','.chunk','.http','.error')){
        $fixture=Join-Path $cache ('Volleyball-Studio-v1.01-cuda-x64.zip'+$suffix)
        if(!(Test-Path $fixture)){Set-Content $fixture 'uninstall fixture' -Encoding ASCII}
    }
    $marker=Join-Path $target 'runtime\cuda\.verified-v1.01'
    if(!(Test-Path -LiteralPath "$target\.volleyball-studio\.owner")){throw 'Missing private storage owner'}
    if(!(Test-Path $marker)){Set-Content $marker 'uninstall fixture' -Encoding ASCII}
    if(!(Test-Path $reg)){throw 'Missing Windows uninstall registration'}
    foreach($name in @('volley-app.exe','runtime\cuda\cublas64_13.dll','runtime\ort\onnxruntime.dll','runtime\openvino\openvino_c.dll','runtime\ffmpeg\ffmpeg.exe','models\rf-detr-medium.onnx','Start-VolleyballStudio.ps1','volleyball.ico','unins000.exe')){
        if(!(Test-Path (Join-Path $target $name) -PathType Leaf)){throw "Missing installed file $name"}
    }
    $shell=New-Object -ComObject WScript.Shell
    foreach($link in $links){
        if(!(Test-Path $link)){throw "Missing shortcut $link"}
        $shortcut=$shell.CreateShortcut($link)
        if($shortcut.Arguments -notlike "*$target\Start-VolleyballStudio.ps1*" -or $shortcut.IconLocation -notlike "$target\volleyball.ico*"){throw 'Incorrect shortcut target or icon'}
    }
    function Invoke-Launcher {
        param([string]$Label)
        $p=Start-Process "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -ArgumentList @('-NoProfile','-ExecutionPolicy','Bypass','-File',('"'+$target+'\Start-VolleyballStudio.ps1"'),'-NoBrowser','-ProbeDevice',$device) -PassThru -RedirectStandardOutput "$TestRoot\$Label.out" -RedirectStandardError "$TestRoot\$Label.err"
        if(!$p.WaitForExit(240000)){throw 'Launcher timed out'}
        if($p.ExitCode){throw ("Launcher failed: "+(Get-Content "$TestRoot\$Label.err" -Raw))}
        $url=(Get-Content "$TestRoot\$Label.out" -Tail 1).Trim()
        if($url -notmatch '^http://127\.0\.0\.1:\d+/studio$'){throw "Unexpected URL: $url"}
        return ($url -replace '/studio$','')
    }
    $baseUrl=Invoke-Launcher -Label 'first'
    $status=Invoke-RestMethod "$baseUrl/internal/rewrite-status" -TimeoutSec 5
    $owner=Get-CimInstance Win32_Process -Filter "ProcessId=$($status.pid)"
    if($owner.ExecutablePath -ne $exe){throw 'Not the installed process'}
    $serverId=$status.pid
    if(!(Test-Path "$data\.$device-verified-v1.01")){throw "$device check did not pass"}
    if($Cpu -and (Test-Path "$data\.cuda-verified-v1.01")){throw 'Unexpected CUDA receipt'}
    if((Invoke-WebRequest "$baseUrl/studio" -UseBasicParsing -TimeoutSec 10).StatusCode -ne 200){throw 'Studio page unavailable'}
    if((Invoke-Launcher -Label 'second') -ne $baseUrl){throw 'Second launch changed the URL'}
    $second=Invoke-RestMethod "$baseUrl/internal/rewrite-status" -TimeoutSec 5
    if($second.pid -ne $serverId){throw 'Second launch created a different process'}
    Set-Content -LiteralPath "$data\uninstall-project.json" -Value '{}' -Encoding ASCII
    Write-Output "PASS: installer, desktop/Start shortcuts, $device model sessions, HTTP 200, second launch reuses process"
}finally{
    if($serverId -and $baseUrl){
        $status=Invoke-RestMethod "$baseUrl/internal/rewrite-status" -TimeoutSec 5
        $owner=Get-CimInstance Win32_Process -Filter "ProcessId=$serverId"
        if($status.pid -ne $serverId -or !$status.shutdown_safe -or @($status.active_jobs).Count -or $owner.ExecutablePath -ne $exe){throw 'Cannot safely exercise uninstaller on running Studio'}
    }
    if($installed -and (Test-Path "$target\unins000.exe")){
        $p=Start-Process "$target\unins000.exe" -ArgumentList @('/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART',('/LOG="'+$TestRoot+'\uninstall.log"')) -Wait -PassThru
        if($p.ExitCode){throw "Uninstaller exit $($p.ExitCode)"}
        $deadline=(Get-Date).AddSeconds(30)
        while((Test-Path $target) -and (Get-Date) -lt $deadline){Start-Sleep -Milliseconds 250}
        if($serverId){
            if(Get-Process -Id $serverId -ErrorAction SilentlyContinue){throw 'Uninstaller left Studio running'}
            if(!(Select-String -Path "$TestRoot\uninstall.log" -Pattern 'Safe installed Studio uninstall check: 0' -Quiet)){throw 'Safe uninstall guard not executed'}
        }
        if(Test-Path (Join-Path $target '.volleyball-studio\installer-cache\v1.01')){throw 'Uninstaller left its download cache'}
        Start-Sleep -Seconds 2
        if((Test-Path $reg) -or (Test-Path $target) -or @($links|Where-Object {Test-Path $_}).Count){throw 'Uninstaller did not remove installed app and shortcuts'}
        if((Test-Path -LiteralPath $data) -or !(Test-Path -LiteralPath $outside)){throw 'Invalid uninstall scope'}
        Write-Output 'PASS: uninstall removes private state and preserves external files'
    }
}