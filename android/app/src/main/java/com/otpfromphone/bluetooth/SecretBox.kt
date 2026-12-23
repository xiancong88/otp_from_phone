package com.otpfromphone.bluetooth

import android.os.Build
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import android.util.Base64
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * TOTP secrets, encrypted with a Keystore AES-GCM key that is usable only for [WINDOW_SECONDS]
 * after the user authenticates: a strong fingerprint, or unlocking the phone (PIN, pattern or a
 * strong fingerprint). That makes one authentication per approval: unlocking a locked phone to
 * approve a request is enough, with no second fingerprint.
 *
 * The window never releases a code on its own: the approval screen always needs an explicit
 * action (tapping "Unlock to approve" on the lock screen, or a fingerprint prompt otherwise).
 *
 * Boxes made before this key existed ("legacy", no prefix) use the old per-use key, which needs a
 * BiometricPrompt CryptoObject; they are re-sealed with the new key the first time they are used.
 *
 * Enrolling a new fingerprint invalidates the key (Android's rule), which makes saved secrets
 * unreadable: [KeyPermanentlyInvalidatedException] means "add the accounts again".
 */
object SecretBox {
    // Named before the project was renamed; kept, because renaming would lose saved data.
    private const val LEGACY_ALIAS = "otpble_totp_v1"
    private const val ALIAS = "otpble_totp_v2"
    private const val PREFIX = "2:"
    private const val IV_LEN = 12

    /** How long after a fingerprint or phone unlock the key can be used. */
    const val WINDOW_SECONDS = 10

    /** Longest secret [pack] takes, in bytes. */
    const val MAX_PACKED = 255

    private fun keyStore() = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }

    private fun key(): SecretKey {
        (keyStore().getKey(ALIAS, null) as? SecretKey)?.let { return it }
        val spec = KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .setUserAuthenticationRequired(true)
            .setInvalidatedByBiometricEnrollment(true)
        if (Build.VERSION.SDK_INT >= 30) {
            spec.setUserAuthenticationParameters(
                WINDOW_SECONDS,
                KeyProperties.AUTH_BIOMETRIC_STRONG or KeyProperties.AUTH_DEVICE_CREDENTIAL,
            )
        } else {
            @Suppress("DEPRECATION")
            spec.setUserAuthenticationValidityDurationSeconds(WINDOW_SECONDS)
        }
        val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        gen.init(spec.build())
        return gen.generateKey()
    }

    fun isLegacy(box: String) = !box.startsWith(PREFIX)

    /**
     * Encrypt with the current key. Throws [android.security.keystore.UserNotAuthenticatedException]
     * unless the user authenticated in the last [WINDOW_SECONDS]: ask for a fingerprint, then retry.
     */
    fun seal(secret: ByteArray): String {
        val c = Cipher.getInstance("AES/GCM/NoPadding")
        try {
            c.init(Cipher.ENCRYPT_MODE, key())
        } catch (e: KeyPermanentlyInvalidatedException) {
            keyStore().deleteEntry(ALIAS) // fingerprints changed: start a new key for new secrets
            c.init(Cipher.ENCRYPT_MODE, key())
        }
        return PREFIX + Base64.encodeToString(c.iv + c.doFinal(secret), Base64.NO_WRAP)
    }

    /** Decrypt a current box. Same authentication rule as [seal]. Wipe the result after use. */
    fun open(box: String): ByteArray {
        val b = Base64.decode(box.removePrefix(PREFIX), Base64.NO_WRAP)
        val c = Cipher.getInstance("AES/GCM/NoPadding")
        c.init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(128, b, 0, IV_LEN))
        return c.doFinal(b, IV_LEN, b.size - IV_LEN)
    }

    /** A cipher for a legacy box, to pass to BiometricPrompt as a CryptoObject (per-use key). */
    fun legacyOpenCipher(box: String): Cipher {
        val key = keyStore().getKey(LEGACY_ALIAS, null) as? SecretKey
            ?: throw IllegalStateException("the key for this account is missing")
        val b = Base64.decode(box, Base64.NO_WRAP)
        return Cipher.getInstance("AES/GCM/NoPadding").apply {
            init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, b, 0, IV_LEN))
        }
    }

    /** With an authenticated [legacyOpenCipher]. Wipe the result after use. */
    fun legacyOpen(cipher: Cipher, box: String): ByteArray {
        val b = Base64.decode(box, Base64.NO_WRAP)
        return cipher.doFinal(b, IV_LEN, b.size - IV_LEN)
    }

    /**
     * Several secrets as one plaintext, for a batch import (one box for a whole Google
     * Authenticator export code). Each entry is a length byte followed by the secret.
     */
    fun pack(secrets: List<ByteArray>): ByteArray {
        val out = java.io.ByteArrayOutputStream()
        secrets.forEach { s ->
            require(s.size in 1..MAX_PACKED) { "secret of ${s.size} bytes" }
            out.write(s.size)
            out.write(s)
        }
        return out.toByteArray()
    }

    /** Entry `index` of a [pack]ed plaintext. */
    fun unpack(packed: ByteArray, index: Int): ByteArray {
        var pos = 0
        repeat(index) { pos += 1 + (packed[pos].toInt() and 0xff) }
        val len = packed[pos].toInt() and 0xff
        return packed.copyOfRange(pos + 1, pos + 1 + len)
    }
}
