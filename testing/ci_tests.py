"""Runs every group of Rust tests by itself with a time limit, and names what
fails or gets stuck in a form GitHub shows on its page.

    python testing/ci_tests.py [cargo arguments, such as --workspace]
"""
import json, os, re, subprocess, sys, tempfile, time

LIMIT = 420  # seconds for one group


def report(title, text):
    text = text.replace("%", "%25").replace("\r", "").replace("\n", "%0A")
    print(f"::error title={title}::{text}", flush=True)


def groups(arguments):
    build = subprocess.run(["cargo", "test", "--no-run", "--message-format=json", *arguments], stdout=subprocess.PIPE)
    if build.returncode:
        found = [m["message"]["rendered"] for m in map(json.loads, build.stdout.splitlines())
                 if m.get("reason") == "compiler-message" and m["message"]["level"] == "error"]
        report("The tests do not build", "\n".join(found)[:3500])
        sys.exit(1)
    for message in map(json.loads, build.stdout.splitlines()):
        if message.get("executable") and message["profile"]["test"]:
            yield message["target"]["name"], message["executable"], os.path.dirname(message["manifest_path"])


def run(name, program, folder):
    began = time.time()
    with tempfile.TemporaryFile() as out:
        job = subprocess.Popen([program], cwd=folder, stdin=subprocess.DEVNULL, stdout=out, stderr=subprocess.STDOUT,
                               env={**os.environ, "CARGO_MANIFEST_DIR": folder})
        try:
            code = job.wait(LIMIT)
        except subprocess.TimeoutExpired:
            code = None
            subprocess.run(["taskkill", "/T", "/F", "/PID", str(job.pid)], capture_output=True)
            job.wait()
        out.seek(0)
        text = out.read().decode("utf-8", "replace")
    result = re.search(r"test result: .*", text)
    print(f"{'ok' if code == 0 else 'STUCK' if code is None else 'FAILED':7}{time.time() - began:5.0f} s  {name}: "
          f"{result[0] if result else 'no result'}", flush=True)
    if code is None:
        ended = set(re.findall(r"^test (\S+) \.\.\. ", text, re.M))
        slow = [t for t in re.findall(r"^test (\S+) has been running", text, re.M) if t not in ended]
        report(f"{name} got stuck", "\n".join(slow) or text[-1500:])
    elif code:
        found = re.findall(r"^---- .*(?:\n(?!----|failures:).*){0,8}", text, re.M)
        report(f"{name} failed", "\n".join(found)[:3500] or text[-1500:])
    return code == 0


if __name__ == "__main__":
    results = [run(*group) for group in list(groups(sys.argv[1:] or ["--workspace"]))]
    print(f"{sum(results)} of {len(results)} groups passed")
    sys.exit(not results or not all(results))
