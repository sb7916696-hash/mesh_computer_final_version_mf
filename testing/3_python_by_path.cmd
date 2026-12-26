@echo off
title Mesh test 3: Python started by its full path
cd /d "%~dp0"
echo Start 0_make_busy.cmd first and wait 10 seconds.
"%LOCALAPPDATA%\Python\pythoncore-3.14-64\python.exe" job.py && echo PASS: finished. || echo FAIL: the job reported an error.
pause
