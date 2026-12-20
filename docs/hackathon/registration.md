# QNH 2027, Phase 1: text to copy into the form

Team: Tech Revivers

## Project title / problem you are solving

Mesh-Compute: let a busy laptop borrow the idle laptop next to it

## Select your domain

I have not seen the options in the dropdown. Pick the closest one.

1. First choice: Cloud Computing (or Edge / Distributed Computing)
2. Second choice: Open Innovation (or Software / Developer Tools)

## Idea summary

<!--SUMMARY-->
Students and small teams often work on laptops that struggle with a render, a local AI model or a heavy script, while another laptop on the same table sits idle. Cloud machines can help, but they cost money, need internet and ask you to upload your files.

Mesh-Compute turns nearby laptops on one network into a shared room. A desktop app watches your laptop. When it goes over the limits you set, supported work is started on another laptop in the room, the result comes back to you, and you get a notification. You do not submit tasks by hand, and you choose for each app whether it may move: Automatic, Allow moving or Never move.

How it works: the laptops join one room over the local network. An agent on each laptop reports how busy it is. When a supported job is too heavy, the agent picks a helper, sends the command and its input files, runs the job there and brings the output files back. Large AI models that do not fit on one laptop can be split layer by layer across two using llama.cpp RPC.

Where we are: on two real laptops we have tested automatic offload of Python and Node scripts with notifications (11 of 12 task types passed) and an LLM split across both. Next is moving from a fixed list of programs towards any task, by choosing a method when a program starts: move it, open it remotely, split it, serve it, or leave it where it is.
<!--/SUMMARY-->

## Brief solution explanation

A Windows desktop app and agent that joins nearby laptops into one room, notices when your laptop is over its limits, runs supported jobs on a freer laptop and returns the results. It works on your own network, with no cloud account and no uploading to outside servers.

## Current progress

Tested earlier on two real laptops:
- Automatic offload of Python and Node scripts, with notifications. 11 of 12 task types passed.
- An LLM split across two laptops (layer split with llama.cpp RPC).

Tested so far on one laptop with a second test device:
- Automatic offload with the result file returned.
- Per-app choice: Automatic, Allow moving or Never move.
- A local OpenAI and Ollama compatible address (127.0.0.1:11500) answering with a local model file.
- Model split run through the app.

Designed for, not yet verified across two laptops in the current build:
- Blender command-line renders, FFmpeg conversion, Java, Go, Ruby, R, Deno and Bun scripts, 7-Zip, Pandoc and LibreOffice conversion.

Early prototype:
- Game streaming from a host laptop to several players. Games must run windowed, and phone controls are not reliable in some games.
- An Android app that works as a player and companion.

Not built yet:
- Moving apps that have windows, hosting websites or APIs, and moving a program that is already running (which Windows does not allow).
