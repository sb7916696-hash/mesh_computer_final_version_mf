@echo off
title Mesh test: one job split across the laptops
cd /d "%~dp0"
echo No load needed. Both laptops should be named below.
set "SHARER=%ProgramFiles%\Mesh-Compute\python\mesh.py"
if not exist "%SHARER%" set "SHARER=..\python\mesh.py"
python "%SHARER%" 8_share_one_job.py
pause
