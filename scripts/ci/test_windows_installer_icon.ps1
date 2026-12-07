[CmdletBinding()]
param([string]$Installer)
$ErrorActionPreference='Stop'
$ico=Join-Path $PSScriptRoot '..\windows-installer\v1.01\volleyball.ico'
$bytes=[IO.File]::ReadAllBytes($ico)
if([BitConverter]::ToUInt16($bytes,0) -ne 0 -or [BitConverter]::ToUInt16($bytes,2) -ne 1){throw 'Invalid ICO header'}
$required=@(16,24,32,48,64,128,256)
$count=[BitConverter]::ToUInt16($bytes,4)
$sizes=@(for($i=0;$i -lt $count;$i++){
    $offset=6+16*$i
    $width=if($bytes[$offset]){[int]$bytes[$offset]}else{256}
    $height=if($bytes[$offset+1]){[int]$bytes[$offset+1]}else{256}
    if($width -ne $height){throw 'Non-square icon'}
    $width
})
if(($sizes -join ',') -ne ($required -join ',')){throw "Unexpected ICO sizes: $sizes"}
if($Installer){
    Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class SetupIcon {
    public delegate bool EnumProc(IntPtr h, IntPtr type, IntPtr name, IntPtr param);
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)] public static extern IntPtr LoadLibraryEx(string name, IntPtr file, uint flags);
    [DllImport("kernel32.dll")] public static extern bool FreeLibrary(IntPtr h);
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode)] public static extern bool EnumResourceNames(IntPtr h, IntPtr type, EnumProc cb, IntPtr param);
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindResource(IntPtr h, IntPtr name, IntPtr type);
    [DllImport("kernel32.dll")] public static extern uint SizeofResource(IntPtr h, IntPtr res);
    [DllImport("kernel32.dll")] public static extern IntPtr LoadResource(IntPtr h, IntPtr res);
    [DllImport("kernel32.dll")] public static extern IntPtr LockResource(IntPtr h);
    public static bool Matches(string path, byte[] ico) {
        IntPtr h=LoadLibraryEx(path,IntPtr.Zero,2);
        if(h==IntPtr.Zero) throw new Exception("Cannot read installer resources");
        try {
            bool match=false;
            EnumResourceNames(h,(IntPtr)14,delegate(IntPtr module,IntPtr type,IntPtr name,IntPtr p) {
                var res=FindResource(module,name,type);
                var group=new byte[SizeofResource(module,res)];
                Marshal.Copy(LockResource(LoadResource(module,res)),group,0,group.Length);
                int count=BitConverter.ToUInt16(ico,4);
                if(group.Length != 6+14*count || BitConverter.ToUInt16(group,4)!=count) return true;
                for(int i=0;i<count;i++){
                    int g=6+14*i, f=6+16*i;
                    for(int j=0;j<12;j++) if(group[g+j]!=ico[f+j]) return true;
                    var item=FindResource(module,(IntPtr)BitConverter.ToUInt16(group,g+12),(IntPtr)3);
                    int size=BitConverter.ToInt32(ico,f+8), offset=BitConverter.ToInt32(ico,f+12);
                    if(item==IntPtr.Zero || SizeofResource(module,item)!=size) return true;
                    var data=new byte[size];
                    Marshal.Copy(LockResource(LoadResource(module,item)),data,0,size);
                    for(int j=0;j<size;j++) if(data[j]!=ico[offset+j]) return true;
                }
                match=true; return false;
            },IntPtr.Zero);
            return match;
        } finally { FreeLibrary(h); }
    }
}
"@
    if(![SetupIcon]::Matches((Resolve-Path -LiteralPath $Installer).Path,$bytes)){throw 'Installer icon resources do not match source ICO'}
}
Write-Output "PASS: icon sizes $sizes; installer resources checked when supplied"
