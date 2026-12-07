$ErrorActionPreference='Stop'
$root=Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$launcher=Join-Path $root 'scripts\windows-installer\v1.01\Start-VolleyballStudio.ps1'
$line=Get-Content -LiteralPath $launcher | Where-Object {$_ -match '^\s*\$env:PATH='}
if(@($line).Count -ne 1){throw 'Expected exactly one isolated PATH assignment'}
$originalPath=$env:PATH
try{
    $root='C:\Volleyball Studio test'
    Invoke-Expression $line
    $resolved=Get-Command powershell.exe -ErrorAction SilentlyContinue
    $expected=Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    if(!$resolved -or $resolved.Source -ne $expected){throw 'System PowerShell missing from isolated installer PATH'}
    $output=& $resolved.Source -NoProfile -STA -EncodedCommand ([Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes('[Console]::WriteLine("WINDOWS_PICKER_READY")')))
    if($LASTEXITCODE -or $output -ne 'WINDOWS_PICKER_READY'){throw 'System PowerShell cannot start'}
    'PASS: installer PATH resolves and launches Windows PowerShell'
}finally{$env:PATH=$originalPath}