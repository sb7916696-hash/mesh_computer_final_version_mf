' Starts THE-VEL in the background with no console window, and opens it in the browser.
' Double-click this file. The server's log is in %USERPROFILE%\.harness\data\logs\server.log.
Set shell = CreateObject("WScript.Shell")
here = CreateObject("Scripting.FileSystemObject").GetParentFolderName(WScript.ScriptFullName)
shell.CurrentDirectory = here
' 0 = hidden window; False = don't wait.
shell.Run "node """ & here & "\scripts\start.mjs"" --background", 0, False
