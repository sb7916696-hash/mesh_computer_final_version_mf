# Test on two real laptops (22–23 Dec 2026, installed build 2.10.0)

Owner: Laptop A (made busy with a test load). Helper: Laptop B. Every program was started normally.
The load was heavy for most runs; some started while the laptop was only partly busy.

## Moved to the other laptop and returned correct results
| Task | Note |
|---|---|
| Python, Node, Java | Moved on start |
| FFmpeg video encode | Moved; video came back. Stayed when the laptop was not busy enough at its start |
| Own .exe (given an argument) | Moved after being learned (earlier run) |
| Windowed test app ("Allow moving") | Moved and shown; see error 1 |

## Stayed
| Task | Why |
|---|---|
| PowerShell script, batch file, cargo, rustc | Mesh never moves these programs (by design) |
| javac, make, npm, zip, .NET | Short, first run, or npm runs from Program Files |
| llama (second run) | Should have moved. Cause not found |

## Errors
1. **Another app's screen was shown** in the moved app's window on the owner. Likely cause: Windows reuses process
   numbers, so an unrelated app counted as part of the moved one. A minimised window could also send the whole
   monitor. Both fixed in 2.10.1; **not yet tested on two laptops**.
2. **A C++ compile failed**: Mesh moved the inner step `cc1plus` out from under `g++`; no `big.exe` returned.
   Fixed in 2.10.1; not yet tested.
3. A small program seemed never to be learned. **That was a mistake in the test**: it was learned all along.
   2.10.2 lowered the learning threshold anyway; this is harmless.
4. `batch` first failed with "'job.bat' is not recognized": a mistake in the test command, not in Mesh.
5. **A moved program ends here at once with exit code 1**, and its output arrives later. A script that chains
   commands (`compile && run`) therefore breaks. Not fixed.
6. Closing the window on the owner did not close the app on the helper (cancelled from the task list instead).

## Second round (23 Dec, both laptops on 2.10.2)
**Moved and correct:** Python, Node, Java, FFmpeg, own .exe started from a command prompt, windowed test app
(its own window shown). **Moved, ran correctly on the helper's RTX 4050:** llama.
**Stayed:** make, javac, PowerShell, batch, rustc, cargo, npm, zip, .NET, g++.

7. **Helper's Python scripts failed on the owner** ("No module named psutil/pynvml"): moved without their virtual
   environment. The scripts had been stopped on the helper. Fixed in 2.10.3; not tested.
8. **llama was marked failed** because NVIDIA shader cache files could not be sent back. Fixed in 2.10.4; not tested.
9. **A job waits for ever** ("no device has the capacity") when the only other laptop is busy. The original
   program is already stopped. Not fixed.
10. **Each laptop moves its own programs to the other**, including a helper's AI tool scripts. Not changed.
11. Error 1 (screen leak): the covering-window case has not been re-tried.
