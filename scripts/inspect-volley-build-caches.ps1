param(
    [string]$RepositoryRoot = (Split-Path -Parent $PSScriptRoot),
    [string]$Workspace = (Join-Path $env:LOCALAPPDATA 'SentinelX\workspace'),
    [switch]$Deep
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path -LiteralPath $RepositoryRoot).Path
$worktrees = @(& git -C $root worktree list --porcelain)
if ($LASTEXITCODE -ne 0) { throw 'git worktree list failed' }
$paths = @($worktrees | Where-Object { $_ -like 'worktree *' } | ForEach-Object { $_.Substring(9) })
$candidates = @($paths | ForEach-Object { Join-Path $_ 'rust\target'; Join-Path $_ 'target' })
if ($env:CARGO_TARGET_DIR) { $candidates += [IO.Path]::GetFullPath($env:CARGO_TARGET_DIR) }
if (Test-Path -LiteralPath $Workspace -PathType Container) {
    $dirs = Get-ChildItem -LiteralPath $Workspace -Directory -Force
    $candidates += @($dirs | Where-Object { -not ($_.Attributes -band [IO.FileAttributes]::ReparsePoint) } | ForEach-Object { $_.FullName; Join-Path $_.FullName 'rust\target'; Join-Path $_.FullName 'target' })
}
$liveRoot = if ($env:VOLLEY_STUDIO_DEPLOY_ROOT) { $env:VOLLEY_STUDIO_DEPLOY_ROOT } else { Join-Path $Workspace 'volley-native-deploy' }
$liveRoot = [IO.Path]::GetFullPath($liveRoot).TrimEnd('\') + '\'
$results = @(foreach ($path in ($candidates | Sort-Object -Unique)) {
    if (-not (Test-Path -LiteralPath $path -PathType Container)) { continue }
    $item = Get-Item -LiteralPath $path -Force
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { continue }
    $full = $item.FullName.TrimEnd('\') + '\'
    if ($full.StartsWith($liveRoot,[StringComparison]::OrdinalIgnoreCase)) { continue }
    if (-not (Test-Path -LiteralPath (Join-Path $item.FullName '.rustc_info.json') -PathType Leaf)) { continue }
    $newest = $item.LastWriteTimeUtc
    $bytes = 0L
    $complete = $false
    if ($Deep) {
        $complete = $true
        $pending = New-Object 'System.Collections.Generic.Stack[string]'
        $pending.Push($item.FullName)
        while ($pending.Count -gt 0) {
            $dir = $pending.Pop()
            try { $entries = @(Get-ChildItem -LiteralPath $dir -Force -ErrorAction Stop) }
            catch { $complete = $false; continue }
            foreach ($entry in $entries) {
                if ($entry.Attributes -band [IO.FileAttributes]::ReparsePoint) { $complete = $false; continue }
                if ($entry.LastWriteTimeUtc -gt $newest) { $newest = $entry.LastWriteTimeUtc }
                if ($entry.PSIsContainer) { $pending.Push($entry.FullName) } else { $bytes += $entry.Length }
            }
        }
    }
    [pscustomobject]@{
        Path = $item.FullName
        Bytes = if ($complete) { $bytes } else { $null }
        NewestUtc = if ($complete) { $newest } else { $null }
        AgeHours = if ($complete) { [Math]::Round(([DateTime]::UtcNow - $newest).TotalHours,1) } else { $null }
        ScanComplete = $complete
    }
})
[pscustomobject]@{
    RegisteredWorktrees = $paths.Count
    PrunableWorktrees = @($worktrees | Where-Object { $_ -like 'prunable *' }).Count
    ConfirmedCargoCaches = $results.Count
    DeepScan = $Deep.IsPresent
    Caches = $results
} | ConvertTo-Json -Depth 4
