@echo off
title Mesh test: a web server on the other laptop
cd /d "%~dp0"
echo Start 0_make_busy.cmd first and wait 10 seconds.
echo When it says "Serving", open http://127.0.0.1:8765 in a browser on this laptop.
echo Close this window to stop the server.
python website.py
pause
