param([Parameter(Mandatory=$true)][string]$SourceDirectory,[Parameter(Mandatory=$true)][string]$TestRoot,[string]$Helper,[ValidatePattern('^v[0-9]+\.[0-9]{2}$')][string]$Version='v1.01',[switch]$FreshDownload)
$ErrorActionPreference='Stop'
if(!$Helper){$Helper=Join-Path $PSScriptRoot '..\windows-installer\v1.01\Get-InstallerPayload.ps1'}
if(!(Test-Path $helper)){throw 'Resumable installer downloader does not exist'}
if(Test-Path $TestRoot){throw 'Use a fresh test root'}
New-Item -ItemType Directory -Force $TestRoot|Out-Null
$cache=Join-Path $TestRoot 'cache'
$empty=Join-Path $TestRoot 'empty'
New-Item -ItemType Directory $cache,$empty|Out-Null
$names=@("Volleyball-Studio-$Version-setup-windows-x64.zip","Volleyball-Studio-$Version-cuda-x64.zip")
& $helper -SourceDirectory $SourceDirectory -CacheDirectory $cache
if(!$?){throw 'Local payload verification failed'}
if(@(Get-ChildItem $cache -File).Count){throw 'Offline installation should not copy verified local payloads'}
if($FreshDownload){
    $fresh=Join-Path $TestRoot 'fresh-download'
    New-Item -ItemType Directory $fresh|Out-Null
    & $helper -SourceDirectory $empty -CacheDirectory $fresh
    if(!$?){throw 'Fresh online download failed'}
    foreach($name in $names){
        if((Get-FileHash (Join-Path $fresh $name)).Hash -ne (Get-FileHash (Join-Path $SourceDirectory $name)).Hash){throw "Fresh payload differs: $name"}
    }
    'PASS: fresh online downloads from byte zero, all chunks and SHA-256'
    Remove-Item -LiteralPath $fresh -Recurse -Force
}
foreach($name in $names){
    $original=Join-Path $SourceDirectory $name
    $partial=Join-Path $cache "$name.partial"
    $inputStream=[IO.File]::OpenRead($original)
    $outputStream=[IO.File]::Create($partial)
    try{
        $remaining=$inputStream.Length-8MB
        $buffer=New-Object byte[] (1024*1024)
        while($remaining -gt 0){
            $read=$inputStream.Read($buffer,0,[int][Math]::Min($buffer.Length,$remaining))
            if($read -le 0){throw 'Unexpected end of original payload'}
            $outputStream.Write($buffer,0,$read)
            $remaining-=$read
        }
    }finally{$inputStream.Dispose();$outputStream.Dispose()}
}
& $helper -SourceDirectory $empty -CacheDirectory $cache
if(!$?){throw 'Resuming failed'}
foreach($name in $names){
    $complete=Join-Path $cache $name
    if(!(Test-Path $complete)){throw "Missing $name"}
    if(Test-Path "$complete.partial"){throw 'Partial file not promoted'}
    if((Get-FileHash $complete).Hash -ne (Get-FileHash (Join-Path $SourceDirectory $name)).Hash){throw 'Resumed content differs'}
}
& $helper -SourceDirectory $empty -CacheDirectory $cache
if(!$?){throw 'Cached payload verification failed'}
'PASS: local archives, resume from persisted partials, verified cache reuse'
