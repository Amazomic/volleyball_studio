param([Parameter(Mandatory=$true)][string]$InstallDirectory,[switch]$Uninstall)
$ErrorActionPreference='Stop'
if($PSVersionTable.PSEdition -eq 'Desktop'){$env:PSModulePath="$PSHOME\Modules"}
$root=[IO.Path]::GetFullPath($InstallDirectory).TrimEnd('\')
$exe=Join-Path $root 'volley-app.exe'
$uninstallAncestors=@{}
if($Uninstall){
    $state=Join-Path $root '.volleyball-studio'
    if(Test-Path -LiteralPath $state){
        $owner=Join-Path $state '.owner'
        if(((Get-Item -LiteralPath $state -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) -or
           !(Test-Path -LiteralPath $owner -PathType Leaf) -or
           (Get-Content -LiteralPath $owner -Raw).Trim() -ne 'VolleyballStudio.Windows'){exit 21}
        $pending=New-Object 'System.Collections.Generic.Stack[string]'
        $pending.Push($state)
        while($pending.Count){
            foreach($item in (Get-ChildItem -LiteralPath $pending.Pop() -Force)){
                if($item.Attributes -band [IO.FileAttributes]::ReparsePoint){exit 21}
                if($item.PSIsContainer){$pending.Push($item.FullName)}
            }
        }
    }
    $child=Get-CimInstance Win32_Process -Filter "ProcessId=$PID"
    for($depth=0;$child -and $depth -lt 12;$depth++){
        $parent=Get-CimInstance Win32_Process -Filter "ProcessId=$($child.ParentProcessId)"
        if(!$parent -or $parent.CreationDate -gt $child.CreationDate){break}
        if($parent.ExecutablePath -and
            [IO.Path]::GetDirectoryName($parent.ExecutablePath) -eq $root -and
            $parent.Name -match '^unins[0-9]{3}\.exe$'){
            $uninstallAncestors[[int]$parent.ProcessId]=$parent.CreationDate
        }
        $child=$parent
    }
}
function Get-InstalledProcesses {
    @(Get-CimInstance Win32_Process | Where-Object {
        $_.ExecutablePath -and $_.ExecutablePath.StartsWith($root+'\',[StringComparison]::OrdinalIgnoreCase) -and
        !($uninstallAncestors.ContainsKey([int]$_.ProcessId) -and $uninstallAncestors[[int]$_.ProcessId] -eq $_.CreationDate)
    })
}
function Get-VerifiedStatus($process) {
    $listeners=@(Get-NetTCPConnection -OwningProcess $process.ProcessId -State Listen -ErrorAction SilentlyContinue |
        Where-Object LocalAddress -eq '127.0.0.1')
    foreach($listener in $listeners){
        try {
            $url="http://127.0.0.1:$($listener.LocalPort)/internal/rewrite-status"
            $status=Invoke-RestMethod $url -TimeoutSec 3
            if($status.pid -eq $process.ProcessId -and $status.PSObject.Properties['shutdown_safe'] -and $status.PSObject.Properties['active_jobs']){
                return [pscustomobject]@{Url=$url;Status=$status}
            }
        } catch {}
    }
    return $null
}
try {
    $processes=@(Get-InstalledProcesses)
    if(!$processes.Count){exit 0}
    $studios=@($processes | Where-Object ExecutablePath -eq $exe)
    if($studios.Count -ne 1){
        Write-Output 'Installation directory is in use by another process.'
        exit 21
    }
    $studio=$studios[0]
    $verified=Get-VerifiedStatus $studio
    if(!$verified){Write-Output 'Cannot verify the installed Studio process.';exit 21}
    if($verified.Status.shutdown_safe -ne $true -or @($verified.Status.active_jobs).Count){
        Write-Output 'Installed Studio has active work; no process was stopped.'
        exit 20
    }
    if($processes.Count -ne 1){exit 21}
    $target=[Diagnostics.Process]::GetProcessById([int]$studio.ProcessId)
    try{
        $null=$target.Handle
        Add-Type -TypeDefinition @'
using System;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Threading;
public static class VolleyUpgradeConsole {
    [DllImport("kernel32.dll", SetLastError=true)] static extern bool FreeConsole();
    [DllImport("kernel32.dll", SetLastError=true)] static extern bool AttachConsole(uint id);
    [DllImport("kernel32.dll", SetLastError=true)] static extern uint GetConsoleProcessList(uint[] ids,uint count);
    [DllImport("kernel32.dll", SetLastError=true)] static extern bool SetConsoleCtrlHandler(IntPtr callback,bool ignore);
    [DllImport("kernel32.dll", SetLastError=true)] static extern bool GenerateConsoleCtrlEvent(uint signal,uint group);
    public static bool Request(uint target) {
        uint self=(uint)Process.GetCurrentProcess().Id;
        FreeConsole();
        if(!AttachConsole(target)) return false;
        try {
            uint[] ids=new uint[32];
            uint n=GetConsoleProcessList(ids,32);
            if(n!=2 || !((ids[0]==target && ids[1]==self)||(ids[1]==target && ids[0]==self))) return false;
            if(!SetConsoleCtrlHandler(IntPtr.Zero,true)) return false;
            if(!GenerateConsoleCtrlEvent(0,0)) return false;
            Thread.Sleep(1500);
            return true;
        } finally { FreeConsole(); }
    }
}
'@
        $current=Get-CimInstance Win32_Process -Filter "ProcessId=$($studio.ProcessId)"
        if($target.HasExited -or !$current -or $current.ExecutablePath -ne $exe -or $current.CreationDate -ne $studio.CreationDate){
            if($target.HasExited -and !@(Get-InstalledProcesses).Count){exit 0}
            exit 21
        }
        $status=Invoke-RestMethod $verified.Url -TimeoutSec 3
        if($status.pid -ne $studio.ProcessId -or $status.shutdown_safe -ne $true -or !$status.PSObject.Properties['active_jobs'] -or @($status.active_jobs).Count){exit 20}
        if(@(Get-InstalledProcesses).Count -ne 1){exit 21}
        if(![VolleyUpgradeConsole]::Request([uint32]$studio.ProcessId)){exit 21}
        if(!$target.WaitForExit(30000)){exit 22}
    } finally { $target.Dispose() }
    if(@(Get-InstalledProcesses).Count){exit 21}
    exit 0
} catch {
    Write-Output $_.Exception.Message
    exit 21
}
