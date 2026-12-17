@echo off
setlocal
set SCRIPT_DIR=%~dp0
if exist "%SCRIPT_DIR%mesh-daemon.exe" (
    set DAEMON=%SCRIPT_DIR%mesh-daemon.exe
) else if exist "%SCRIPT_DIR%target\release\mesh-daemon.exe" (
    set DAEMON=%SCRIPT_DIR%target\release\mesh-daemon.exe
) else (
    echo Could not find mesh-daemon.exe
    pause
    exit /b 1
)
echo Starting Mesh-Compute Server (Headless - No GUI)...
echo Phones can join with the 6-digit pairing code printed below, submit tasks, and play streamed games.
"%DAEMON%" --coordinator
pause
