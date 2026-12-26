"""What happens to a job when something goes wrong on the way.

    trouble.cmd            all of them
    trouble.cmd stop       only that one

lost    this laptop's Wi-Fi goes off in the middle of a job, for 25 seconds
away    the same for 100 seconds, as if the other laptop had crashed
before  Wi-Fi is already off when the job starts
stop    the person stops the job half way; the next job must still work
two     two jobs at the same time
"""
import json, os, re, subprocess, sys, time, urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import run_all as r

SLOW = "import time, socket; from common import *\nfor n in range(40): time.sleep(1); print('step', n, flush=True)\nprint('primes', primes(0, 1500000)); who()"
results = []


def netsh(*args):
    return subprocess.run(["netsh", "wlan", *args], capture_output=True, text=True, errors="replace").stdout


def wifi():
    text = netsh("show", "interfaces")
    found = re.search(r"^\s*Profile\s*:\s*(.+?)\s*$", text, re.M)
    return found and found[1]


def back(profile):
    """On again, however long Windows needs."""
    for _ in range(20):
        if wifi():
            return True
        netsh("connect", f"name={profile}")
        time.sleep(4)
    return bool(wifi())


def start(name, code=SLOW):
    log = open(r.LOG / f"trouble-{name}.txt", "wb")
    script = r.OUT / f"trouble_{name}.py"
    script.write_text("import sys; sys.path.insert(0, r'..')\n" + code, encoding="utf-8")
    began = time.time()
    p = subprocess.Popen(f"cmd.exe /d /c python out\\{script.name}", cwd=r.JOBS, env=r.person(), stdout=log, stderr=log, stdin=subprocess.DEVNULL,
                         creationflags=subprocess.CREATE_NEW_CONSOLE, startupinfo=subprocess.STARTUPINFO(dwFlags=subprocess.STARTF_USESHOWWINDOW, wShowWindow=0))
    return p, began


def said(name):
    return (r.LOG / f"trouble-{name}.txt").read_text(encoding="utf-8", errors="replace")


def helper():
    return next((n for n in r.room("nodes") if n["display_name"].lower() != r.ME.lower() and n["status"] == "online"), None)


def until(what, seconds):
    end = time.time() + seconds
    while time.time() < end:
        try:
            if what():
                return True
        except OSError:
            pass
        time.sleep(1)
    return False


def result(name, good, note):
    line = f"{'PASS' if good else 'FAIL':6}{name:8}{note}"
    print(line, flush=True)
    results.append(line)
    (r.LOG / "trouble.txt").write_text("\n".join(results) + "\n", encoding="utf-8")


def ended(name, p, began, limit=240):
    try:
        code = p.wait(limit)
    except subprocess.TimeoutExpired:
        subprocess.run(["taskkill", "/T", "/F", "/PID", str(p.pid)], capture_output=True)
        code = "timed out"
    text = said(name)
    where = re.findall(r"ran on (\S+)", text)
    good = code == 0 and "primes 114155" in text and len(where) == 1
    return good, f"code {code}, {time.time() - began:.0f} s, ran on {where}, steps printed {text.count('step ')}"


def away():
    lost("away", 100)


def lost(test="lost", seconds=25):
    profile = wifi()
    p, began = start(test)
    until(lambda: "step 8" in said(test), 60)
    names = [t.get("assigned_node_name") for t in r.room("tasks") if t["created_at_ms"] >= began * 1000 and t["state"] == "RUNNING"]
    moved = any(n and n.lower() != r.ME.lower() for n in names)
    if not moved:
        subprocess.run(["taskkill", "/T", "/F", "/PID", str(p.pid)], capture_output=True)
        return result(test, False, f"the job never moved ({names}), so nothing was tested")
    try:
        netsh("disconnect")
        time.sleep(seconds)
    finally:
        again = back(profile)
    good, note = ended(test, p, began)
    result(test, good and moved and again, f"{note}; was on {names}; Wi-Fi back: {again}")


def before():
    profile = wifi()
    try:
        netsh("disconnect")
        time.sleep(4)
        p, began = start("before", "from common import *\nprint('primes', primes(0, 1500000)); who()")
        good, note = ended("before", p, began, 60)
    finally:
        again = back(profile)
    result("before", good and again, f"{note}; Wi-Fi back: {again}")


def stop():
    p, began = start("stop")
    until(lambda: "step 8" in said("stop"), 60)
    names = [t.get("assigned_node_name") for t in r.room("tasks") if t["created_at_ms"] >= began * 1000]
    subprocess.run(["taskkill", "/T", "/F", "/PID", str(p.pid)], capture_output=True)
    asked = time.time()
    gone = until(lambda: all(t["state"] in ("COMPLETED", "CANCELLED", "FAILED") for t in r.room("tasks") if t["created_at_ms"] >= began * 1000), 60)
    took = time.time() - asked
    time.sleep(35)
    q, second = start("next", "from common import *\nprint('primes', primes(0, 1500000)); who()")
    good, note = ended("next", q, second, 90)
    result("stop", gone and good, f"was on {names}, ended there after {took:.0f} s: {gone}; next job: {note}")


def two():
    jobs = {n: start(n) for n in ("first", "second")}
    notes = {n: ended(n, *j) for n, j in jobs.items()}
    result("two", all(g for g, _ in notes.values()), "; ".join(f"{n}: {note}" for n, (_, note) in notes.items()))


if __name__ == "__main__":
    r.OUT.mkdir(exist_ok=True)
    with r.looks_busy(1800):
        for name in sys.argv[1:] or ["two", "stop", "before", "lost", "away"]:
            until(helper, 60)
            try:
                globals()[name]()
            except Exception as error:
                result(name, False, repr(error))
    results.append("DONE")
    (r.LOG / "trouble.txt").write_text("\n".join(results) + "\n", encoding="utf-8")
