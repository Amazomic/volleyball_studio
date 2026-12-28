@echo off
setlocal DisableDelayedExpansion
set "PSModulePath=%SystemRoot%\System32\WindowsPowerShell\v1.0\Modules;%ProgramFiles%\WindowsPowerShell\Modules"
set "ROOT=%~dp0"
if exist "%~dp0.studio\deploy\scripts\start-volley-rust-dev.ps1" set "ROOT=%~dp0.studio\deploy\"
rem Studio uses localhost port 8875 and never replaces other services.
if "%~1"=="" goto open
if /I "%~1"=="/deploy" goto deploy
if /I "%~1"=="/daemon" goto daemon
if /I "%~1"=="/restart" goto restart
if /I "%~1"=="/build" goto build
if /I "%~1"=="/stop" goto stop
if /I "%~1"=="/status" goto status
if /I "%~1"=="/doctor" goto doctor
if /I "%~1"=="/check" goto check
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%ROOT%scripts\start-volley-rust-dev.ps1" %*
exit /b %ERRORLEVEL%
:open
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%ROOT%scripts\open-volley-studio.ps1"
set "RESULT=%ERRORLEVEL%"
if not "%RESULT%"=="0" pause
exit /b %RESULT%
:deploy
if "%~2"=="" goto localdeploy
powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "%~dp0scripts\open-volley-studio.ps1" -Action Deploy -DeploymentRoot "%~2"
exit /b %ERRORLEVEL%
:localdeploy
powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "%ROOT%scripts\open-volley-studio.ps1" -Action Deploy
exit /b %ERRORLEVEL%
:daemon
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%ROOT%scripts\start-volley-rust-dev.ps1" -Action Detach
exit /b %ERRORLEVEL%
:build
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%ROOT%scripts\start-volley-rust-dev.ps1" -Action Build
exit /b %ERRORLEVEL%
:restart
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%ROOT%scripts\open-volley-studio.ps1" -Action Restart
exit /b %ERRORLEVEL%
:stop
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%ROOT%scripts\start-volley-rust-dev.ps1" -Action Stop
exit /b %ERRORLEVEL%
:status
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%ROOT%scripts\start-volley-rust-dev.ps1" -Action Status
exit /b %ERRORLEVEL%
:doctor
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%ROOT%scripts\start-volley-rust-dev.ps1" -Action Doctor
exit /b %ERRORLEVEL%
:check
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%ROOT%scripts\start-volley-rust-dev.ps1" -Action Check
exit /b %ERRORLEVEL%
