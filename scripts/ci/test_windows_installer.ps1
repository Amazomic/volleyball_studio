[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][string]$Installer,
    [Parameter(Mandatory=$true)][string]$TestRoot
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
$data=Join-Path $TestRoot 'data'
$exe=Join-Path $target 'volley-app.exe'
$serverId=$null
$baseUrl=$null
$installed=$false
try {
    $p=Start-Process $Installer -ArgumentList @('/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART','/CURRENTUSER','/LANG=english','/TASKS=desktopicon',('/DIR="'+$target+'"'),('/LOG="'+$TestRoot+'\install.log"')) -Wait -PassThru
    if($p.ExitCode){throw "Installer exit $($p.ExitCode)"}
    $installed=$true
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
        $p=Start-Process "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -ArgumentList @('-NoProfile','-ExecutionPolicy','Bypass','-File',('"'+$target+'\Start-VolleyballStudio.ps1"'),'-NoBrowser','-DataRoot',('"'+$data+'"')) -PassThru -RedirectStandardOutput "$TestRoot\$Label.out" -RedirectStandardError "$TestRoot\$Label.err"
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
    if(!(Test-Path "$data\.cuda-verified-v1.01")){throw 'CUDA check did not pass'}
    if((Invoke-WebRequest "$baseUrl/studio" -UseBasicParsing -TimeoutSec 10).StatusCode -ne 200){throw 'Studio page unavailable'}
    if((Invoke-Launcher -Label 'second') -ne $baseUrl){throw 'Second launch changed the URL'}
    $second=Invoke-RestMethod "$baseUrl/internal/rewrite-status" -TimeoutSec 5
    if($second.pid -ne $serverId){throw 'Second launch created a different process'}
    Write-Output 'PASS: installer, desktop/Start shortcuts, CUDA model sessions, HTTP 200, second launch reuses process'
}finally{
    if($serverId -and $baseUrl){
        $status=Invoke-RestMethod "$baseUrl/internal/rewrite-status" -TimeoutSec 5
        $owner=Get-CimInstance Win32_Process -Filter "ProcessId=$serverId"
        if($status.pid -eq $serverId -and $status.shutdown_safe -and $owner.ExecutablePath -eq $exe){Stop-Process -Id $serverId}
    }
    if($installed -and (Test-Path "$target\unins000.exe")){
        $p=Start-Process "$target\unins000.exe" -ArgumentList @('/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART',('/LOG="'+$TestRoot+'\uninstall.log"')) -Wait -PassThru
        if($p.ExitCode){throw "Uninstaller exit $($p.ExitCode)"}
        Start-Sleep -Seconds 2
        if((Test-Path $reg) -or (Test-Path $exe) -or @($links|Where-Object {Test-Path $_}).Count){throw 'Uninstaller did not remove installed app and shortcuts'}
        if($serverId -and !(Test-Path "$data\.cuda-verified-v1.01")){throw 'Uninstaller removed user data'}
        Write-Output 'PASS: uninstall removes application and shortcuts, preserves separate user data'
    }
}