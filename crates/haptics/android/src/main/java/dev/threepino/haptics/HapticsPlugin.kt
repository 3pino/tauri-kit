package dev.threepino.haptics

import android.app.Activity
import android.app.NotificationManager
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.media.AudioAttributes
import android.media.AudioManager
import android.os.Build
import android.os.VibrationAttributes
import android.os.VibrationEffect
import android.os.Vibrator
import android.os.VibratorManager
import android.util.Log
import android.webkit.WebView
import androidx.core.content.ContextCompat
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.Plugin

@InvokeArg
class VibrateArgs {
  var ms: Long = HapticsPolicy.MS_DEFAULT

  /** For this call only. Omitted means on; false does not play (decided together with the saved setting) */
  var enabled: Boolean? = null
}

@InvokeArg
class SetEnabledArgs {
  /** The app's setting. Omitted means on */
  var enabled: Boolean? = null
}

/**
 * Touch-feedback vibration, and the WebView's own haptic feedback (long press and so on).
 * Whether to play is decided by [HapticsPolicy].
 */
@TauriPlugin
class HapticsPlugin(private val activity: Activity) : Plugin(activity) {
  private val prefs = activity.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
  private var webView: WebView? = null

  /** The app's setting for touch vibration. Default on. The web side sends it at startup and on every change */
  private var savedEnabled: Boolean
    get() = prefs.getBoolean(ENABLED_KEY, true)
    set(v) = prefs.edit().putBoolean(ENABLED_KEY, v).apply()

  override fun load(webView: WebView) {
    this.webView = webView
    // The plugin may load after the first onResume, so attach the receiver here too (a second call does nothing)
    watch()
    applyToWebView()
  }

  override fun onDestroy() {
    unwatch()
    webView = null
  }

  /** The receiver is attached only while the app is in front */
  override fun onPause() {
    unwatch()
  }

  override fun onResume() {
    watch()
    applyToWebView()
  }

  /**
   * A touch cue. The WebView's navigator.vibrate is refused during a long press (no user activation), so this plays natively.
   * Does nothing and resolves when it does not play or there is no vibrator. A failure rejects with a fixed word (the exception is not passed on).
   */
  @Command
  fun vibrate(invoke: Invoke) {
    val args = invoke.parseArgs(VibrateArgs::class.java)
    try {
      val ms = HapticsPolicy.clampMs(args.ms)
      val vibrator = vibratorOrNull()
      val snapshot = HapticsPolicy.Snapshot(
        appEnabled = savedEnabled && HapticsPolicy.appFlagFrom(args.enabled),
        ringer = currentRinger(),
        dnd = currentDnd(),
        hasVibrator = vibrator != null,
      )
      if (HapticsPolicy.decide(snapshot) == HapticsPolicy.Decision.Vibrate && vibrator != null) {
        vibrateOnce(vibrator, ms)
      }
      invoke.resolve()
    } catch (ex: Exception) {
      Log.w(TAG, "vibrate failed")
      invoke.reject("vibrate_failed")
    }
  }

  /**
   * Saves the app's setting, applies it to the WebView, and resolves after that (the web side sends the next
   * value only after this one is done). When there is no WebView yet it only saves and resolves (the next
   * load applies it). A failed apply rejects with a fixed word.
   */
  @Command
  fun setEnabled(invoke: Invoke) {
    val args = invoke.parseArgs(SetEnabledArgs::class.java)
    savedEnabled = HapticsPolicy.appFlagFrom(args.enabled)
    applyToWebView { ok ->
      if (ok) invoke.resolve() else invoke.reject("haptics_apply_failed")
    }
  }

