"""Share one Python job between all the laptops in the room.

No change to a program that already uses a pool:

    python mesh.py my_script.py

or in your own code:

    import mesh

    with mesh.Pool() as pool:
        results = pool.map(work, items)

    @mesh.remote
    def work(x): ...
    results = mesh.get([work.remote(x) for x in items])

    mesh.run(["ffmpeg -i a.avi a.mp4", "ffmpeg -i b.avi b.mp4"])

Each laptop takes the next piece when it has a core free, so a fast one does
more. If a laptop leaves, its unfinished pieces are done by the others. With
nobody else in the room everything runs here. Nothing is installed on the other
laptops: they use this laptop's Python, packages and files. Files written by a
piece arrive here when the pool is closed.
"""

import atexit
import collections
import concurrent.futures as cf
import functools
import itertools
import json
import multiprocessing
import multiprocessing.pool
import multiprocessing.spawn
import os
import pathlib
import pickle
import re
import secrets
import shlex
import socket
import subprocess
import sys
import threading
import time
import traceback
import types
import urllib.request
from multiprocessing.connection import Client, Listener

try:
    import cloudpickle
except ImportError:
    cloudpickle = None

__all__ = ["Executor", "Pool", "remote", "get", "run", "laptops"]

# Kept, because `python mesh.py script.py` puts this module's own in their place.
_LocalPool = cf.ProcessPoolExecutor
_MOST = 60  # Windows cannot wait for more processes than this at once
_SILENT_S = 45  # a laptop that says nothing for this long has gone


# --- talking to Mesh on this laptop ------------------------------------------


def _ask(path, body=None, timeout=20):
    home = pathlib.Path(os.environ.get("MESH_HOME") or pathlib.Path.home() / ".mesh")
    token = json.loads((home / "identity.json").read_text("utf-8"))["control_token"]
    request = urllib.request.Request(
        os.environ.get("MESH_AGENT", "http://127.0.0.1:9797") + path,
        data=None if body is None else json.dumps(body).encode(),
        headers={"Authorization": "Bearer " + token, "Content-Type": "application/json"},
    )
    # A proxy set for the internet must not be asked about this laptop.
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with opener.open(request, timeout=timeout) as reply:
        text = reply.read()
    return json.loads(text) if text else None


def laptops():
    """The other laptops that can take part right now."""
    if os.environ.get("MESH_GUEST"):
        return []  # this is already a moved program; do not spread it again
    try:
        return _ask("/v1/room")
    except (OSError, ValueError, KeyError):
        return []


def _pack(value):
    """Functions go by name, so they find what a setup function left for them.
    Lambdas and inner functions have none, and need the `cloudpickle` package."""
    try:
        return pickle.dumps(value)
    except Exception:
        if cloudpickle is None:
            raise
        return cloudpickle.dumps(value)


# --- running one piece --------------------------------------------------------

_drives = []  # (letter there, folder here), only on another laptop


def _translate(value, pairs):
    """Every path in `value`, as this laptop reaches it."""
    if isinstance(value, str):
        for start, target in pairs:
            if value[: len(start)].lower() == start.lower() or (
                start.endswith(":\\") and value[: len(start)].lower() == start.lower().replace("\\", "/")
            ):
                return target + value[len(start) :]
        return value
    if isinstance(value, pathlib.PurePath):
        return type(value)(_translate(str(value), pairs))
    if type(value) in (list, tuple, set, frozenset):
        return type(value)(_translate(v, pairs) for v in value)
    if type(value) is dict:
        return {k: _translate(v, pairs) for k, v in value.items()}
    return value


def _start(main_path, drives, first):
    """Runs once in every process that does pieces."""
    global _drives
    _drives = drives
    if main_path:
        # What multiprocessing does itself: the functions of the main script
        # must exist here under the same name.
        multiprocessing.spawn._fixup_main_from_path(main_path)
    if first:
        function, args = pickle.loads(first)
        function(*_translate(args, _drives))


