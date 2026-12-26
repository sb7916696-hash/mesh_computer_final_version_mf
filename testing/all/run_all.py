"""Runs one job of every kind, the way a person would, and says what happened.

Started by run_all.cmd. The jobs are started from a command window; Mesh decides
by itself what moves. `run_all.py name name` runs only those.
"""
import contextlib
import json
import os
import pathlib
import py_compile
import re
import shutil
import socket
import subprocess
import sys
import threading
import time
import urllib.request
import zipfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

HERE = pathlib.Path(__file__).parent
JOBS = HERE / "jobs"
OUT = JOBS / "out"
ROOT = HERE.parent.parent
ME = socket.gethostname()
ROOM = "http://127.0.0.1:8080/api/v1/"
LOG = HERE / "results"
rar = r'"C:\Program Files\WinRAR\Rar.exe"'
git = '"C:\\Program Files\\Git\\'
perl = git + r'usr\bin\perl.exe"'
size = lambda name: (OUT / name).stat().st_size if (OUT / name).exists() else 0

# name, what it is, command, what its output must hold, a file check, seconds
LANES = [
    [
        ("python", "Python script", "python script.py", "primes 148933", None),
        ("processes", "Python, many processes", "python processes.py", "primes 283146", None),
        ("inline", "Python typed on the command line", 'python -c "from common import *; print(primes(0,1500000)); who()"', "114155", None),
        ("tests", "Python test run", "python -m unittest -v test_sums", "ran on", None),
        ("venv", "Python virtual environment", r"out\venv\Scripts\python.exe script.py", "primes 148933", None),
        ("database", "Database file (SQLite, 4 million rows)", "python database.py", "rows 4000000 sum 191999", lambda: size("shop.db") > 50e6),
        ("bigfile", "Reading a big data file", "python bigfile.py", "rows 6000000 total 299999", None),
        ("memory", "Large memory (3 GB)", "python memory.py", "GB 3.0 sum 805306368", None),
        ("maths", "Scientific maths (NumPy, SciPy)", "python maths.py", "solved True", None),
        ("learn", "Machine learning (scikit-learn)", "python learn.py", "good True", lambda: size("forest.model") > 1e6),
        ("train", "Neural network training (PyTorch)", "python train.py", "learned True", lambda: size("net.pt") > 1e6),
        ("language", "Language model training (Transformers)", "python language.py", "text [0, 1, 2, 3, 4, 5, 6, 7, 8, 9]", None),
        ("picture", "Image editing", "python picture.py", "saved (4000, 3000)", lambda: size("picture.jpg") > 1e4),
        ("sound", "Sound processing", "python sound.py", "seconds 60", lambda: size("sound.wav") > 5e6),
        ("piped", "Input piped from another program", r"type out\lines.txt | python piped.py", "lines 20000 last 19999", None),
        ("fails", "A program that reports an error", "python fails.py", "this is the error text", None),
        ("internet", "Internet access", "python internet.py", "status 200", None),
        ("files", "Many small files", "python files.py", "files 500", lambda: len(list((OUT / "many").glob("*.txt"))) == 500 and (OUT / "many/499.txt").read_text() == "249001"),
        ("service", "Using a service on this laptop", "python local_service.py", "service says hello from " + ME, None),
        ("output", "Very long output (50,000 lines)", "python long_output.py", "line 49999", None),
        ("names", "Spaces and special letters in names", 'python "names ü.py" "two words" "a&b"', "got ['two words', 'a&b']", None),
        ("api", "Web API (FastAPI)", "python -m uvicorn api:app --port 18792", "http://127.0.0.1:18792/", None),
        ("invented", "A language invented for this test (.zog)", r"out\zog.exe hello.zog", "primes 788060", lambda: size("zog.txt") == 6),
        ("bytecode", "Python bytecode (.pyc)", r"python out\script.pyc", "primes 148933", None),
        ("zipapp", "Python app in one file (.pyz)", r"python out\app.pyz", "primes 148933", None),
        ("template", "Making web pages from a template", "python template.py", "page made", lambda: size("page.html") > 5e6),
        ("xml", "XML processing", "python xmlwork.py", "items 400000", lambda: size("big.xml") > 5e6),
        ("batch", "Program started by a batch file (.bat)", "work.bat", "batch finished", None),
        ("command", "Program started by a command file (.cmd)", "work.cmd", "batch finished", None),
        ("tcl", "Tcl", git + r"mingw64\bin\tclsh.exe" + '" work.tcl', "primes 33860", None),
        ("awk", "AWK", git + r"usr\bin\gawk.exe" + '" -f work.awk', "primes 33860", None),
        ("bash", "Bash script (.sh)", git + r"usr\bin\bash.exe" + '" work.sh', "primes 6057", None),
    ],
    [
        ("node", "Node.js program", "node job.js", "primes 788060", None),
        ("threads", "Node.js, many threads", "node threads.js", "primes 1031130", None),
        ("open_server", "Python web server open to the network", "python open_server.py", "http://127.0.0.1:18794/", None),
        ("webserver", "Node.js web server", "node server.js", "http://127.0.0.1:18793/", None),
        ("mjs", "JavaScript module (.mjs)", "node job.mjs", "primes 788060", None),
        ("cjs", "JavaScript, older modules (.cjs)", "node job.cjs", "primes 788060", None),
        ("typescript", "TypeScript (.ts)", "node job.ts", "primes 788060", None),
        ("wasm", "WebAssembly (.wasm)", "node wasm.js", "left 0", None),
        ("class", "Java bytecode (.class)", r"java -cp out\classes Job", "primes 1270607", None),
        ("java", "Java source file", "java Job.java", "primes 1270607", None),
        ("jar", "Java app (.jar)", r"java -jar out\job.jar", "primes 1270607", None),
        ("c_build", "Compiling C", r"gcc -O2 big.c -o out\big_c.exe", "", lambda: size("big_c.exe") > 1e5),
        ("cpp_build", "Compiling C++", r"g++ -O2 big.cpp -o out\big_cpp.exe", "", lambda: size("big_cpp.exe") > 1e5),
        ("own_exe", "Your own .exe (C, many threads)", r"out\work.exe", "primes 2433654", None),
        ("com", "The same program named .com", r"out\work.com", "primes 2433654", None),
        ("scr", "The same program named .scr", r"out\work.scr", "primes 2433654", None),
        ("fortran", "Fortran", r"out\fortran.exe", "primes 788060", None),
        ("fortran_build", "Compiling Fortran", r"gfortran -O2 big.f90 -o out\big_f.exe", "", lambda: size("big_f.exe") > 1e5),
        ("assembly", "Assembly", r"out\asm.exe", "counted to zero", None),
        ("openmp", "C++ with OpenMP", r"out\openmp.exe", "primes 2433654", None),
        ("make", "Make (Makefile)", r"cd made & mingw32-make -j4", "made.exe", lambda: (JOBS / "made/made.exe").exists()),
        ("cmake", "CMake and Ninja", r"cd cmake & cmake -G Ninja -B build -DCMAKE_BUILD_TYPE=Release && cmake --build build", "Linking CXX", lambda: (JOBS / "cmake/build/meshcmake.exe").exists()),
        ("rust_build", "Compiling Rust", r"rustc -O big.rs -o out\big_rs.exe", "", lambda: size("big_rs.exe") > 1e5),
        ("cargo", "Rust project (Cargo)", r"cargo build --release --offline --manifest-path crate\Cargo.toml", "Finished", lambda: (JOBS / "crate/target/release/meshcrate.exe").exists()),
        ("net_build", "Building a .NET project", r"dotnet build sharp -c Release --nologo", "Build succeeded", None),
        ("net_run", ".NET app", r"dotnet out\sharp\sharp.dll", "primes 1857859", None),
        ("fsharp", "F# script (.fsx)", "dotnet fsi work.fsx", "primes 25997", None),
        ("vb", "Visual Basic (.NET)", r"dotnet out\basic\basic.dll", "primes 788060", None),
        ("typecheck", "TypeScript compiler", f'cd /d "{ROOT}\\apps\\desktop\\frontend" & node node_modules\\typescript\\bin\\tsc --noEmit', "", None),
        ("website_build", "Building a website (Vite)", f'cd /d "{ROOT}\\apps\\desktop\\frontend" & node node_modules\\vite\\bin\\vite.js build', "built in", None),
        ("video", "Video conversion (processor)", r"ffmpeg -v error -y -f lavfi -i testsrc2=size=1920x1080:duration=20 -c:v libx264 -preset slow out\cpu.mp4", "", lambda: size("cpu.mp4") > 1e6),
        ("audio", "Audio conversion", r"ffmpeg -v error -y -f lavfi -i sine=duration=9000 -b:a 192k out\tone.mp3", "", lambda: size("tone.mp3") > 1e7),
        ("archive", "Compressing files (WinRAR)", rar + r" a -idq -m5 -o+ out\data.rar out\data.csv", "", lambda: size("data.rar") > 1e6),
        ("perl", "Perl script", perl + " work.pl", "primes 33860", None),
        ("powershell", "PowerShell script", "powershell -NoProfile -ExecutionPolicy Bypass -File work.ps1", "counted True", None),
        ("window", "Program with a window", r"start /wait out\meshwindow.exe", "", lambda: (OUT / "window.txt").exists()),
    ],
]