  private fun vibratorOrNull(): Vibrator? {
    val vibrator: Vibrator? = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
      (activity.getSystemService(Context.VIBRATOR_MANAGER_SERVICE) as? VibratorManager)?.defaultVibrator
    } else {
      @Suppress("DEPRECATION")
      activity.getSystemService(Context.VIBRATOR_SERVICE) as? Vibrator
    }
    return vibrator?.takeIf { it.hasVibrator() }
  }

  /** The ringer mode (unreadable is UNKNOWN, which does not play) */
  private fun currentRinger(): HapticsPolicy.Ringer = try {
    HapticsPolicy.ringerOf((activity.getSystemService(Context.AUDIO_SERVICE) as? AudioManager)?.ringerMode)
  } catch (ex: Exception) {
    HapticsPolicy.Ringer.UNKNOWN
  }

  /** Do Not Disturb (unreadable is UNKNOWN, which does not play) */
  private fun currentDnd(): HapticsPolicy.Dnd = try {
    HapticsPolicy.dndOf(activity.getSystemService(NotificationManager::class.java)?.currentInterruptionFilter)
  } catch (ex: Exception) {
    HapticsPolicy.Dnd.UNKNOWN
  }

  /**
   * Makes the WebView's own haptic feedback (long press and so on) follow the current decision.
   * The decision (setting, ringer, Do Not Disturb) is read on the UI thread when it is applied (not a stale value from before the post).
   * It is decided again whenever the setting, the ringer or Do Not Disturb changes (when it is allowed again, it plays again).
   * [onDone] is called once after applying (on the UI thread). true: applied (or no WebView). false: failed.
   */
  private fun applyToWebView(onDone: (Boolean) -> Unit = {}) {
    val view = webView
    if (view == null) {
      onDone(true)
      return
    }
    val posted = view.post {
      val ok = try {
        view.isHapticFeedbackEnabled = HapticsPolicy.allowed(savedEnabled, currentRinger(), currentDnd())
        true
      } catch (ex: Exception) {
        Log.w(TAG, "apply failed")
        false
      }
      onDone(ok)
    }
    // When it could not be posted (no window), do not make the caller wait either
    if (!posted) onDone(false)
  }

  /** Decides the WebView's haptic feedback again when the ringer or Do Not Disturb changes (only while in front) */
  private val receiver = object : BroadcastReceiver() {
    override fun onReceive(context: Context?, intent: Intent?) {
      applyToWebView()
    }
  }
  private var receiverOn = false

  private fun watch() {
    if (receiverOn) return
    try {
      val filter = IntentFilter().apply {
        addAction(AudioManager.RINGER_MODE_CHANGED_ACTION)
        addAction(NotificationManager.ACTION_INTERRUPTION_FILTER_CHANGED)
      }
      // Only system broadcasts about the device state. Nothing from outside the device
      ContextCompat.registerReceiver(activity, receiver, filter, ContextCompat.RECEIVER_NOT_EXPORTED)
      receiverOn = true
    } catch (ex: Exception) {
      Log.w(TAG, "watch failed")
    }
  }

  private fun unwatch() {
    if (!receiverOn) return
    receiverOn = false
    try {
      activity.unregisterReceiver(receiver)
    } catch (ex: IllegalArgumentException) {
      // Already detached
    }
  }

  private fun vibrateOnce(vibrator: Vibrator, ms: Long) {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
      // Play it as touch feedback (never as notification, call or alarm)
      val effect = VibrationEffect.createOneShot(ms, VibrationEffect.DEFAULT_AMPLITUDE)
      vibrator.vibrate(effect, VibrationAttributes.createForUsage(VibrationAttributes.USAGE_TOUCH))
    } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
      // Android 8-12: the usage is set through AudioAttributes. "Sonification" is closest to a touch cue (never notification, call or alarm)
      val attributes = AudioAttributes.Builder()
        .setUsage(AudioAttributes.USAGE_ASSISTANCE_SONIFICATION)
        .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION)
        .build()
      vibrator.vibrate(VibrationEffect.createOneShot(ms, VibrationEffect.DEFAULT_AMPLITUDE), attributes)
    } else {
      // Android 7 and older (minSdk is 24). VibrationEffect starts at 26
      @Suppress("DEPRECATION")
      vibrator.vibrate(ms)
    }
  }

  private companion object {
    const val TAG = "TauriKitHaptics"
    const val PREFS_NAME = "tauri-kit.haptics"
    const val ENABLED_KEY = "enabled"
  }
}
