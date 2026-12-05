package dev.threepino.haptics

/**
 * Decides whether a touch-feedback vibration may play (the part that does not depend on Android classes;
 * checked by JVM tests).
 *
 * A vibration may play only when all of these hold. If one is missing or unknown, it does not play (fail closed):
 *   1. the app's setting is on (default on)
 *   2. the ringer mode is not silent (vibrate and normal are fine)
 *   3. Do Not Disturb allows everything (priority only, alarms only and none are not fine)
 *
 * The device's own "touch vibration" system setting is not read; the app's setting decides. A vibration the
 * OS forces off cannot be overridden here. The usage is touch feedback only (never notification, call or
 * alarm), so Do Not Disturb and the ringer are not bypassed.
 */
internal object HapticsPolicy {
  /** Bounds and default of the vibration length (ms) */
  const val MS_MIN = 1L
  const val MS_MAX = 1000L
  const val MS_DEFAULT = 12L

  /** Same values as AudioManager.RINGER_MODE_* (copied so that a test can pin them) */
  const val RINGER_SILENT = 0
  const val RINGER_VIBRATE = 1
  const val RINGER_NORMAL = 2

  /** Same values as NotificationManager.INTERRUPTION_FILTER_* */
  const val FILTER_ALL = 1
  const val FILTER_PRIORITY = 2
  const val FILTER_NONE = 3
  const val FILTER_ALARMS = 4

  enum class Ringer { SILENT, VIBRATE, NORMAL, UNKNOWN }
  enum class Dnd { ALL, PRIORITY, NONE, ALARMS, UNKNOWN }

  /** What the decision is made from (what could not be read is UNKNOWN or null) */
  data class Snapshot(
    val appEnabled: Boolean,
    val ringer: Ringer?,
    val dnd: Dnd?,
    val hasVibrator: Boolean,
  )

  sealed class Decision {
    object Vibrate : Decision()

    /** Why it does not play (a fixed word only) */
    data class Skip(val code: String) : Decision()
  }

  fun clampMs(ms: Long): Long = ms.coerceIn(MS_MIN, MS_MAX)

  /** An omitted app flag means on. Only an explicit false turns it off */
  fun appFlagFrom(value: Boolean?): Boolean = value ?: true

  fun ringerOf(value: Int?): Ringer = when (value) {
    RINGER_SILENT -> Ringer.SILENT
    RINGER_VIBRATE -> Ringer.VIBRATE
    RINGER_NORMAL -> Ringer.NORMAL
    else -> Ringer.UNKNOWN
  }

  fun dndOf(filter: Int?): Dnd = when (filter) {
    FILTER_ALL -> Dnd.ALL
    FILTER_PRIORITY -> Dnd.PRIORITY
    FILTER_NONE -> Dnd.NONE
    FILTER_ALARMS -> Dnd.ALARMS
    else -> Dnd.UNKNOWN
  }

  /** Whether it may play, leaving the vibrator out. The WebView's own haptic flag and an explicit vibration use the same decision */
  fun allowed(appEnabled: Boolean, ringer: Ringer?, dnd: Dnd?): Boolean {
    if (!appEnabled) return false
    val ringerOk = ringer == Ringer.VIBRATE || ringer == Ringer.NORMAL
    val dndOk = dnd == Dnd.ALL
    return ringerOk && dndOk
  }

  /** Checks in order and returns the first reason that stops it */
  fun decide(s: Snapshot): Decision {
    if (!s.appEnabled) return Decision.Skip("app_off")
    if (!s.hasVibrator) return Decision.Skip("no_vibrator")
    when (s.ringer) {
      null, Ringer.UNKNOWN -> return Decision.Skip("unknown_ringer")
      Ringer.SILENT -> return Decision.Skip("ringer_silent")
      Ringer.VIBRATE, Ringer.NORMAL -> Unit
    }
    return when (s.dnd) {
      null, Dnd.UNKNOWN -> Decision.Skip("unknown_dnd")
      Dnd.ALL -> Decision.Vibrate
      Dnd.PRIORITY, Dnd.NONE, Dnd.ALARMS -> Decision.Skip("dnd")
    }
  }
}
