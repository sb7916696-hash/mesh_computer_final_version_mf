@echo off
title Mesh test 2: Python, and the step after it
cd /d "%~dp0"
echo Start 0_make_busy.cmd first and wait 10 seconds.
python job.py && echo PASS: the next step ran after the job. || echo FAIL: the job reported an error.
pause
