@echo off
title Mesh test: typing into a moved program
cd /d "%~dp0"
echo Start 0_make_busy.cmd first and wait 10 seconds.
python ask.py && echo PASS: the program got what you typed. || echo FAIL: the program did not get it.
pause
