package com.otpfromphone.bluetooth

import android.os.Handler
import android.os.Looper
import android.security.keystore.KeyPermanentlyInvalidatedException
import androidx.appcompat.app.AppCompatActivity

/**
 * Opens the secrets of several accounts at once: one fingerprint for every box on the 10-second
 * key, then one prompt per box saved before that key existed (each moved to the new key, so it
 * happens once).
 *
 * [onDone] gets account id -> secret; the caller owns the secrets and wipes them. [onFail] gets the
 * BiometricPrompt error code (null for other failures) and a message; nothing is left unlocked.
 */
class Unlock(
    private val activity: AppCompatActivity,
    private val title: String,
    private val onDone: (Map<String, ByteArray>) -> Unit,
    private val onFail: (code: Int?, message: String) -> Unit,
) {
    companion object {
        /** Fingerprint prompts needed for `accounts`: one for the current key, one per legacy box. */
        fun prompts(accounts: List<Account>): Int {
            val boxes = accounts.map { it.secretBox }.distinct()
            return (if (boxes.any { !SecretBox.isLegacy(it) }) 1 else 0) + boxes.count { SecretBox.isLegacy(it) }
        }
    }

    private val main = Handler(Looper.getMainLooper())
    private val secrets = HashMap<String, ByteArray>()

    fun start(accounts: List<Account>) {
        val (current, legacy) = accounts.groupBy { it.secretBox }.values.partition { !SecretBox.isLegacy(it[0].secretBox) }
        if (current.isEmpty()) return legacy(legacy, 0)
        Biometric.confirm(
            activity,
            title = title,
            subtitle = null,
            description = "Confirm with your fingerprint.",
            negative = "Cancel",
            onSuccess = {
                try {
                    current.forEach { group -> collect(group, SecretBox.open(group[0].secretBox)) }
                    main.postDelayed({ legacy(legacy, 0) }, 300) // let this prompt close first
                } catch (e: KeyPermanentlyInvalidatedException) {
                    fail(null, "Your phone's fingerprints changed, so saved accounts can no longer be unlocked. Add them again.")
                } catch (e: Exception) {
                    fail(null, "Couldn't unlock: ${e.message}")
                }
            },
            onError = { code, msg -> fail(code, msg.toString()) },
        )
    }

    private fun collect(group: List<Account>, opened: ByteArray) {
        try {
            group.forEach { a -> secrets.put(a.id, a.secretFrom(opened))?.fill(0) }
        } finally {
            opened.fill(0)
        }
    }

    private fun legacy(groups: List<List<Account>>, i: Int) {
        if (i == groups.size) return onDone(secrets.toMap()).also { secrets.clear() }
        val group = groups[i]
        val first = group[0]
        val cipher = try {
            SecretBox.legacyOpenCipher(first.secretBox)
        } catch (e: KeyPermanentlyInvalidatedException) {
            return fail(null, "Your phone's fingerprints changed, so ${first.label} can no longer be unlocked. Add it again.")
        } catch (e: Exception) {
            return fail(null, "Couldn't unlock ${first.label}: ${e.message}")
        }
        val names = group.joinToString { it.label }
        Biometric.prompt(
            activity,
            title = title,
            subtitle = if (groups.size > 1) "${i + 1} of ${groups.size}: $names" else names,
            description = "Confirm with your fingerprint.",
            negative = "Cancel",
            cipher = cipher,
            onSuccess = { c ->
                try {
                    val opened = SecretBox.legacyOpen(c, first.secretBox)
                    runCatching { Accounts.replaceBox(activity, first.secretBox, SecretBox.seal(opened)) }
                    collect(group, opened)
                    main.postDelayed({ legacy(groups, i + 1) }, 300)
                } catch (e: Exception) {
                    fail(null, "Couldn't unlock $names: ${e.message}")
                }
            },
            onError = { code, msg -> fail(code, msg.toString()) },
        )
    }

    private fun fail(code: Int?, message: String) {
        secrets.values.forEach { it.fill(0) }
        secrets.clear()
        onFail(code, message)
    }
}
