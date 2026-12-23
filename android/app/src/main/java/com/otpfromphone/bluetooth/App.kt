package com.otpfromphone.bluetooth

import android.app.Activity
import android.app.Application
import android.os.Bundle
import com.google.android.material.color.DynamicColors

/**
 * Applies Material You (colours from the wallpaper) on Android 12+; older phones keep the app's blue.
 * Also tracks whether one of the app's screens is visible, so a code request can open the approval
 * screen straight away instead of waiting for a tap on the notification.
 */
class App : Application() {

    companion object {
        @Volatile private var started = 0

        /** One of the app's screens is on screen right now. */
        val inForeground: Boolean get() = started > 0
    }

    override fun onCreate() {
        super.onCreate()
        DynamicColors.applyToActivitiesIfAvailable(this)
        registerActivityLifecycleCallbacks(object : ActivityLifecycleCallbacks {
            override fun onActivityStarted(a: Activity) { started++ }
            override fun onActivityStopped(a: Activity) { started = (started - 1).coerceAtLeast(0) }
            override fun onActivityCreated(a: Activity, b: Bundle?) {}
            override fun onActivityResumed(a: Activity) {}
            override fun onActivityPaused(a: Activity) {}
            override fun onActivitySaveInstanceState(a: Activity, b: Bundle) {}
            override fun onActivityDestroyed(a: Activity) {}
        })
    }
}
