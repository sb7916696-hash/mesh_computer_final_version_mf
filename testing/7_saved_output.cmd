@echo off
title Mesh test: output saved to a file
cd /d "%~dp0"
echo Start 0_make_busy.cmd first and wait 10 seconds.
if exist result.txt del result.txt
python job.py > result.txt
echo The file says:
type result.txt
findstr /c:"This job ran on" result.txt >nul && echo PASS: the output reached the file. || echo FAIL: the file is missing the output.
pause
