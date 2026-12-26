package ai.mesh.agent

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.os.BatteryManager
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.util.Log
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch

/**
 * Foreground donor service. Source only: this file has never been compiled,
 * because the host that produced the packaging layer has no Android SDK/NDK.
 * See packaging/android/README.md.
 *
 * The service owns three things and nothing else:
 *   1. the persistent notification that makes the donation visible and stoppable,
 *   2. a 30 second sample of battery / charging / thermal state,
 *   3. the PolicyGate decision about whether this phone may donate right now.
 *
 * It does NOT execute workloads and it does NOT open a socket. The Android
 * runtime and transport are still open decisions (QUIC versus gRPC), so the
 * only readiness sink here logs. Anything that claims "connected" would be a
 * lie until that transport exists.
 */

/** One readiness sample, shaped for whatever transport is chosen later. */
data class DonorReadiness(
    val donating: Boolean,
    val charging: Boolean,
    val batteryPercent: Int,
    val thermalStatus: Int,
    val reason: String,
    val sampledAtEpochMs: Long,
)

/** The seam where the future transport (QUIC or gRPC) will plug in. */
interface ReadinessSink {
    fun publish(readiness: DonorReadiness)
}

/**
 * Default sink while the transport is undecided: log the readiness, send
 * nothing. Deliberately does not pretend to have a coordinator connection.
 */
class LoggingReadinessSink : ReadinessSink {
    override fun publish(readiness: DonorReadiness) {
        Log.i(
            LOG_TAG,
            "donor ready: battery=${readiness.batteryPercent}% charging=${readiness.charging} " +
                "thermal=${readiness.thermalStatus} (${readiness.reason}); " +
                "transport not wired, readiness logged only",
        )
    }
}

class MeshAgentService : Service() {

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
    private var samplingJob: Job? = null
    private val readinessSink: ReadinessSink = LoggingReadinessSink()

    private val notificationManager by lazy {
        getSystemService(NotificationManager::class.java)
    }
    private val powerManager by lazy {
        getSystemService(PowerManager::class.java)
    }

    override fun onCreate() {
        super.onCreate()
        createNotificationChannel()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            stopSampling()
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelf()
            return START_NOT_STICKY
        }

