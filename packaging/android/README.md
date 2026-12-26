# Android donor (source only, unconditionally untested)

Status: **source drop only. Nothing in this directory has been compiled or run.**
It was written on a Windows host with no Android SDK, no NDK, no Gradle wrapper
and no emulator, so no APK exists and no claim below is backed by a device.

The goal is an **opt-in donor**: a phone that joins a room as a worker *only*
after the user turns donation on, and that withdraws as soon as it is too hot,
too low on battery, or unplugged. A phone must never be a required participant.
Every desktop node and the coordinator must work with zero phones present.

## What is here

| File | What it does | State |
|---|---|---|
| `AndroidManifest.xml` | Six permissions, one non-exported `dataSync` foreground service, one boot receiver | Reviewed by hand; XML parses |
| `MeshAgentService.kt` | Foreground service, persistent `mesh_agent` notification, start/stop intents, `START_STICKY`, 30 s battery/thermal sample loop | Never compiled |
| `PolicyGate.kt` | Pure Kotlin donation rule, no Android imports | Never compiled; no unit tests yet |
| `BootReceiver.kt` | Resumes the service after boot **only** if the opt-in flag is already set | Never compiled |
| `app/build.gradle.kts` | `compileSdk 35`, `minSdk 26`, `targetSdk 35`, Kotlin 2.0.21, one dependency (coroutines) | Never evaluated |

## What works

Nothing has been demonstrated on hardware. What the source *intends*, and what
can be checked by reading it:

- The service is `exported="false"` and declares `foregroundServiceType="dataSync"`.
  `FOREGROUND_SERVICE_DATA_SYNC` is declared for the API 34 requirement.
- The donation decision is a pure function with no Android imports, so it can be
  tested on the JVM without an emulator. `Decision.reason` is the user-facing
  explanation: it is copied into the donor notification and the log, so it is
  written as a sentence rather than an error code.
- Thermal is checked before charging, and a missing thermal or battery reading is
  treated as "do not donate" rather than "assume fine".
- `MeshAgentService.readThermalStatus()` guards `PowerManager.currentThermalStatus`
  behind `Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q`. The call is API 29 while
  `minSdk` is 26, so API 26-28 report `THERMAL_STATUS_NONE` instead of invoking a
  method that does not exist there.
- `BootReceiver` returns immediately unless `donor_opt_in` is already `true`,
  which is what prevents a first boot from turning a phone into a donor.
- No location, accessibility, screen capture, package enumeration or phone-state
  permission is requested.

## What does not work (and is not stubbed with a fake success)

1. **No transport.** `LoggingReadinessSink` logs readiness and sends nothing.
   There is no socket, no registration with a coordinator, and no heartbeat. The
   transport decision is pending: QUIC (matching the desktop data plane) versus
   gRPC over the existing `proto/` definitions. `usesCleartextTraffic="false"`
   means a plain-`http://` LAN coordinator will be rejected until either TLS is
   configured or a scoped network-security config is added.
2. **No workload runtime.** Android cannot execute the native, Python, WASM or
   LLM runtimes in this workspace. "Donating" currently means "reporting that
   this phone is willing", not "running a task".
3. **No opt-in UI.** Nothing writes `donor_opt_in`, `allow_on_battery`,
   `min_battery_percent` or `max_thermal_status`. Until a controller UI writes
   them, the phone stays a controller. That is the safe default, not a bug.
4. **No `POST_NOTIFICATIONS` request.** The manifest declares it, but the
   runtime request belongs in the opt-in screen. Without it the foreground
   service still runs, but its notification is hidden.
5. **No application shell.** There is no `Activity`, no `res/` directory, no
   launcher icon. The notification uses `android.R.drawable.stat_notify_sync`
   on purpose so this module needs no generated assets.
6. **No build scaffolding.** There is no `settings.gradle.kts`, no Gradle
   wrapper, no `local.properties`, no `proguard-rules.pro`. This is a module
   drop-in, not a project.
7. **Boot restart on Android 15+ is expected to be refused.** `targetSdk` is 35,
   and starting a `dataSync` foreground service from `BOOT_COMPLETED` is
   restricted on that level. `BootReceiver` catches the resulting
   `IllegalStateException` (the superclass of
   `ForegroundServiceStartNotAllowedException`) and logs that the user must open
   the app. This has never been exercised on a device.

## Why this cannot be built on the machine that produced it

Concretely, on this Windows host:

- `ANDROID_HOME` / `ANDROID_SDK_ROOT` are not set and no SDK is installed, so
  there is no `aapt2`, `d8`, `zipalign` or `platforms/android-35`.
- There is no NDK, so even if the app compiled, it could not build the Rust
  `mesh-agent`/runtime for `aarch64-linux-android`.
- There is no `gradlew`/`gradle/wrapper` in this repository and no Gradle
  distribution on `PATH`.
- The repository has no Android module in `Cargo.toml` or the workspace, and
  this packaging task is forbidden from editing those files.

## Building it elsewhere (not executed here)

On a machine with Android Studio or the command-line tools:

1. Create (or reuse) an Android project and add this directory as `:app`.
2. Provide `local.properties` with `sdk.dir=...`, or set `ANDROID_HOME`.
3. Ensure the Gradle version supports AGP 8.7.3 and JDK 17.
4. `./gradlew :app:assembleDebug`.
5. Verify in this order: manifest merge report (`FOREGROUND_SERVICE_DATA_SYNC`
   and `dataSync` present) → install → grant `POST_NOTIFICATIONS` → start the
   service from the opt-in UI → confirm the notification appears → unplug and
   confirm it flips to "Paused" within 30 s → heat the device (or use an
   emulator thermal override) and confirm `PolicyGate` withdraws readiness
   before any work would be accepted.

Until step 5 has actually been run, treat this module as unverified source.

## iOS

iOS is **controller-only by design**. There is no donor path and no plan for one
in this packaging layer:

- A background iOS app cannot keep a compute worker alive; iOS suspends it, so a
  "donor" would advertise capacity it cannot honour.
- App Review treats long-running background compute as outside the intended use
  of background modes, and the platform has no equivalent of a user-started
  foreground service that a donor could reasonably consent to.
- The phone can still drive the mesh: submit jobs, watch status, cancel work.

So the platform matrix is: Windows/Linux/macOS can donate, Android can donate
only after opt-in and only while the gate allows it, iOS controls and never
donates.
