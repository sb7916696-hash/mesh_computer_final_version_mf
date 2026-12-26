"""python test_mesh.py. The other laptop is played by a process on this one."""
import os
import pathlib
import subprocess
import sys
import time
import unittest

import mesh

PLAYED = {}


def fake_ask(path, body=None, timeout=20):
    if path == "/v1/remote" and body:
        assert body["program"] == sys.executable and body["node"] == "other"
        env = {**os.environ, **body["env"], "PLAYED_BY": "other"}
        # As the runner does: the owner's C: is a folder here. The same one, so files exist.
        env["MESH_DRIVES"] = ";".join("\\\\?\\" + d for d in env["MESH_DRIVES"].split(";"))
        job = f"job{len(PLAYED)}"
        PLAYED[job] = subprocess.Popen([body["program"], *body["args"]], cwd=body["folder"], env=env)
        return {"id": job}
    if path == "/v1/remote":
        return [{"id": j, "state": "running" if p.poll() is None else "completed"} for j, p in PLAYED.items()]
    job = path.split("/")[3]
    kill(PLAYED[job])


def kill(process):
    # As Mesh does: the program and everything it started.
    subprocess.run(["taskkill", "/F", "/T", "/PID", str(process.pid)], capture_output=True)


def who(x):
    time.sleep(0.05)
    return x * x, os.environ.get("PLAYED_BY", "here")


def read(path):
    time.sleep(0.05)
    return pathlib.Path(path).read_text(), os.environ.get("PLAYED_BY", "here"), path


def broken(x):
    raise ValueError(f"bad {x}")


BASE = 0


def set_base(value):
    global BASE
    BASE = value


def with_base(x):
    time.sleep(0.02)
    return BASE + x


@mesh.remote
def cube(x):
    return x**3


class Sharing(unittest.TestCase):
    def setUp(self):
        mesh._ask, mesh.laptops = fake_ask, lambda: [{"id": "other", "name": "Other", "cores": 5}]

    def ready(self, room):
        end = time.time() + 60
        while not (len(room._sites) > 1 and room._sites[1].window):
            self.assertLess(time.time(), end, "the other laptop never became ready")
            time.sleep(0.05)

    def test_both_do_some_and_order_is_kept(self):
        with mesh.Pool(3) as pool:
            self.ready(pool._room)
            answers = pool.map(who, range(200))
        self.assertEqual([a for a, _ in answers], [x * x for x in range(200)])
        self.assertEqual({w for _, w in answers}, {"here", "other"})
        self.assertTrue(all(p.poll() is not None for p in PLAYED.values()), "left running")

    def test_a_laptop_that_leaves_loses_nothing(self):
        with mesh.Executor(3) as room:
            self.ready(room)
            work = [room.submit(who, x) for x in range(200)]
            time.sleep(0.5)
            kill(list(PLAYED.values())[-1])
            self.assertEqual([w.result(60)[0] for w in work], [x * x for x in range(200)])
            self.assertEqual(len(room._sites), 1)

    def test_paths_lead_to_the_same_file_and_come_back_unchanged(self):
        me = os.path.abspath(__file__)
        with mesh.Executor(2) as room:
            self.ready(room)
            answers = list(room.map(read, [me] * 40))
        self.assertEqual({(len(t), p) for t, _, p in answers}, {(len(pathlib.Path(me).read_text()), me)})
        self.assertIn("other", {w for _, w, _ in answers})

    def test_errors_and_setup_functions(self):
        with mesh.Pool(2, initializer=set_base, initargs=(100,)) as pool:
            self.ready(pool._room)
            self.assertEqual(pool.map(with_base, range(60)), [100 + x for x in range(60)])
            with self.assertRaisesRegex(ValueError, "bad 7"):
                pool.apply(broken, (7,))
            self.assertEqual(list(pool.imap(with_base, [1, 2])), [101, 102])
            if mesh.cloudpickle:
                self.assertEqual(pool.map(lambda x: x + 1, [1, 2]), [2, 3])
            self.assertEqual(pool.starmap(pow, [(2, 3), (3, 2)]), [8, 9])

    def test_calls_and_commands(self):
        self.assertEqual(mesh.get([cube.remote(x) for x in range(5)]), [0, 1, 8, 27, 64])
        mesh._shared.shutdown()
        done = mesh.run([[sys.executable, "-c", f"print({n})"] for n in range(4)], each=1)
        self.assertEqual([d.stdout.strip() for d in done], ["0", "1", "2", "3"])

    def test_alone(self):
        mesh.laptops = lambda: []
        with mesh.Pool(2) as pool:
            self.assertEqual(pool.map(with_base, range(5)), list(range(5)))


if __name__ == "__main__":
    unittest.main()
