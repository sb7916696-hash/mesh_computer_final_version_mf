package ai.mesh.agent

/**
 * Donor policy for a phone.
 *
 * Battery and thermal state are checked before anything else because a phone is
 * the only device in a mesh that can be *harmed* by donating: it can die in a
 * bag, or bake itself under a pillow while the screen is off, and the user will
 * attribute that to this app. A laptop on mains power and a rack server do not
 * have the same failure mode, which is why this rule lives here and not in the
 * generic scheduler.
 *
 * Thermal is checked before charging because heat is the irreversible one: a
 * phone that is plugged in but at SEVERE can still be damaged by more load,
 * whereas a phone that is merely on battery can simply be paused and resumed.
 *
 * This object is deliberately pure Kotlin with no Android imports, so the rules
 * can be unit-tested on the JVM without an emulator.
 */
data class Decision(
    /** True only when every rule in this policy accepts the current reading. */
    val mayDonate: Boolean,
    /** Human-readable explanation, shown in the notification and the logs. */
    val reason: String,
)

object PolicyGate {
    // PowerManager thermal constants, mirrored so this file stays Android-free.
    // Values match android.os.PowerManager.THERMAL_STATUS_*.
    const val THERMAL_STATUS_NONE = 0
    const val THERMAL_STATUS_LIGHT = 1
    const val THERMAL_STATUS_MODERATE = 2
    const val THERMAL_STATUS_SEVERE = 3
    const val THERMAL_STATUS_CRITICAL = 4

    /**
     * @param charging      device is on mains/USB power
     * @param batteryPercent 0-100, or a negative value when the reading failed
     * @param thermalStatus [PowerManager.currentThermalStatus], or a negative
     *        value when it is unavailable (API < 29)
     * @param allowOnBattery user opted into donating while unplugged
     * @param minBatteryPercent floor that applies even when charging
     * @param maxThermalStatus highest thermal status still accepted
     */
    fun mayDonate(
        charging: Boolean,
        batteryPercent: Int,
        thermalStatus: Int,
        allowOnBattery: Boolean,
        minBatteryPercent: Int,
        maxThermalStatus: Int,
    ): Decision {
        if (thermalStatus < 0) {
            return Decision(false, "thermal status unavailable; refusing to guess")
        }
        if (thermalStatus > maxThermalStatus) {
            return Decision(
                false,
                "device is too hot for donation (thermal status $thermalStatus, limit $maxThermalStatus)",
            )
        }
        if (batteryPercent < 0) {
            return Decision(false, "battery level unavailable; refusing to guess")
        }
        if (!charging && !allowOnBattery) {
            return Decision(false, "on battery and donation on battery is disabled")
        }
        if (batteryPercent < minBatteryPercent) {
            return Decision(
                false,
                "battery at $batteryPercent% is below the $minBatteryPercent% floor",
            )
        }
        if (charging) {
            return Decision(true, "plugged in, $batteryPercent%, thermal status $thermalStatus")
        }
        return Decision(true, "on battery (opted in), $batteryPercent%, thermal status $thermalStatus")
    }
}

/** Defaults used when the opt-in screen has not written anything yet. */
object PolicyDefaults {
    const val ALLOW_ON_BATTERY = false
    const val MIN_BATTERY_PERCENT = 40
    const val MAX_THERMAL_STATUS = PolicyGate.THERMAL_STATUS_MODERATE
}