def room(what):
    with urllib.request.urlopen(ROOM + what, timeout=10) as reply:
        return json.load(reply)


def person():
    """The environment of a command window: without the runner's own mark."""
    return {k: v for k, v in os.environ.items() if k != "MESH_GUEST"} | {"PYTHONIOENCODING": "utf-8", "PYTHONUNBUFFERED": "1"}


def prepare():
    OUT.mkdir(exist_ok=True)
    quiet = dict(cwd=JOBS, check=True, stdout=subprocess.DEVNULL)
    if not (OUT / "data.csv").exists():
        with open(OUT / "data.csv", "w") as f:
            f.writelines(f"{n},{n % 101},name{n}\n" for n in range(6_000_000))
    (OUT / "lines.txt").write_text("".join(f"{n}\n" for n in range(20000)))
    if not (OUT / "venv").exists():
        subprocess.run([sys.executable, "-m", "venv", "--without-pip", "out/venv"], **quiet)
    if not (OUT / "job.jar").exists():
        subprocess.run(["javac", "-d", "out/classes", "Job.java"], **quiet)
        subprocess.run(["jar", "cfe", "out/job.jar", "Job", "-C", "out/classes", "."], **quiet)
    if not (OUT / "work.exe").exists():
        subprocess.run(["gcc", "-O2", "work.c", "-o", "out/work.exe"], **quiet)
        subprocess.run(["gcc", "-O2", "-mwindows", "window.c", "-o", "out/meshwindow.exe"], **quiet)
    if not (OUT / "zog.exe").exists():
        for made in (["gcc", "-O2", "zog.c", "-o", "out/zog.exe"], ["gfortran", "-O2", "work.f90", "-o", "out/fortran.exe"], ["g++", "-O2", "-fopenmp", "openmp.cpp", "-static", "-o", "out/openmp.exe"],
                     ["nasm", "-f", "win64", "work.asm", "-o", "out/asm.obj"], ["gcc", "out/asm.obj", "-o", "out/asm.exe"], ["dotnet", "build", "basic", "-c", "Release", "--nologo", "-o", "out/basic"]):
            subprocess.run(made, **quiet)
        shutil.copy(OUT / "work.exe", OUT / "work.com")
        shutil.copy(OUT / "work.exe", OUT / "work.scr")
        py_compile.compile(str(JOBS / "script.py"), str(OUT / "script.pyc"))
        shutil.copy(JOBS / "common.py", OUT / "common.py")
        with zipfile.ZipFile(OUT / "app.pyz", "w") as z:
            z.write(JOBS / "script.py", "__main__.py")
            z.write(JOBS / "common.py", "common.py")
        (JOBS / "big.f90").write_text("".join(f"integer function f{n}(x)\n integer :: x, i\n f{n} = 0\n do i = 1, x\n  f{n} = ieor(f{n} + mod(i * {n}, 7), i)\n end do\nend function\n" for n in range(2500)) + "program p\n integer :: f7\n print *, f7(10)\nend program\n")
    if not (OUT / "sharp").exists():
        subprocess.run(["dotnet", "build", "sharp", "-c", "Release", "--nologo", "-o", "out/sharp"], **quiet)
    for left in ["shop.db", "forest.model", "net.pt", "picture.jpg", "sound.wav", "big_c.exe", "big_cpp.exe", "big_rs.exe", "cpu.mp4", "gpu.mp4", "gpu_run.mp4", "tone.mp3", "data.rar", "window.txt", "zog.txt", "page.html", "big.xml", "big_f.exe", "../made/one.o", "../made/two.o", "../made/made.exe"]:
        (OUT / left).unlink(missing_ok=True)
    for left in [OUT / "many", JOBS / "crate/target", JOBS / "cmake/build", JOBS / "sharp/obj", JOBS / "sharp/bin"]:
        shutil.rmtree(left, ignore_errors=True)


