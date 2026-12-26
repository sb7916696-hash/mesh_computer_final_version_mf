@echo off
title Mesh test: keep this laptop busy for 3 minutes
cd /d "%~dp0"
rem Marked so that Mesh leaves the load itself on this laptop.
set MESH_GUEST=1
echo Keeping this laptop busy for 3 minutes. Start test 1 or 2 now.
python load.py 180
echo Finished.
pause
