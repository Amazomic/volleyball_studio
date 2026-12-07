param([string]$SourceRoot=(Join-Path $PSScriptRoot '..\..'))
$ErrorActionPreference='Stop'
$dir=Join-Path $SourceRoot 'scripts\windows-installer\v1.01'
$helper=Join-Path $dir 'Stop-InstalledStudio.ps1'
if(!(Test-Path -LiteralPath $helper -PathType Leaf)){throw 'Installer has no safe pre-extraction Studio guard'}
$setup=Get-Content (Join-Path $dir 'Volleyball-Studio.iss') -Raw
if($setup -notmatch 'ExtractTemporaryFile\(''Stop-InstalledStudio.ps1''\)' -or $setup -notmatch 'AcquireLaunchLock' -or $setup -notmatch 'DeinitializeSetup'){throw 'Installer does not guard the extraction lifecycle'}
$ps="$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe"
$work=Join-Path ([IO.Path]::GetTempPath()) ('volley-upgrade-guard-'+[guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory $work|Out-Null
$fixture=Join-Path $work 'volley-app.exe'
$child=$null
try{
 & $ps -NoProfile -ExecutionPolicy Bypass -File $helper -InstallDirectory $work
 if($LASTEXITCODE){throw 'Empty destination must be permitted'}
 Copy-Item "$env:SystemRoot\System32\cmd.exe" $fixture
 $child=Start-Process $fixture -ArgumentList @('/d','/c','ping -n 90 127.0.0.1 >nul') -WindowStyle Hidden -PassThru
 & $ps -NoProfile -ExecutionPolicy Bypass -File $helper -InstallDirectory $work
 if($LASTEXITCODE -eq 0 -or $child.HasExited){throw 'Unverified process must be blocked and left running'}
 'PASS empty destination and fail-closed unverified process'
 Stop-Process -Id $child.Id
 $child.WaitForExit(5000)|Out-Null
 $child=$null
 Remove-Item -LiteralPath $fixture
 $busy=@"
using System;
using System.Diagnostics;
using System.Net;
using System.Net.Sockets;
using System.Text;
class TestStudio {
 static void Main(string[] args) {
    var listener=new TcpListener(IPAddress.Loopback,0);
    listener.Start();
    System.IO.File.WriteAllText(args[0],((IPEndPoint)listener.LocalEndpoint).Port.ToString());
    while(true) using(var client=listener.AcceptTcpClient()) {
      var stream=client.GetStream();
      var buffer=new byte[4096];
      stream.Read(buffer,0,buffer.Length);
      string body="{""pid"":"+Process.GetCurrentProcess().Id+",""shutdown_safe"":false,""active_jobs"":[""gpu_inference""]}";
      var data=Encoding.UTF8.GetBytes(body);
      var header=Encoding.ASCII.GetBytes("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: "+data.Length+"\r\n\r\n");
      stream.Write(header,0,header.Length);stream.Write(data,0,data.Length);
    }
 }
}
"@
 $busy=$busy.Replace('""','\"')
 Add-Type -TypeDefinition $busy -OutputAssembly $fixture -OutputType ConsoleApplication
 $ready=Join-Path $work 'port.txt'
 $child=Start-Process $fixture -ArgumentList ('"'+$ready+'"') -WindowStyle Hidden -PassThru
 for($i=0;$i -lt 50 -and !(Test-Path $ready);$i++){Start-Sleep -Milliseconds 100}
 if(!(Test-Path $ready)){throw 'Busy fixture failed to bind'}
 & $ps -NoProfile -ExecutionPolicy Bypass -File $helper -InstallDirectory $work
 if($LASTEXITCODE -ne 20 -or $child.HasExited){throw "Busy process must be left running with exit 20: $LASTEXITCODE"}
 'PASS busy Studio is not stopped'
}finally{
 if($child -and !$child.HasExited){Stop-Process -Id $child.Id -ErrorAction SilentlyContinue; $child.WaitForExit(5000)|Out-Null}
 Remove-Item -LiteralPath $work -Recurse -Force
}