def _do(piece):
    """Returns whether it worked, and the pickled result or error."""
    try:
        function, args, kwargs = pickle.loads(piece)
        value = function(*_translate(args, _drives), **_translate(kwargs, _drives))
        back = [(there, here) for here, there in _drives]
        return True, _pack(_translate(value, back))
    except BaseException as error:
        if isinstance(error, (KeyboardInterrupt, SystemExit)):
            error = RuntimeError(f"the piece stopped with {error!r}")
        error.add_note(traceback.format_exc()) if hasattr(error, "add_note") else None
        try:
            return False, _pack(error)
        except Exception:
            return False, pickle.dumps(RuntimeError(traceback.format_exc()))


def _many(function, items):
    return [function(*item) for item in items]


# --- the other laptop's side --------------------------------------------------


def _worker(port, main_path, most):
    here = os.environ.get("MESH_DRIVES", "").split(";")
    there = os.environ.get("MESH_LETTERS", "").split()
    drives = [(letter + ":\\", at) for letter, at in zip(there, here) if at.lower() != letter.lower() + ":\\"]
    sys.path[1:1] = [p for p in os.environ.get("MESH_PATH", "").split(";") if p]
    count = min(max(1, (os.cpu_count() or 2) - 1), most, _MOST)

    listener = Listener(("127.0.0.1", port), authkey=bytes.fromhex(os.environ.pop("MESH_KEY")))
    alone = threading.Timer(180, os._exit, [4])  # nobody ever called
    alone.daemon = True
    alone.start()
    line = listener.accept()
    alone.cancel()

    sending = threading.Lock()

    def say(*words):
        with sending:
            try:
                line.send(words)
            except OSError:
                os._exit(5)  # the owner has gone, and so has the reason to work

    def beat():
        while True:
            time.sleep(5)
            say("beat")

    first = line.recv()
    pool = _LocalPool(count, initializer=_start, initargs=(main_path, drives, first))
    try:
        # Imports the script and its packages before saying it is ready.
        pool.submit(int).result()
    except Exception as error:
        say("cannot", repr(error))
        return
    say("ready", count)
    threading.Thread(target=beat, daemon=True).start()

    def finished(number, future):
        try:
            say("done", number, *future.result())
        except Exception as error:  # a process died; not the piece's own error
            say("cannot", repr(error))

    while True:
        try:
            word = line.recv()
        except (EOFError, OSError):
            os._exit(5)
        if word[0] == "stop":
            break
        try:
            pool.submit(_do, word[2]).add_done_callback(functools.partial(finished, word[1]))
        except Exception as error:
            say("cannot", repr(error))
            break
    pool.shutdown()
    say("bye")


# --- this laptop's side -------------------------------------------------------


class _Here:
    """The processes on this laptop."""

    def __init__(self, room, count, main_path, first):
        self.room, self.name, self.count, self.window = room, "this laptop", count, count
        self.pieces = {}
        self.first = first
        self._open()

    def _open(self):
        # The library starts them itself and imports the script itself.
        self.pool = _LocalPool(self.count, initializer=_start, initargs=(None, [], self.first))

    def give(self, number, piece):
        try:
            future = self.pool.submit(_do, piece)
        except cf.BrokenExecutor:  # an earlier piece crashed its process
            self._open()
            future = self.pool.submit(_do, piece)

        def finished(future):
            try:
                answer = future.result()
            except BaseException as error:
                answer = (False, pickle.dumps(RuntimeError(f"a process on this laptop stopped: {error!r}")))
            self.room._finished(self, number, answer)

        future.add_done_callback(finished)

    def stop(self):
        self.pool.shutdown(wait=True)


