@echo off
title Mesh test 1: GPU
cd /d "%~dp0"
echo This laptop has no NVIDIA card, so this only works on the other one.
if exist gpu.mp4 del gpu.mp4
ffmpeg -v error -y -f lavfi -i testsrc2=size=1920x1080:duration=20 -c:v h264_nvenc gpu.mp4 && echo PASS: the GPU video was made. || echo FAIL: see the message above.
pause
