package com.otpfromphone.bluetooth

import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Context
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.PersistableBundle
import android.widget.Toast

/**
 * Copying a sign-in code: the clip is marked sensitive (hidden from the clipboard preview and
 * keyboard suggestions, Android 13+) and cleared after [CLEAR_MS], unless something else was
 * copied since.
 */
object CodeClipboard {
    private const val CLEAR_MS = 45_000L
    private const val LABEL = "Sign-in code"
    private val main = Handler(Looper.getMainLooper())

    fun copy(ctx: Context, code: String, what: String) {
        val clip = ClipData.newPlainText(LABEL, code)
        clip.description.extras = PersistableBundle().apply {
            putBoolean(if (Build.VERSION.SDK_INT >= 33) ClipDescription.EXTRA_IS_SENSITIVE else "android.content.extra.IS_SENSITIVE", true)
        }
        ctx.getSystemService(ClipboardManager::class.java).setPrimaryClip(clip)
        clearLater(ctx.applicationContext, code)
        // Android 13+ shows its own "copied" confirmation, without the code.
        val note = if (Build.VERSION.SDK_INT >= 33) "Cleared in 45 seconds." else "Copied $what code. Cleared in 45 seconds."
        Toast.makeText(ctx, note, Toast.LENGTH_SHORT).show()
    }

    /** Clear the clipboard if it still holds `code`, or can't be read (Android hides it from background apps). */
    private fun clearLater(app: Context, code: String) {
        main.postDelayed({
            val cm = app.getSystemService(ClipboardManager::class.java) ?: return@postDelayed
            val now = runCatching { cm.primaryClip?.getItemAt(0)?.text?.toString() }.getOrNull()
            if (now != null && now != code) return@postDelayed
            runCatching {
                if (Build.VERSION.SDK_INT >= 28) cm.clearPrimaryClip()
                else cm.setPrimaryClip(ClipData.newPlainText("", ""))
            }
        }, CLEAR_MS)
    }
}