class _There:
    """The processes on another laptop, once they have started."""

    def __init__(self, room, laptop, most, main_path, first):
        self.room, self.name, self.count, self.window = room, laptop["name"], 0, 0
        self.pieces, self.line, self.job = {}, None, None
        self.sending, self.stopped = threading.Lock(), threading.Event()
        self.thread = threading.Thread(target=self._live, args=(laptop, most, main_path, first), daemon=True)
        self.thread.start()

    def _live(self, laptop, most, main_path, first):
        try:
            self._work(laptop, most, main_path, first)
        except Exception as error:
            if not self.stopped.is_set():
                print(f"mesh: {self.name} stopped helping: {error}", file=sys.stderr)
        finally:
            self.room._left(self)

    def _work(self, laptop, most, main_path, first):
        with socket.socket() as free:
            free.bind(("127.0.0.1", 0))
            port = free.getsockname()[1]
        key = secrets.token_bytes(32)
        letters = [c for c in "ABCDEFGHIJKLMNOPQRSTUVWXYZ" if os.path.exists(c + ":\\")]
        self.job = _ask(
            "/v1/remote",
            {
                "folder": os.getcwd(),
                "program": sys.executable,
                "args": [os.path.abspath(__file__), "--worker", str(port), main_path or "", str(most)],
                "node": laptop["id"],
                "env": {
                    "MESH_KEY": key.hex(),
                    "MESH_LETTERS": " ".join(letters),
                    "MESH_DRIVES": ";".join(c + ":\\" for c in letters),
                    "MESH_PATH": ";".join(p for p in sys.path if p),
                    "PYTHONIOENCODING": "utf-8",
                },
            },
            timeout=60,
        )["id"]
        self.line = self._call(port, key)
        self.line.send(first)
        while self.line.poll(_SILENT_S):
            word = self.line.recv()
            if word[0] == "ready":
                self.count = word[1]
                # Some waiting there already, so no core idles for the network.
                self.window = word[1] + max(1, word[1] // 2)
                self.room._pump()
            elif word[0] == "done":
                self.room._finished(self, word[1], word[2:])
            elif word[0] == "cannot":
                raise RuntimeError(word[1])
            elif word[0] == "bye":
                return
        raise TimeoutError("it went silent")

    def _call(self, port, key):
        """The first time, Python itself has to cross the network."""
        end = time.monotonic() + 170
        while not self.stopped.is_set():
            try:
                return Client(("127.0.0.1", port), authkey=key)
            except (OSError, EOFError) as error:
                if time.monotonic() > end or self._state() not in ("starting", "pending", "assigned", "running"):
                    raise RuntimeError("it could not start this Python") from error
                time.sleep(0.5)
        raise RuntimeError("no longer needed")

    def _state(self):
        job = next((j for j in _ask("/v1/remote") if j["id"] == self.job), None)
        return job["state"] if job else "gone"

    def give(self, number, piece):
        with self.sending:
            self.line.send(("do", number, piece))

    def stop(self):
        self.stopped.set()
        try:
            if self.line and self.count:
                self.give_up_nicely()
            elif self.job:
                _ask(f"/v1/remote/{self.job}/stop", {})
        except (OSError, ValueError):
            pass
        self.thread.join(10)

    def give_up_nicely(self):
        with self.sending:
            self.line.send(("stop",))
        # Its files are on their way until the job itself is over.
        end = time.monotonic() + 300
        while time.monotonic() < end and self._state() in ("running", "finishing"):
            time.sleep(0.3)
        job = next((j for j in _ask("/v1/remote") if j["id"] == self.job), {})
        if job.get("output", "").strip():
            print(job["output"].rstrip())


class _Piece:
    __slots__ = ("data", "future", "tries")

    def __init__(self, data, future):
        self.data, self.future, self.tries = data, future, 0


class Executor(cf.Executor):
    """A `concurrent.futures` executor that covers the whole room.

    `max_workers` is the most processes to use on each laptop.
    """

    def __init__(self, max_workers=None, mp_context=None, initializer=None, initargs=(), **_ignored):
        most = min(max_workers or _MOST, _MOST)
        first = _pack((initializer, tuple(initargs))) if initializer else None
        main = sys.modules["__main__"]
        main_path = getattr(main, "__file__", None)
        main_path = os.path.abspath(main_path) if main_path else None
        self._lock = threading.RLock()
        self._idle = threading.Condition(self._lock)
        self._waiting, self._numbers = collections.deque(), itertools.count()
        self._closed = False
        # One core is left for the person using this laptop.
        cores = max(1, (os.cpu_count() or 2) - 1)
        self._sites = [_Here(self, min(most, cores), main_path, first)]
        others = laptops()
        self.cores = self._sites[0].count + sum(min(most, max(1, o["cores"] - 1)) for o in others)
        self.done_by = collections.Counter()
        with self._lock:
            self._sites += [_There(self, o, most, main_path, first) for o in others]
        atexit.register(self.shutdown)

    def submit(self, function, /, *args, **kwargs):
        future = cf.Future()
        piece = _Piece(_pack((function, args, kwargs)), future)
        with self._lock:
            if self._closed:
                raise RuntimeError("cannot schedule new futures after shutdown")
            self._waiting.append(piece)
        self._pump()
        return future

    def _pump(self):
        """Hand out pieces, always to the laptop with the most room left."""
        with self._lock:
            while self._waiting:
                site = min(self._sites, key=lambda s: len(s.pieces) / s.window if s.window else 9, default=None)
                if site is None or not site.window or len(site.pieces) >= site.window:
                    return
                piece = self._waiting.popleft()
                if piece.tries == 0 and not piece.future.set_running_or_notify_cancel():
                    self._idle.notify_all()
                    continue
                piece.tries += 1
                number = next(self._numbers)
                site.pieces[number] = piece
                try:
                    site.give(number, piece.data)
                except Exception:  # its line broke; its own thread will notice
                    site.window = 0
                    if site.pieces.pop(number, None):
                        self._waiting.appendleft(piece)

    def _finished(self, site, number, answer):
        with self._lock:
            piece = site.pieces.pop(number, None)
            if piece:
                self.done_by[site.name] += 1
        if piece:
            worked, value = answer
            try:
                value = pickle.loads(value)
            except Exception as error:
                worked, value = False, error
            piece.future.set_result(value) if worked else piece.future.set_exception(value)
        self._pump()
        with self._lock:
            self._idle.notify_all()

    def _left(self, site):
        """Whatever a laptop had not finished is done by the others."""
        with self._lock:
            site.window = 0
            if site in self._sites:
                self._sites.remove(site)
            self._waiting.extendleft(reversed(list(site.pieces.values())))
            site.pieces.clear()
        self._pump()

    def shutdown(self, wait=True, *, cancel_futures=False):
        if not wait:
            threading.Thread(target=self.shutdown, kwargs={"cancel_futures": cancel_futures}).start()
            return
        with self._lock:
            if self._closed:
                return
            self._closed = True
            if cancel_futures:
                while self._waiting:
                    self._waiting.pop().future.cancel()
            while self._waiting or any(s.pieces for s in self._sites):
                self._idle.wait(1)
            sites = list(self._sites)
        atexit.unregister(self.shutdown)
        for site in reversed(sites):
            site.stop()

    def __exit__(self, kind, *_):
        self.shutdown(cancel_futures=kind is not None)
        return False


class _Later:
    """What `apply_async` and the other `_async` calls return."""

    def __init__(self, futures, join, callback=None, error_callback=None):
        self._futures, self._join = futures, join
        if callback or error_callback:
            threading.Thread(target=self._tell, args=(callback, error_callback), daemon=True).start()

    def _tell(self, callback, error_callback):
        try:
            value = self.get()
        except Exception as error:
            if error_callback:
                error_callback(error)
        else:
            if callback:
                callback(value)

    def get(self, timeout=None):
        end = None if timeout is None else time.monotonic() + timeout
        try:
            parts = [f.result(None if end is None else max(0, end - time.monotonic())) for f in self._futures]
        except cf.TimeoutError as error:
            if all(f.done() for f in self._futures):
                raise
            raise multiprocessing.TimeoutError() from error
        return self._join(parts)

    def wait(self, timeout=None):
        cf.wait(self._futures, timeout)

    def ready(self):
        return all(f.done() for f in self._futures)

    def successful(self):
        if not self.ready():
            raise ValueError("not finished yet")
        return all(f.exception() is None for f in self._futures)


class Pool:
    """`multiprocessing.Pool`, over the whole room."""

    def __init__(self, processes=None, initializer=None, initargs=(), maxtasksperchild=None, context=None):
        self._room = Executor(processes, initializer=initializer, initargs=initargs)

    def _split(self, function, items, size):
        items = list(items)
        if not size:
            # Small enough that a fast laptop can take more than a slow one.
            size = max(1, len(items) // (4 * self._room.cores))
        return [self._room.submit(_many, function, items[i : i + size]) for i in range(0, len(items), size)]

    @staticmethod
    def _flat(parts):
        return [value for part in parts for value in part]

    def map_async(self, function, iterable, chunksize=None, callback=None, error_callback=None):
        return self.starmap_async(function, ((item,) for item in iterable), chunksize, callback, error_callback)

    def starmap_async(self, function, iterable, chunksize=None, callback=None, error_callback=None):
        return _Later(self._split(function, iterable, chunksize), self._flat, callback, error_callback)

    def map(self, function, iterable, chunksize=None):
        return self.map_async(function, iterable, chunksize).get()

    def starmap(self, function, iterable, chunksize=None):
        return self.starmap_async(function, iterable, chunksize).get()

    def imap(self, function, iterable, chunksize=1):
        futures = self._split(function, ((item,) for item in iterable), chunksize)
        return (value for future in futures for value in future.result())

    def imap_unordered(self, function, iterable, chunksize=1):
        futures = self._split(function, ((item,) for item in iterable), chunksize)
        return (value for future in cf.as_completed(futures) for value in future.result())

    def apply_async(self, function, args=(), kwds=None, callback=None, error_callback=None):
        future = self._room.submit(function, *args, **(kwds or {}))
        return _Later([future], lambda parts: parts[0], callback, error_callback)

    def apply(self, function, args=(), kwds=None):
        return self.apply_async(function, args, kwds).get()

    def close(self):
        pass

    def join(self):
        self._room.shutdown()

    def terminate(self):
        self._room.shutdown(cancel_futures=True)

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.terminate()


# --- one call at a time, as in Ray --------------------------------------------

_shared = None


def _everyone():
    global _shared
    if _shared is None or _shared._closed:
        _shared = Executor()
    return _shared


class remote:
    """Marks a function so that `f.remote(x)` runs it somewhere in the room."""

    def __init__(self, function):
        functools.update_wrapper(self, function)
        self._function = function

    def __call__(self, *args, **kwargs):
        return self._function(*args, **kwargs)

    def remote(self, *args, **kwargs):
        # By name: the name now means this object, not the plain function.
        return _everyone().submit(_named, self.__module__, self.__qualname__, args, kwargs)


def _named(module, name, args, kwargs):
    target = sys.modules.get(module) or __import__(module, fromlist=["_"])
    for part in name.split("."):
        target = getattr(target, part)
    return target(*args, **kwargs)


def get(work):
    """The result of `f.remote(x)`, or of a list of them."""
    if isinstance(work, cf.Future):
        return work.result()
    return [w.result() for w in work]


def _command(command):
    done = subprocess.run(command, capture_output=True, text=True, errors="replace", stdin=subprocess.DEVNULL)
    return types.SimpleNamespace(
        command=command, returncode=done.returncode, stdout=done.stdout, stderr=done.stderr, laptop=socket.gethostname()
    )


def run(commands, each=None):
    """Run many commands, any programs, over the room. Results in order.

    `each` is how many at a time per laptop; one that uses every core itself,
    such as FFmpeg, wants 1.
    """
    split = [[w.strip('"') for w in shlex.split(c, posix=False)] if isinstance(c, str) else list(c) for c in commands]
    with Executor(each) as room:
        return list(room.map(_command, split))


# --- python mesh.py script.py -------------------------------------------------


def _run_script(path, args):
    """Run a script as usual, but with the standard pools covering the room."""
    path = os.path.abspath(path)
    cf.ProcessPoolExecutor = cf.process.ProcessPoolExecutor = Executor
    multiprocessing.Pool = multiprocessing.pool.Pool = Pool
    main = types.ModuleType("__main__")
    main.__file__, main.__spec__ = path, None
    sys.modules["__main__"] = main
    sys.argv = [path, *args]
    sys.path[0] = os.path.dirname(path)
    sys.path.append(os.path.dirname(os.path.abspath(__file__)))
    with open(path, "rb") as file:
        exec(compile(file.read(), path, "exec"), main.__dict__)


if __name__ == "__main__":
    import mesh  # under its own name, so pieces can find it

    if len(sys.argv) == 5 and sys.argv[1] == "--worker":
        mesh._worker(int(sys.argv[2]), sys.argv[3], int(sys.argv[4]))
    elif len(sys.argv) > 1 and os.path.isfile(sys.argv[1]):
        mesh._run_script(sys.argv[1], sys.argv[2:])
    else:
        print(__doc__)
