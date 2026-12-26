@echo off
title Mesh test: when something goes wrong
cd /d "%~dp0"
rem Marked so that Mesh leaves the test runner itself on this laptop.
set MESH_GUEST=1
if not exist results mkdir results
python -u trouble.py %* > results\trouble-run.txt 2>&1
