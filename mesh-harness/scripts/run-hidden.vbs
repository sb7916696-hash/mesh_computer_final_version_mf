' Runs the command line in THEVEL_HIDDEN_CMD in a console window that is never shown.
' THE-VEL's server is started this way on Windows: every CLI agent it runs (and the programs those
' agents start) share this one hidden console, so no window ever flashes up. A server started with
' no console at all made each console program it ran open a window of its own.
Set shell = CreateObject("WScript.Shell")
shell.Run shell.Environment("PROCESS")("THEVEL_HIDDEN_CMD"), 0, False
