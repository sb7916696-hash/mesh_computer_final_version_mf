@echo off
title Mesh - helping another laptop
cd /d "%~dp0"
echo This lets your laptop run programs for another laptop. Nothing is installed.
echo Close this window to stop.
echo.
powershell -NoProfile -Command "if ((Get-CimInstance Win32_OptionalFeature -Filter \"Name='Client-ProjFS'\").InstallState -eq 1) { exit 0 } else { exit 1 }"
if errorlevel 1 (
  echo Windows will ask to switch on "Projected File System". Please click Yes.
  powershell -NoProfile -Command "Start-Process powershell -Verb RunAs -Wait -WindowStyle Hidden -ArgumentList '-NoProfile -Command Enable-WindowsOptionalFeature -Online -FeatureName Client-ProjFS -NoRestart'"
)
set "host="
set /p host=Address of the laptop that created the room (example 192.168.1.5): 
echo Connecting to %host% ...
if not exist "%LOCALAPPDATA%\MeshPortable" mkdir "%LOCALAPPDATA%\MeshPortable"
copy /y agent.json "%LOCALAPPDATA%\MeshPortable\agent.json" >nul
mesh-agent.exe --data-dir "%LOCALAPPDATA%\MeshPortable" --control-port 19900 --name "%COMPUTERNAME%" --coordinator http://%host%:8080 --allow-on-battery
echo.
echo Stopped.
pause
