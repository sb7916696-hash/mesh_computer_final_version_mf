package ai.mesh.agent

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.util.Log

/**
 * Restarts the donor service after a reboot, but only for users who opted in.
 *
 * The opt-in flag is written by the controller UI when the user turns donation
 * on; this receiver never creates it. On a first boot the flag is absent, the
 * service stays down, and the app is simply a controller. That asymmetry is the
 * point: rebooting a phone must never turn it into a donor on its own.
 *
 * BOOT_COMPLETED is a protected broadcast, so only the system can send it. The
 * receiver is exported because that is how the system delivers it, and has no
 * other intent filter.
 */
class BootReceiver : BroadcastReceiver() {

    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != Intent.ACTION_BOOT_COMPLETED) {
            return
        }

        val prefs = context.getSharedPreferences(
            MeshAgentService.PREFS_NAME,
            Context.MODE_PRIVATE,
        )
        if (!prefs.getBoolean(MeshAgentService.KEY_DONOR_OPT_IN, false)) {
            Log.i(TAG, "boot completed; donor opt-in is off, service not started")
            return
        }

        try {
            MeshAgentService.start(context)
            Log.i(TAG, "boot completed; donor opt-in is on, service start requested")
        } catch (e: IllegalStateException) {
            // Happens when the OS refuses a background foreground-service start.
            // Nothing to retry here: the user can open the app and start it.
            Log.w(TAG, "could not start the donor service after boot", e)
        }
    }

    private companion object {
        const val TAG = "MeshBootReceiver"
    }
}
