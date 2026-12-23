package com.otpfromphone.bluetooth

import android.graphics.Bitmap
import android.graphics.Color
import android.view.WindowManager
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import androidx.appcompat.app.AppCompatActivity
import com.google.android.material.dialog.MaterialAlertDialogBuilder
import uniffi.otp_from_phone_ffi.ExportCodes
import uniffi.otp_from_phone_ffi.OtpAccount
import uniffi.otp_from_phone_ffi.exportMigration
import uniffi.otp_from_phone_ffi.qrMatrix

/**
 * "Export codes": accounts as transfer QR codes in Google Authenticator's format, which most
 * authenticator apps import (Google Authenticator, Aegis, 2FAS, Proton Authenticator, ...).
 *
 * One fingerprint opens every secret on the 10-second key; accounts saved before it existed take
 * one prompt each (and are moved to the new key). The codes are shown with screenshots blocked, and the unlocked
 * secrets are wiped as soon as the codes are made.
 */
class ExportFlow(private val activity: AppCompatActivity) {

    private val unlocked = mutableListOf<OtpAccount>()

    private fun dialog() = MaterialAlertDialogBuilder(activity)

    fun start() {
        val all = Accounts.all(activity)
        if (all.isEmpty()) return
        checklist(activity, "Export which accounts?", all.map { it.label }, "Next") { checked ->
            val chosen = all.filterIndexed { i, _ -> checked[i] }
            if (chosen.isNotEmpty()) warn(chosen)
        }
    }

    private fun warn(chosen: List<Account>) {
        val prompts = Unlock.prompts(chosen)
        dialog()
            .setTitle("Show secret codes?")
            .setMessage(
                "The next screen shows QR codes containing these accounts' secret keys. Anyone who scans " +
                    "or photographs them can make your sign-in codes. Scan them only with your own device, " +
                    "then close them." +
                    if (prompts > 1) "\n\nUnlocking takes $prompts fingerprints (older accounts unlock one by one, once)." else ""
            )
            .setNegativeButton("Cancel", null)
            .setPositiveButton("Continue") { _, _ -> unlock(chosen) }
            .show()
    }

    private fun unlock(chosen: List<Account>) {
        Unlock(
            activity,
            title = "Unlock for export",
            onDone = { secrets ->
                chosen.forEach { a ->
                    val secret = secrets[a.id] ?: return@forEach
                    unlocked += OtpAccount(a.issuer, a.name, secret, a.algorithm, a.digits.toUInt(), a.period.toUInt())
                }
                show()
            },
            onFail = { _, msg -> abort("Export cancelled: $msg") },
        ).start(chosen)
    }

    private fun wipe() {
        unlocked.forEach { it.secret.fill(0) }
        unlocked.clear()
    }

    private fun abort(message: String) {
        wipe()
        Toast.makeText(activity, message, Toast.LENGTH_LONG).show()
    }

    private fun show() {
        val codes = try {
            exportMigration(unlocked)
        } catch (e: Exception) {
            return abort("Couldn't make the export codes: ${e.message}")
        } finally {
            wipe()
        }
        if (codes.uris.isEmpty()) {
            dialog()
                .setTitle("Nothing to export")
                .setMessage(codes.skipped.joinToString("\n"))
                .setPositiveButton("OK", null)
                .show()
            return
        }
        // Keep the codes out of screenshots and the recent-apps preview while they are on screen.
        activity.window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        page(codes, 0)
    }

    private fun page(codes: ExportCodes, i: Int) {
        val n = codes.uris.size
        val density = activity.resources.displayMetrics.density
        val pad = (24 * density).toInt()
        val image = ImageView(activity).apply {
            setImageBitmap(qrBitmap(codes.uris[i]))
            layoutParams = LinearLayout.LayoutParams((280 * density).toInt(), (280 * density).toInt())
        }
        val help = TextView(activity).apply {
            text = "On the other device, open your authenticator app and scan this code with its " +
                "import or add option (in Google Authenticator: + then Scan a QR code)." +
                if (n > 1) " Scan all $n codes, in order." else ""
            setPadding(0, pad / 2, 0, 0)
        }
        val content = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            gravity = android.view.Gravity.CENTER_HORIZONTAL
            setPadding(pad, pad / 3, pad, 0)
            addView(image)
            addView(help)
        }
        val b = dialog()
            .setTitle(if (n > 1) "Export code ${i + 1} of $n" else "Export code")
            .setView(content)
            .setCancelable(false)
            .setNegativeButton("Close") { _, _ -> finished(codes, all = false) }
        if (i + 1 < n) b.setPositiveButton("Next") { _, _ -> page(codes, i + 1) }
        else b.setPositiveButton("Done") { _, _ -> finished(codes, all = true) }
        b.show().window?.setFlags(WindowManager.LayoutParams.FLAG_SECURE, WindowManager.LayoutParams.FLAG_SECURE)
    }

    private fun finished(codes: ExportCodes, all: Boolean) {
        activity.window.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
        UiLog.d("export shown (${codes.uris.size} code(s), finished: $all)")
        if (codes.skipped.isNotEmpty()) {
            dialog()
                .setTitle("Some accounts weren't exported")
                .setMessage(codes.skipped.joinToString("\n"))
                .setPositiveButton("OK", null)
                .show()
        }
    }

    /** The QR code as a bitmap: 8 px per module, with the standard 4-module white border. */
    private fun qrBitmap(text: String): Bitmap {
        val m = qrMatrix(text)
        val size = m.size.toInt()
        val scale = 8
        val border = 4
        val px = (size + 2 * border) * scale
        val pixels = IntArray(px * px) { Color.WHITE }
        for (y in 0 until size) for (x in 0 until size) {
            if (m.modules[y * size + x].toInt() == 1) {
                for (dy in 0 until scale) {
                    val row = ((y + border) * scale + dy) * px + (x + border) * scale
                    pixels.fill(Color.BLACK, row, row + scale)
                }
            }
        }
        return Bitmap.createBitmap(pixels, px, px, Bitmap.Config.ARGB_8888)
    }
}