        // Must happen within five seconds of startForegroundService(), including
        // on the null-intent restart that START_STICKY causes after a kill.
        startForegroundCompat(buildNotification("Starting donor service"))
        startSampling()
        return START_STICKY
    }

    override fun onDestroy() {
        stopSampling()
        scope.cancel()
        super.onDestroy()
    }

    // ------------------------------------------------------------ foreground

    private fun startForegroundCompat(notification: Notification) {
        // dataSync is the honest type: this is background sync of donor
        // readiness, not media, location or a phone call. API 34+ additionally
        // requires the FOREGROUND_SERVICE_DATA_SYNC permission declared in the
        // manifest; on API 35 dataSync is also subject to the per-day runtime
        // limit for long-running data sync, which is why this must remain a
        // short-lived, user-visible opt-in rather than an always-on daemon.
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(
                NOTIFICATION_ID,
                notification,
                ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC,
            )
        } else {
            startForeground(NOTIFICATION_ID, notification)
        }
    }

    private fun createNotificationChannel() {
        val channel = NotificationChannel(
            CHANNEL_ID,
            "Mesh-Compute donor",
            NotificationManager.IMPORTANCE_LOW,
        ).apply {
            description = "Shows whether this phone is donating compute, and why it is paused"
            setShowBadge(false)
            setLockscreenVisibility(Notification.VISIBILITY_PUBLIC)
        }
        notificationManager.createNotificationChannel(channel)
    }

    private fun buildNotification(text: String): Notification {
        val builder = Notification.Builder(this, CHANNEL_ID)
            .setContentTitle("Mesh-Compute donor")
            .setContentText(text)
            // Framework icon on purpose: this module ships no res/ directory, so
            // the packaging layer stays reviewable without generated assets.
            // Replace with the product icon once the app shell exists.
            .setSmallIcon(android.R.drawable.stat_notify_sync)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setShowWhen(false)
            .setCategory(Notification.CATEGORY_SERVICE)
            .addAction(
                Notification.Action.Builder(
                    0,
                    "Stop donating",
                    PendingIntent.getService(
                        this,
                        REQUEST_STOP,
                        Intent(this, MeshAgentService::class.java).setAction(ACTION_STOP),
                        PendingIntent.FLAG_IMMUTABLE,
                    ),
                ).build(),
            )

        // There is no activity in this module; the launch intent may be null
        // until the app shell exists, and tapping the notification then just
        // opens the app launcher if one is installed.
        packageManager.getLaunchIntentForPackage(packageName)?.let { launch ->
            builder.setContentIntent(
                PendingIntent.getActivity(this, REQUEST_OPEN, launch, PendingIntent.FLAG_IMMUTABLE),
            )
        }

        return builder.build()
    }

    private fun updateNotification(decision: Decision, reading: BatteryReading) {
        val text = if (decision.mayDonate) {
            "Donor ready - ${decision.reason}"
        } else {
            "Paused - ${decision.reason}"
        }
        notificationManager.notify(NOTIFICATION_ID, buildNotification(text))
        Log.i(LOG_TAG, "notification: $text (battery=${reading.percent}%)")
    }

    // ------------------------------------------------------------ sampling

    private fun startSampling() {
        if (samplingJob?.isActive == true) {
            return
        }
        samplingJob = scope.launch {
            while (isActive) {
                val reading = readBattery()
                val thermalStatus = readThermalStatus()

                val prefs = getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
                val decision = PolicyGate.mayDonate(
                    charging = reading.charging,
                    batteryPercent = reading.percent,
                    thermalStatus = thermalStatus,
                    allowOnBattery = prefs.getBoolean(
                        KEY_ALLOW_ON_BATTERY,
                        PolicyDefaults.ALLOW_ON_BATTERY,
                    ),
                    minBatteryPercent = prefs.getInt(
                        KEY_MIN_BATTERY_PERCENT,
                        PolicyDefaults.MIN_BATTERY_PERCENT,
                    ),
                    maxThermalStatus = prefs.getInt(
                        KEY_MAX_THERMAL_STATUS,
                        PolicyDefaults.MAX_THERMAL_STATUS,
                    ),
                )

                if (decision.mayDonate) {
                    // Only report readiness when the gate accepts. Reporting a
                    // paused device as "ready" would make the scheduler send
                    // work this phone must refuse.
                    readinessSink.publish(
                        DonorReadiness(
                            donating = true,
                            charging = reading.charging,
                            batteryPercent = reading.percent,
                            thermalStatus = thermalStatus,
                            reason = decision.reason,
                            sampledAtEpochMs = System.currentTimeMillis(),
                        ),
                    )
                } else {
                    Log.i(LOG_TAG, "donation withheld: ${decision.reason}")
                }

                updateNotification(decision, reading)
                delay(SAMPLE_INTERVAL_MS)
            }
        }
    }

    private fun stopSampling() {
        samplingJob?.cancel()
        samplingJob = null
    }

    private fun readBattery(): BatteryReading {
        // Sticky broadcast query: no receiver is registered, this just asks for
        // the last ACTION_BATTERY_CHANGED values. Deprecated for registered
        // receivers on API 33+, still valid for this null-receiver read.
        @Suppress("DEPRECATION")
        val status = registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
            ?: return BatteryReading(charging = false, percent = -1)

        val level = status.getIntExtra(BatteryManager.EXTRA_LEVEL, -1)
        val scale = status.getIntExtra(BatteryManager.EXTRA_SCALE, -1)
        val percent = if (level >= 0 && scale > 0) level * 100 / scale else -1

        val batteryStatus = status.getIntExtra(BatteryManager.EXTRA_STATUS, -1)
        val plugged = status.getIntExtra(BatteryManager.EXTRA_PLUGGED, 0)
        val charging = plugged != 0 ||
            batteryStatus == BatteryManager.BATTERY_STATUS_CHARGING ||
            batteryStatus == BatteryManager.BATTERY_STATUS_FULL

        return BatteryReading(charging = charging, percent = percent)
    }

    private fun readThermalStatus(): Int {
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            powerManager.currentThermalStatus
        } else {
            // API 26-28 has no thermal status API. NONE keeps the gate open on
            // battery, but charging is still required by default, so the phone
            // cannot silently start donating in a pocket.
            PolicyGate.THERMAL_STATUS_NONE
        }
    }

    private data class BatteryReading(val charging: Boolean, val percent: Int)

    companion object {
        const val ACTION_START = "ai.mesh.agent.action.START"
        const val ACTION_STOP = "ai.mesh.agent.action.STOP"
        const val CHANNEL_ID = "mesh_agent"
        const val NOTIFICATION_ID = 9797
        const val PREFS_NAME = "mesh_agent_prefs"

        /** Written by the controller/opt-in UI, never by this module. */
        const val KEY_DONOR_OPT_IN = "donor_opt_in"
        const val KEY_ALLOW_ON_BATTERY = "allow_on_battery"
        const val KEY_MIN_BATTERY_PERCENT = "min_battery_percent"
        const val KEY_MAX_THERMAL_STATUS = "max_thermal_status"

        private const val SAMPLE_INTERVAL_MS = 30_000L
        private const val REQUEST_STOP = 1
        private const val REQUEST_OPEN = 2

        fun start(context: Context) {
            val intent = Intent(context, MeshAgentService::class.java).setAction(ACTION_START)
            // minSdk is 26, so the foreground-service entry point always exists.
            context.startForegroundService(intent)
        }

        fun stop(context: Context) {
            context.stopService(Intent(context, MeshAgentService::class.java))
        }
    }
}

private const val LOG_TAG = "MeshAgentService"
