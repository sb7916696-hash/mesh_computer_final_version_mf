# This is a separate copy of the harness

A copy of `C:\REA-ClaudeCode\harness-studio` made for use with other projects. It has the full source (packages, scripts, tests, docs),
without these, which the original keeps: `node_modules`, build output (`dist`), the `.git` history, local state (`.harness`, checkpoints,
demo project), and the VCI BRAIN model work (`vci_brain`, Kaggle files).

## First run (once)

```bash
npm install
npm run build
npm start          # opens http://localhost:4747
```

Needs Node 22 or newer.

## If you run the original and this copy on the same computer

They would share two things unless you separate them:

- **The port.** Both default to 4747. Start this copy on another port: `HARNESS_PORT=4848 npm start` (PowerShell: `$env:HARNESS_PORT=4848; npm start`).
- **The data folder** (sessions, settings, logs, saved keys): both use `%USERPROFILE%\.harness\data`. For a copy with its own data:
  `HARNESS_DATA_DIR=C:\path\to\copy-data` (PowerShell: `$env:HARNESS_DATA_DIR='C:\path\to\copy-data'`).
  Saved provider keys go to the Windows credential store under the same service name, so keys entered in one are visible to the other.

## What is not in the copy

Nothing from the original's `.harness` folder (its local settings and uploads) was copied, so project settings start fresh.
To start it hidden with no console window, double-click `start-thevel.vbs`.
