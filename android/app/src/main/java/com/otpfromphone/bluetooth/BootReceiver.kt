package com.otpfromphone.bluetooth

import android.Manifest
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager

/**
 * Starts the service after a reboot or an app update, so the phone answers without opening the app
 * first. Only when a laptop is paired and the Bluetooth permission was granted (the service needs it).
 */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(ctx: Context, intent: Intent) {
        if (intent.action != Intent.ACTION_BOOT_COMPLETED && intent.action != Intent.ACTION_MY_PACKAGE_REPLACED) return
        val granted = ctx.checkSelfPermission(Manifest.permission.BLUETOOTH_CONNECT) == PackageManager.PERMISSION_GRANTED
        val paired = runCatching { Vault.pairedHelpers(ctx).isNotEmpty() }.getOrDefault(false)
        if (!granted || !paired) return
        runCatching { ctx.startForegroundService(Intent(ctx, GattService::class.java)) }
            .onSuccess { UiLog.d("service started (${intent.action})") }
            .onFailure { UiLog.d("could not start the service (${intent.action}): ${it.message}") }
    }
}
