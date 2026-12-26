# LAN worker verification (Windows coordinator → Android browser worker)

Status: **measured on real hardware**, 2026-11-18, build `mesh-desktop.exe`
06:50:41 (17,918,976 bytes). Nothing below is simulated; the numbers are the
ones the daemon recorded.

## Topology

| Role | Device | Node id | Reported capabilities |
|---|---|---|---|
| Coordinator (admin) | Windows laptop, Intel Core 5 210H | `node-de154bae0f5b4cb9aa2859f1658bdc60` | 12 logical cores, 16.8 GB RAM, 66.8 GB free, `runtimes: ["native"]` |
| Worker | Poco phone, Chrome 157 on Android | `node-64a3ff0ebf8d4032af2b07d99d6aa94f` | 8 threads, 4 GB `navigator.deviceMemory`, `runtimes: ["web"]` |

Network mode `MULTIPLE`, room `vel`, coordinator LAN address
`http://10.198.218.34:8080`. The worker joined from `http://10.198.218.34:8080/worker`
with the 6-digit pairing code.

Chrome on Android reports its UA as `Linux; Android …`, and `navigator.platform`
as `Linux armv81`; that is why the node shows `os_name: "Linux"` and
`architecture: "Linux armv81"` rather than `Android`. The page does detect
Android from the user agent, but the value sent is the platform string.

## What ran

A real inbox job — no manual submission:

```json
{
  "name": "browser-prime-scan",
  "workload_type": "web",
  "priority": "high",
  "payload": {
    "js": "…count the primes below 300000 and sum them, then return the result…"
  }
}
```

Dropped into `%APPDATA%\com.meshcompute.app\inbox\browser-check.job`. The
watcher picked it up, submitted it, and the planner deliberately left it pending
(`plan_reason: "waiting for a browser worker on this network"`) because the
scheduler only places native work.

| Moment | Time |
|---|---|
| Job accepted from the inbox | `1794965442702` |
| Claimed by the phone (`state: RUNNING`, `attempts: 1`) | `1794965443838` (+1.1 s) |
| Completed on the phone | `1794965444399` (+0.56 s) |
| Execution time reported by the browser | **272 ms** |

Result the phone returned:

```json
{ "scanned": 300000, "primes": 25997, "checksum": 3709507114,
  "ua": "Mozilla/5.0 (X11; Linux x86_64) … Chrome/157.0.0.0 Safari/537.36" }
```

Independent check (sieve of Eratosthenes in CPython on the laptop): `count 25997`,
`sum 3709507114`. Identical, so the phone genuinely performed the arithmetic —
the laptop never ran that code.

## Events emitted (the worker's banners)

`GET /api/v1/events?since=0` returned, in order:

1. `node.joined` — "Browser worker joined the network" (`Linux - 8 cores, web runtimes`)
2. `job.accepted` — "Queued browser-check from the inbox"
3. `task.queued` — "browser-prime-scan queued" (`waiting for a browser worker…`)
4. `task.running` — "browser-prime-scan started on Browser worker"
5. `task.completed` — "browser-prime-scan completed on Browser worker" (`output returned in 272 ms`)

Each appears once; the feed is keyed by `seq`, and workers persist their cursor
in `localStorage` so a refresh does not replay banners they already saw.

## Task identity across restarts

`tasks` previously kept `name`, `attempts` and the assignment only in memory, so
after every restart the UI showed e.g. "llm task / no device / 0 attempts".
The schema now carries `name`, `assigned_node_id`, `assigned_node_name` and
`attempts`, and `AppState::open` upgrades an existing database in place
(`ALTER TABLE tasks ADD COLUMN …`, duplicate-column errors treated as already
applied). `attempts` counts worker starts — it is incremented in `claim_next`,
never at scheduling time.

Rows written by older builds still load: the name falls back to
`"<workload> task"`, the assignment stays empty, and `attempts` is inferred as 1
when `started_at_ms` is set.

## Honest limitations

- **A browser worker can only execute `web`/`js` work.** Native commands,
  Python, `spark-submit`, `ray job submit`, `hadoop jar`, containers and LLM
  inference all need a native worker. On the phone that means an Android agent
  (or Termux), not this page.
- **A coordinator restart forgets every device.** The node registry is
  in-memory; only the local node and cluster ids persist. A browser worker must
  re-enter a fresh pairing code. The page now detects this
  (`heartbeat` returns `ok:false` for an unknown node id) and returns to the
  join screen with an explanation instead of looking connected and idle.
- **The pairing code is short and the session endpoint is unauthenticated.**
  `GET /api/v1/cluster/session` hands the current code back to any caller that
  can reach the port, and the code is 6 digits with 5 attempts. The threat model
  lists "rogue node joins cluster" with 6-digit pairing as the mitigation. That
  is acceptable on a trusted home LAN; nothing here is meant to face the
  internet.
- **No mid-task progress from the phone.** `payload.js` runs synchronously
  inside one execution slot, so the daemon sees 1 % then 100 %. Real progress
  would need the job code itself to call `POST /api/v1/worker/progress`
  (the endpoint exists and is unused by the page).
