@echo off
setlocal
cd /d "%~dp0"
if exist "%~dp0Start-VolleyballStudio.ps1" (
  powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0Start-VolleyballStudio.ps1"
  exit /b
 )
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0setup-runtime.ps1"
if errorlevel 1 exit /b 1
set "VOLLEY_REPOSITORY_ROOT=%~dp0"
set "VOLLEY_DEV_UI_ROOT="
set "ORT_DYLIB_PATH=%~dp0runtime\ort\onnxruntime.dll"
set "VOLLEY_OPENVINO_C_LIB=%~dp0runtime\openvino\openvino_c.dll"
set "PATH=%~dp0;%~dp0runtime\ort;%~dp0runtime\cuda;%~dp0runtime\openvino;%~dp0runtime\ffmpeg;%SystemRoot%\System32;%SystemRoot%"
if not defined VOLLEY_RUST_BIND set "VOLLEY_RUST_BIND=127.0.0.1:8875"
set "VOLLEY_RUST_DATA_ROOT=%~dp0.volleyball-studio\data"
set "TEMP=%~dp0.volleyball-studio\tmp"
set "TMP=%TEMP%"
if not exist "%TEMP%" mkdir "%TEMP%"
set "CUDA_CACHE_PATH=%~dp0.volleyball-studio\cuda-cache"
echo Volleyball Studio at http://%VOLLEY_RUST_BIND%/studio
"%~dp0volley-app.exe"
exit /b %errorlevel%
