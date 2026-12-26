# Every kind of task, tested between the two laptops

26 December 2026. Started on Laptop A, one at a time. The full round ran with 2.13.0 on both laptops; faults found in it were fixed in 2.13.1. The seconds are from an earlier round. Version 1.0.0 contains the same programs as 2.13.1; the numbers up to 2.13.1 were test builds.

**66 of 69 run on Laptop B with a correct result. 3 stay here on purpose, also correct.**

Tcl stayed here in the full round and has run on Laptop B in every try since.

## Checked again with 2.13.1 installed on both laptops

| Check | Result |
|---|---|
| Website build, many small files, Python, Node.js, web server, own .exe, Tcl | All 7 ran on Laptop B, correct |
| Heavy video started on Laptop B, normal settings | Ran on Laptop A, video sent back |

## Trouble on the way

Tested before the last build, with Laptop B on 2.13.0.

| What happened | Result |
|---|---|
| Two jobs at once | Both ran on Laptop B |
| Job stopped by hand | Stopped on both laptops |
| Wi-Fi lost for 25 s | Carried on, no output lost |
| Wi-Fi lost for 100 s | Finished on the laptop it was started on |
| Mesh closed on the other laptop during a job | Finished on the laptop it was started on |

## Every kind

| Kind of task | Seconds |
|---|---|
| Python script | 15 |
| Python, many processes | 9 |
| Python typed on the command line | 8 |
| Python test run | 11 |
| Python virtual environment | 15 |
| Database file (SQLite, 4 million rows) | 16 |
| Reading a big data file | 17 |
| Large memory (3 GB) | 18 |
| Scientific maths (NumPy, SciPy) | 21 |
| Machine learning (scikit-learn) | 92 |
| Neural network training (PyTorch) | 121 |
| Language model training (Transformers) | 82 |
| Image editing | 28 |
| Sound processing | 34 |
| Input piped from another program | 77 |
| A program that reports an error | 54 |
| Internet access | 15 |
| Many small files | 23 |
| Very long output (50,000 lines) | 8 |
| Spaces and special letters in names | 9 |
| Web API (FastAPI) | 11 |
| A language invented for this test (.zog) | 5 |
| Python bytecode (.pyc) | 9 |
| Python app in one file (.pyz) | 10 |
| Making web pages from a template | 11 |
| XML processing | 9 |
| Program started by a batch file (.bat) | 10 |
| Program started by a command file (.cmd) | 9 |
| Tcl | 7 |
| AWK | 4 |
| Node.js program | 11 |
| Node.js, many threads | 8 |
| Node.js web server | 7 |
| JavaScript module (.mjs) | 7 |
| JavaScript, older modules (.cjs) | 6 |
| TypeScript (.ts) | 6 |
| WebAssembly (.wasm) | 14 |
| Java bytecode (.class) | 14 |
| Java source file | 5 |
| Java app (.jar) | 3 |
| Compiling C | 33 |
| Compiling C++ | 39 |
| Your own .exe (C, many threads) | 7 |
| The same program named .com | 8 |
| The same program named .scr | 8 |
| Fortran | 6 |
| Compiling Fortran | 19 |
| Assembly | 8 |
| C++ with OpenMP | 4 |
| Make (Makefile) | 22 |
| CMake and Ninja | 102 |
| Compiling Rust | 48 |
| Rust project (Cargo) | 139 |
| Building a .NET project | 29 |
| .NET app | 5 |
| F# script (.fsx) | 12 |
| Visual Basic (.NET) | 11 |
| TypeScript compiler | 13 |
| Building a website (Vite) | 20 |
| Video conversion (processor) | 23 |
| Audio conversion | 46 |
| Compressing files (WinRAR) | 23 |
| Perl script | 4 |
| Program with a window | 15 |
| Video on the other laptop's graphics card (Run page) | 6 |
| Python web server open to the network | 6 |

## Stayed on this laptop

| Kind of task | Why |
|---|---|
| Using a service on this laptop | It uses a service on this laptop |
| Bash script (.sh) | A command shell; the programs it starts do move |
| PowerShell script | A command shell; the programs it starts do move |
