package com.otpfromphone.bluetooth

import android.os.SystemClock
import android.util.Log
import uniffi.otp_from_phone_ffi.BridgeException

/** Tiny in-memory log shown by MainActivity and mirrored to logcat (tag OtpFromPhone). Keeps the last 500 lines. */
object UiLog {
    private const val MAX_LINES = 500
    private val lines = ArrayDeque<String>()
    @Volatile var listener: ((String) -> Unit)? = null

    fun d(msg: String) {
        val line = "%8d  %s".format(SystemClock.elapsedRealtime() % 100_000_000, msg)
        Log.d("OtpFromPhone", line)
        synchronized(lines) {
            lines.addLast(line)
            if (lines.size > MAX_LINES) lines.removeFirst()
        }
        listener?.invoke(line)
    }

    fun snapshot(): List<String> = synchronized(lines) { lines.toList() }
}

/** What went wrong, for the user. The bridge to Rust puts "reason=" in front of `message`. */
val Throwable.words: String? get() = (this as? BridgeException.Failed)?.reason ?: message
