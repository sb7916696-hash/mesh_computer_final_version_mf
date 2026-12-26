@echo off
title Mesh test: every kind of task
cd /d "%~dp0"
rem Marked so that Mesh leaves the test runner itself on this laptop.
set MESH_GUEST=1
if not exist results mkdir results
python -u run_all.py %* > results\summary.txt 2>&1
