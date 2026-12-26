@echo off
title Mesh test: Node
cd /d "%~dp0"
echo Start 0_make_busy.cmd first and wait 10 seconds.
node job.js && echo PASS: finished. || echo FAIL: the job reported an error.
pause
