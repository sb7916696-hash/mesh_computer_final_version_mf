@echo off
title Mesh test: a program Mesh has never heard of
cd /d "%~dp0"
echo Run this once on an idle laptop so Mesh learns it. Then start
echo 0_make_busy.cmd, wait 10 seconds, and run this again.
crunch.exe 30 && echo PASS: finished. || echo FAIL: the program reported an error.
pause
