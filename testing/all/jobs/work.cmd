@echo off
rem A batch file stays here; the programs it starts are what move.
python script.py
if errorlevel 1 exit /b 1
echo batch finished
