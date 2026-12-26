"""Keeps the processor busy at low priority, then stops by itself."""
import ctypes
import multiprocessing
import os
import sys
import time

BELOW_NORMAL = 0x4000


class Throttling(ctypes.Structure):
    _fields_ = [("version", ctypes.c_uint32), ("control", ctypes.c_uint32), ("state", ctypes.c_uint32)]


def spin(seconds):
    me = ctypes.c_void_p(-1)
    ctypes.windll.kernel32.SetPriorityClass(me, BELOW_NORMAL)
    # Windows otherwise slows background work, and the laptop never looks busy.
    full_speed = Throttling(1, 1, 0)
    ctypes.windll.kernel32.SetProcessInformation(me, 4, ctypes.byref(full_speed), ctypes.sizeof(full_speed))
    end = time.time() + seconds
    while time.time() < end:
        sum(i * i for i in range(20000))


if __name__ == "__main__":
    workers = [
        multiprocessing.Process(target=spin, args=(float(sys.argv[1]),))
        for _ in range(int(sys.argv[2]) if len(sys.argv) > 2 else os.cpu_count() or 4)
    ]
    for worker in workers:
        worker.start()
    for worker in workers:
        worker.join()
