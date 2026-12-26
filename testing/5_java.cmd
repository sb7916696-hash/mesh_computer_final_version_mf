@echo off
title Mesh test: Java
cd /d "%~dp0"
echo Start 0_make_busy.cmd first and wait 10 seconds.
java Job.java && echo PASS: finished. || echo FAIL: the job reported an error.
pause