class Hello(BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.end_headers()
        self.wfile.write(f"hello from {ME}".encode())

    def log_message(self, *_):
        pass


def visit(url, until):
    """Ask a server until the other laptop answers, or time is up."""
    text = ""
    while time.time() < until:
        try:
            text = urllib.request.urlopen(url, timeout=5).read().decode()
            if ME not in text:
                return text
        except OSError:
            pass
        time.sleep(1)
    return text


results = []


def run(name, kind, command, holds, made, limit=int(os.environ.get("MESH_TEST_LIMIT", 300))):
    log = LOG / f"{name}.txt"
    began = time.time()
    server = holds.startswith("http")
    with open(log, "wb") as f:
        # The title is not needed; a hidden window is still a real terminal.
        process = subprocess.Popen(f'cmd.exe /d /c "{command}"', cwd=JOBS, env=person(), stdout=f, stderr=f, stdin=subprocess.DEVNULL, creationflags=subprocess.CREATE_NEW_CONSOLE, startupinfo=subprocess.STARTUPINFO(dwFlags=1, wShowWindow=0))
        page = visit(holds, began + 150) if server else ""
        try:
            if server:
                raise subprocess.TimeoutExpired(command, 0)
            code = process.wait(limit)
        except subprocess.TimeoutExpired:
            code = None if server else "timed out"
            subprocess.run(["taskkill", "/T", "/F", "/PID", str(process.pid)], capture_output=True)
    # A window's command returns when the window opens over there.
    while name == "window" and not (OUT / "window.txt").exists() and time.time() < began + 90:
        time.sleep(1)
    took = time.time() - began
    text = log.read_bytes().decode("utf-8", "replace") + page
    time.sleep(1)
    exe = re.sub(r'^cd (/d )?("[^"]*"|\w+) & |^type \S+ \| |^start /wait ', "", command)
    exe = (exe.split('"')[1] if exe.startswith('"') else exe.split()[0]).split("\\")[-1].removesuffix(".exe").lower()
    jobs = [t for t in room("tasks") if t["created_at_ms"] >= began * 1000 and str(t["name"]).lower().removesuffix(".exe") == exe]
    said = text + ((OUT / "window.txt").read_text() if name == "window" and size("window.txt") else "")
    names = [n["display_name"] for n in room("nodes") if n["display_name"].lower() != ME.lower()]
    done = [t.get("assigned_node_name") for t in jobs if t["state"] == "COMPLETED"]
    # What the job itself said comes first; tools that say nothing are looked up.
    if name in ("batch", "command"):
        exe = "python"
    where = next((n for n in names if n.lower() in said.lower()), None) or (ME if "ran on" in said else done[0] if done else ME)
    right = (page != "" if server else holds in text) and (made is None or made()) and (server or code == (3 if name == "fails" else 0))
    moved = where.lower() != ME.lower()
    # A server there must not be open to the network, or Windows asks about it.
    right = right and not (moved and " at " in page and " at 127.0.0.1" not in page)
    verdict = "PASS" if right and moved else "STAYED HERE" if right else "FAIL"
    results.append(dict(name=name, kind=kind, verdict=verdict, where=where, seconds=round(took, 1), code=code, tasks=[(t["name"], t["state"], (t.get("error") or "")[:300]) for t in jobs], tail=text[-400:]))
    print(f"{verdict:12} {name:14} {where:15} {took:5.0f} s  code {code}", flush=True)
    (LOG / "results.json").write_text(json.dumps(results, indent=1))


def ask(what, body=None, method=None):
    """This laptop's own Mesh, as its "Run on another laptop" page asks it."""
    home = HERE.home() / ".mesh"
    key = json.loads((home / "identity.json").read_text())["control_token"]
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request("http://127.0.0.1:9797" + what, data, {"Authorization": "Bearer " + key, "Content-Type": "application/json"}, method=method)
    with urllib.request.urlopen(request, timeout=60) as reply:
        return json.load(reply)


@contextlib.contextmanager
def looks_busy(seconds):
    """Jobs move when this laptop is busy. Keeping it really busy made it hot, so
    for the tests Mesh counts a little work as busy, and the setting goes back."""
    before = ask("/v1/policy")
    before = before.get("policy", before)
    ask("/v1/policy", before | {"reserve_cpu_percent": 95.0}, "PUT")
    load = subprocess.Popen([sys.executable, HERE.parent / "load.py", str(seconds), "2"], env=os.environ | {"MESH_GUEST": "1"})
    try:
        time.sleep(8)
        yield
    finally:
        subprocess.run(["taskkill", "/T", "/F", "/PID", str(load.pid)], capture_output=True)
        now = ask("/v1/policy")
        ask("/v1/policy", now.get("policy", now) | {"reserve_cpu_percent": before["reserve_cpu_percent"]}, "PUT")


def run_there(name, kind, program, args, made):
    """A program this laptop cannot run at all: sent with the Run page."""
    began, job = time.time(), {"state": "not started", "output": "", "device": None}
    try:
        job = ask("/v1/remote", {"folder": str(JOBS), "program": program, "args": args})
        while time.time() < began + 300 and str(job["state"]).lower() not in ("completed", "failed", "cancelled", "stopped", "rejected"):
            time.sleep(2)
            job = next(j for j in ask("/v1/remote") if j["id"] == job["id"])
    except (OSError, StopIteration) as error:
        job["output"] += str(error) + (error.read().decode() if hasattr(error, "read") else "")
    where = job["device"] or ME
    verdict = "PASS" if made() and where.lower() != ME.lower() else "FAIL"
    results.append(dict(name=name, kind=kind, verdict=verdict, where=where, seconds=round(time.time() - began, 1), code=job["state"], tasks=[], tail=job["output"][-400:]))
    (LOG / f"{name}.txt").write_text(job["output"], encoding="utf-8")
    print(f"{verdict:12} {name:14} {where:15} {time.time() - began:5.0f} s  {job['state']}", flush=True)
    (LOG / "results.json").write_text(json.dumps(results, indent=1))


def main():
    wanted = set(sys.argv[1:])
    LOG.mkdir(exist_ok=True)
    prepare()
    threading.Thread(target=ThreadingHTTPServer(("127.0.0.1", 18791), Hello).serve_forever, daemon=True).start()
    # A program with a window only moves when a person allowed it, once.
    ask("/v1/apps", {"name": "meshwindow.exe", "rule": "allow"})
    with looks_busy(3600):
      try:
        # A laptop with Mesh 2.12 or older takes one of these at a time.
        old = [n["display_name"] for n in room("nodes") if n["status"] == "online" and "tool:guest-many" not in n["runtimes"]]
        todo = [sum(LANES, [])] if old else LANES
        def go(lane):
            for job in lane:
                if not wanted or job[0] in wanted:
                    run(*job)
                    if old and (job[3].startswith("http") or results[-1]["code"] == "timed out"):
                        time.sleep(33)  # a stopped server has this long to send its last files
        lanes = [threading.Thread(target=go, args=[lane]) for lane in todo]
        [lane.start() for lane in lanes]
        [lane.join() for lane in lanes]
        if not wanted or "gpu_run" in wanted:
            run_there("gpu_run", "Video on the other laptop's graphics card (Run page)", "ffmpeg", "-v error -y -f lavfi -i testsrc2=size=1920x1080:duration=20 -c:v h264_nvenc out/gpu_run.mp4".split(), lambda: size("gpu_run.mp4") > 1e6)
      finally:
        ask("/v1/apps", {"name": "meshwindow.exe", "rule": "auto"})
    print("DONE", {v: sum(r["verdict"] == v for r in results) for v in ("PASS", "STAYED HERE", "FAIL")}, flush=True)


if __name__ == "__main__":
    main()
