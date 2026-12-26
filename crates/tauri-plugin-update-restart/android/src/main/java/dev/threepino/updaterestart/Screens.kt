package dev.threepino.updaterestart

import android.app.Activity
import android.app.Application
import android.os.Bundle

/** Whether an activity of the app is on screen, counted from the start of the process (the provider registers it). */
internal object Screens : Application.ActivityLifecycleCallbacks {
    @Volatile
    private var started = 0

    val visible: Boolean get() = started > 0

    override fun onActivityStarted(activity: Activity) {
        started++
    }

    override fun onActivityStopped(activity: Activity) {
        started--
    }

    override fun onActivityCreated(activity: Activity, savedInstanceState: Bundle?) {}
    override fun onActivityResumed(activity: Activity) {}
    override fun onActivityPaused(activity: Activity) {}
    override fun onActivitySaveInstanceState(activity: Activity, outState: Bundle) {}
    override fun onActivityDestroyed(activity: Activity) {}
}
