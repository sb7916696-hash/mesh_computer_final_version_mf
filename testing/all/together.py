"""Two things that need a person at the other laptop.

    video   a video job started there runs on this laptop
    quit    Mesh is closed there while a job from here runs on it
"""
import subprocess, sys, time

import run_all as r
import trouble as t

FLAG = r.OUT / "together.flag"
CODE = ("import time, socket, os; from common import *\nfor n in range(1800):\n    time.sleep(1); print('step', n, flush=True)\n"
        "    if os.path.exists('out/together.flag'): break\nprint('primes', primes(0, 1500000)); who()")
LIST = ["powershell", "-NoProfile", "-Command",
        "Get-CimInstance Win32_Process -Filter \"Name='ffmpeg.exe'\" | ForEach-Object { \"$($_.ProcessId)|$($_.ExecutablePath)|$($_.ParentProcessId)\" }"]


def note(text):
    print(time.strftime("%H:%M:%S"), text, flush=True)


r.OUT.mkdir(exist_ok=True)
FLAG.unlink(missing_ok=True)
t.until(t.helper, 60)
with r.looks_busy(120):
    p, began = t.start("quit", CODE)
    moved = t.until(lambda: "step 3" in t.said("quit"), 60)
    mine = next((x for x in r.room("tasks") if x["created_at_ms"] >= began * 1000 and x["state"] == "RUNNING"), None)
if not mine:
    note("the job did not move, nothing tested")
    subprocess.run(["taskkill", "/T", "/F", "/PID", str(p.pid)], capture_output=True)
    sys.exit(1)
note(f"ready: the job runs on {mine['assigned_node_name']}")
video, left = {}, None
end = time.time() + 3000
while time.time() < end:
    now = {}
    for line in subprocess.run(LIST, capture_output=True, text=True).stdout.splitlines():
        if line.count("|") == 2:
            now[line.split("|")[0]] = line.split("|")[1]
    for pid, path in now.items():
        if pid not in video:
            video[pid] = time.time()
            note(f"video job began here, pid {pid}, {path}")
    for pid in [v for v, at in video.items() if at and v not in now]:
        note(f"video job ended after {time.time() - video[pid]:.0f} s")
        video[pid] = None
    if left is None and not t.helper():
        left = time.time()
        note("the other laptop left the room")
    if left:
        state = next(x for x in r.room("tasks") if x["task_id"] == mine["task_id"])
        if state["state"] != "RUNNING":
            note(f"the job was given back after {time.time() - left:.0f} s: {state['state']}, {state['error']}")
            break
        if time.time() - left > 150:
            note("the job was NOT given back in 150 s")
            break
    time.sleep(2)
FLAG.write_text("stop")
good, what = t.ended("quit", p, began, 90)
note(f"{'PASS' if good else 'FAIL'}  quit    {what}")
FLAG.unlink(missing_ok=True)
note("DONE")
