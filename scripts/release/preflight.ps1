function Get-ReleaseEngine {
    $ErrorActionPreference='Continue'
    $engine=docker info --format '{{.OSType}}' 2>$null
    if($LASTEXITCODE -eq 0){return $engine}
}

function Assert-ReleaseEnvironment {
    Write-Host 'Для сборки и проверки DEB и Snap требуется Docker Desktop в режиме Linux-контейнеров.'
    if(!(Get-Command docker -ErrorAction SilentlyContinue)){throw 'Не найден Docker Desktop.'}
    $engine=Get-ReleaseEngine
    if(!$engine){
        Write-Host 'Docker Desktop не запущен или недоступен. Запускаю и жду готовности до 180 секунд.'
        docker desktop start --timeout 180
        if($LASTEXITCODE -ne 0){throw 'Не удалось запустить Docker Desktop.'}
        $engine=Get-ReleaseEngine
    }
    if($engine -ne 'linux'){throw 'Требуется работающий Docker Desktop в режиме Linux-контейнеров.'}
    Write-Host 'Docker Desktop готов. Проверяю доступность NVIDIA для тестов CUDA.'
    if(!(Get-Command nvidia-smi -ErrorAction SilentlyContinue)){throw 'Не найдена утилита NVIDIA nvidia-smi.'}
    $gpu=nvidia-smi --query-gpu=uuid --format=csv,noheader
    if($LASTEXITCODE -ne 0 -or !($gpu -match '^GPU-')){
        throw 'Нет доступной видеокарты NVIDIA. Проверьте питание и режим дискретной графики.'
    }
}

function Assert-ReleaseChanges([string]$Notes) {
    $parts=$Notes.Trim() -csplit '(?m)^## Compatibility\s*$'
    if($parts.Count -ne 2 -or !$parts[1].Trim()){throw 'Expected one nonempty ## Compatibility section.'}
    if($parts[0] -cnotmatch "^## What's new\r?\n" -or $parts[0] -notmatch '(?m)^- [^\s]'){
        throw "Expected a list of functional changes under ## What's new."
    }
    if($parts[0] -match '(?im)^\s*(?:[-*]\s+)?(?:commit\s+)?[0-9a-f]{7,40}\b|^## (?!What''s new)|^\s*[-*]\s+(?:fix|feat|chore|docs|test|refactor|build|ci)(?:\([^)]*\))?!?:'){
        throw 'Use feature summaries instead of a commit log.'
    }
}

function Get-ReleaseChanges([string]$Root,[string]$Tag,[string]$Path) {
    $relative="docs/en/releases/$Tag.md"
    if(!$Path){$Path=Join-Path $Root $relative}
    $text=[IO.File]::ReadAllText([IO.Path]::GetFullPath($Path)).Trim()
    if($text -cmatch '^Reviewed develop: ([0-9a-f]{40})\r?\n'){
        $sha=$Matches[1]
        $text=$text.Substring($Matches[0].Length).Trim()
    }else{
        if([IO.Path]::GetFullPath($Path) -ne (Join-Path $Root $relative)){throw 'External notes require Reviewed develop: <SHA>.'}
        $sha=git -C $Root log -1 --format=%H -- $relative
        if($LASTEXITCODE -ne 0 -or !$sha){throw 'Commit the reviewed changes file with the release candidate.'}
        git -C $Root diff --quiet $sha -- $relative
        if($LASTEXITCODE -ne 0){throw 'Release changes differ from the committed file.'}
    }
    Assert-ReleaseChanges $text
    return "Reviewed develop: $sha"+[Environment]::NewLine+[Environment]::NewLine+$text
}
