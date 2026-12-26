[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][string]$SourceDirectory,
    [Parameter(Mandatory=$true)][string]$CacheDirectory,
    [string]$InstallDirectory
)
$ErrorActionPreference='Stop'
if($PSVersionTable.PSEdition -eq 'Desktop'){$env:PSModulePath="$PSHOME\Modules"}
$assets=@(
    @{Name='Volleyball-Studio-v1.01-setup-windows-x64.zip';Size=1135676397L;Hash='68b5c523159497f3ef15d1b05c78708c32438e5614efc2b485eded0268c03ffe'},
    @{Name='Volleyball-Studio-v1.01-cuda-x64.zip';Size=1061796581L;Hash='b213bbfe222d3d392150ea06ebd53e4803c5193c256689e3f8924e4da89856a2'}
)
$base='https://github.com/Amazomic/volleyball_studio/releases/download/v1.01/'
$curl=Join-Path $env:SystemRoot 'System32\curl.exe'
if($InstallDirectory){
    $state=Join-Path $InstallDirectory '.volleyball-studio'
    $owner=Join-Path $state '.owner'
    if(Test-Path -LiteralPath $state){
        if(((Get-Item -LiteralPath $state -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) -or
           !(Test-Path -LiteralPath $owner -PathType Leaf) -or
           (Get-Content -LiteralPath $owner -Raw).Trim() -ne 'VolleyballStudio.Windows'){throw 'Unrecognized application storage'}
    }else{
        New-Item -ItemType Directory -Path $state -Force | Out-Null
        Set-Content -LiteralPath $owner -Value 'VolleyballStudio.Windows' -Encoding ASCII
    }
    foreach($path in @((Join-Path $state 'installer-cache'),$CacheDirectory)){
        if((Test-Path -LiteralPath $path) -and ((Get-Item -LiteralPath $path -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)){throw 'Invalid installer cache'}
    }
}
New-Item -ItemType Directory -Force $CacheDirectory | Out-Null
function Test-Payload([string]$Path,$Asset) {
    if(!(Test-Path -LiteralPath $Path -PathType Leaf)){return $false}
    if((Get-Item -LiteralPath $Path).Length -ne $Asset.Size){return $false}
    return ((Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash -eq $Asset.Hash)
}
foreach($asset in $assets){
    $local=Join-Path $SourceDirectory $asset.Name
    if(Test-Path -LiteralPath $local){
        if(!(Test-Payload $local $asset)){throw "Invalid local archive: $local. Remove it or replace it with the original release file."}
        Write-Host "Verified local archive: $($asset.Name)"
        continue
    }
    $final=Join-Path $CacheDirectory $asset.Name
    $partial="$final.partial"
    if(Test-Payload $final $asset){Write-Host "Verified cached archive: $($asset.Name)";continue}
    if(Test-Path -LiteralPath $final){Remove-Item -LiteralPath $final -Force}
    if(!(Test-Path -LiteralPath $curl -PathType Leaf)){throw 'Windows curl.exe is unavailable'}
    $chunkSize=32MB
    $chunk="$final.chunk"
    if(Test-Path -LiteralPath $chunk){Remove-Item -LiteralPath $chunk -Force}
    if(Test-Path -LiteralPath $partial){
        $length=(Get-Item -LiteralPath $partial).Length
        if($length -gt $asset.Size -or ($length -eq $asset.Size -and !(Test-Payload $partial $asset))){Remove-Item -LiteralPath $partial -Force}
    }
    while(!(Test-Path -LiteralPath $partial) -or (Get-Item -LiteralPath $partial).Length -lt $asset.Size){
        $offset=0L
        if(Test-Path -LiteralPath $partial){$offset=(Get-Item -LiteralPath $partial).Length}
        $end=[Math]::Min([long]($offset+$chunkSize-1),[long]($asset.Size-1))
        $expected=$end-$offset+1
        $ok=$false
        for($attempt=1;$attempt -le 8;$attempt++){
            Write-Host "Downloading $($asset.Name): $offset / $($asset.Size) bytes, attempt $attempt/8"
            $stdout="$final.http"
            $stderr="$final.error"
            $arguments=@('--silent','--show-error','--fail','--location','--connect-timeout','20','--max-time','90','--range',"$offset-$end",'--max-filesize',"$expected",'--output',('"'+$chunk+'"'),'--write-out','"%{http_code}"',($base+$asset.Name))
            $proc=Start-Process -FilePath $curl -ArgumentList $arguments -NoNewWindow -Wait -PassThru -RedirectStandardOutput $stdout -RedirectStandardError $stderr
            $http=([string](Get-Content -LiteralPath $stdout -Raw)).Trim()
            if($proc.ExitCode -eq 0 -and $http -eq '206' -and (Test-Path -LiteralPath $chunk -PathType Leaf) -and (Get-Item -LiteralPath $chunk).Length -eq $expected){
                $out=[IO.File]::Open($partial,[IO.FileMode]::Append,[IO.FileAccess]::Write,[IO.FileShare]::None)
                $inputStream=[IO.File]::OpenRead($chunk)
                try{$inputStream.CopyTo($out);$out.Flush()}finally{$inputStream.Dispose();$out.Dispose()}
                $ok=$true
            }else{
                $errorText=(Get-Content -LiteralPath $stderr -Raw)
                Write-Host "Download interrupted: curl $($proc.ExitCode), HTTP $http. $errorText"
            }
            Remove-Item -LiteralPath $chunk,$stdout,$stderr -Force -ErrorAction SilentlyContinue
            if($ok){break}
            if($attempt -lt 8){Start-Sleep -Seconds ([Math]::Min(15,2*$attempt))}
        }
        if(!$ok){throw "Unable to download $($asset.Name). Partial download is preserved at $partial. Run setup again to resume."}
    }
    if(!(Test-Payload $partial $asset)){
        Remove-Item -LiteralPath $partial -Force
        throw "SHA-256 mismatch: $($asset.Name). Run Setup again to obtain a new download."
    }
    Move-Item -LiteralPath $partial -Destination $final -Force
    Write-Host "Verified download: $($asset.Name)"
}