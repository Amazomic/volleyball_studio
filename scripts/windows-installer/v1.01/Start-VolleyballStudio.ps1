param([switch]$NoBrowser,[ValidateSet("cuda","cpu")][string]$ProbeDevice="cuda")
$ErrorActionPreference='Stop'
if($PSVersionTable.PSEdition -eq 'Desktop'){$env:PSModulePath="$PSHOME\Modules"}
$root=$PSScriptRoot
$exe=Join-Path $root 'volley-app.exe'
$state=Join-Path $root '.volleyball-studio'
$DataRoot=Join-Path $state 'data'
foreach($dir in @($state,$DataRoot,(Join-Path $state 'tmp'))){
 if(Test-Path -LiteralPath $dir){
  $item=Get-Item -LiteralPath $dir -Force
  if(!$item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)){throw "Invalid application storage: $dir"}
 }
}
Add-Type -AssemblyName System.Windows.Forms
$mutex=New-Object Threading.Mutex($false,'Local\VolleyballStudio-v1.01-launch')
$locked=$false
$started=$null
try{
 try{$locked=$mutex.WaitOne(30000)}catch [Threading.AbandonedMutexException]{$locked=$true}
 if(!$locked){throw 'Another Studio launch is in progress.'}
 foreach($file in @('volley-app.exe','runtime\ort\onnxruntime.dll','runtime\cuda\cublas64_13.dll','runtime\openvino\openvino_c.dll','runtime\ffmpeg\ffmpeg.exe','models\rf-detr-medium.onnx')){if(!(Test-Path (Join-Path $root $file) -PathType Leaf)){throw "Installation incomplete: $file"}}
 $ports=@([Net.NetworkInformation.IPGlobalProperties]::GetIPGlobalProperties().GetActiveTcpListeners()|ForEach-Object {$_.Port})
 $url=$null
 foreach($port in 8875..8895){
  if($ports -contains $port){
   try{
    $status=Invoke-RestMethod "http://127.0.0.1:$port/internal/rewrite-status" -TimeoutSec 2
    if($status.pid){
     $owner=Get-CimInstance Win32_Process -Filter "ProcessId=$($status.pid)"
     if($owner.ExecutablePath -eq $exe){$url="http://127.0.0.1:$port";break}
    }
   }catch{}
  }
 }
 if(!$url){
  $port=8875..8895|Where-Object {$ports -notcontains $_}|Select-Object -First 1
  if(!$port){throw 'No available Studio port in 8875-8895.'}
  $tmp=Join-Path $state 'tmp'
  New-Item -ItemType Directory -Force -Path $DataRoot,$tmp|Out-Null
  $env:TEMP=$tmp
  $env:TMP=$tmp
  $env:CUDA_CACHE_PATH=Join-Path $state 'cuda-cache'
  $env:VOLLEY_REPOSITORY_ROOT=$root
  $env:VOLLEY_DEV_UI_ROOT=$null
  $env:VOLLEY_RUST_DATA_ROOT=$DataRoot
  $env:VOLLEY_RUST_BIND="127.0.0.1:$port"
  $env:ORT_DYLIB_PATH=Join-Path $root 'runtime\ort\onnxruntime.dll'
  $env:VOLLEY_OPENVINO_C_LIB=Join-Path $root 'runtime\openvino\openvino_c.dll'
  $env:PATH="$root;$root\runtime\ort;$root\runtime\cuda;$root\runtime\openvino;$root\runtime\ffmpeg;$env:SystemRoot\System32;$env:SystemRoot\System32\WindowsPowerShell\v1.0;$env:SystemRoot"
  $env:CUDA_PATH=$null
  $env:CUDA_PATH_V13_4=$null
  $started=Start-Process $exe -WorkingDirectory $root -WindowStyle Hidden -PassThru -RedirectStandardOutput (Join-Path $DataRoot 'launcher.log') -RedirectStandardError (Join-Path $DataRoot 'launcher-error.log')
  for($i=0;$i -lt 80;$i++){
   if($started.HasExited){throw "Studio stopped. See $DataRoot\launcher-error.log"}
   try{
    $status=Invoke-RestMethod "http://127.0.0.1:$port/internal/rewrite-status" -TimeoutSec 2
    if($status.pid -eq $started.Id){$url="http://127.0.0.1:$port";break}
   }catch{}
   Start-Sleep -Milliseconds 250
  }
  if(!$url){throw 'Studio failed to start.'}
 }
 $marker=Join-Path $DataRoot ".$ProbeDevice-verified-v1.01"
 if(!(Test-Path $marker)){
  try{
   $body=@{probe_runtime=$true;device=$ProbeDevice}|ConvertTo-Json -Compress
   $probe=Invoke-RestMethod "$url/api/inference/native/preflight" -Method Post -ContentType 'application/json' -Body $body -TimeoutSec 180
   if($probe.device -ne $ProbeDevice -or !$probe.model_checks_passed -or @($probe.runtime_sessions).Count -lt 2 -or @($probe.runtime_sessions|Where-Object {!$_.session_opened}).Count){throw ($probe.runtime_sessions|ConvertTo-Json -Compress -Depth 6)}
   Set-Content $marker "$ProbeDevice model sessions verified" -Encoding ASCII
  }catch{
   if($NoBrowser){throw}
   [void][Windows.Forms.MessageBox]::Show("$ProbeDevice verification failed. Check the runtime and drivers. Details: $_",'Volleyball Studio','OK','Warning')
  }
 }
 if(!$NoBrowser){Start-Process "$url/studio"}
 Write-Output "$url/studio"
}catch{
 if($started -and !$started.HasExited -and !$url){Stop-Process -Id $started.Id -ErrorAction SilentlyContinue}
 if(!$NoBrowser){[void][Windows.Forms.MessageBox]::Show($_.Exception.Message,'Volleyball Studio','OK','Error')}
 Write-Error $_
 exit 1
}finally{
 if($locked){$mutex.ReleaseMutex()}
 $mutex.Dispose()
}