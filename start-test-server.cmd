@echo off
rem Mesh-Compute test server: no installer needed. Other devices open the printed
rem address in a browser. Keep this window open; it shows the server log.
setlocal
set "HERE=%~dp0"
set "MESH_WEB_DIR=%HERE%apps\desktop\frontend\dist"
set "MESH_DATA_DIR=%HERE%target\test-server"
if not exist "%MESH_DATA_DIR%" mkdir "%MESH_DATA_DIR%"
cd /d "%MESH_DATA_DIR%"
echo.
echo  Open on this laptop:    http://localhost:8081
for /f "tokens=2 delims=:" %%a in ('ipconfig ^| findstr /c:"IPv4"') do for %%b in (%%a) do echo  Open on other devices: http://%%b:8081
echo  The 6-digit join code is printed below as "pairing code".
echo.
"%HERE%target\release\mesh-daemon.exe" --coordinator --port 8081 --grpc-port 18051 --db "%MESH_DATA_DIR%\mesh.db" --display-name TestServer
pause
