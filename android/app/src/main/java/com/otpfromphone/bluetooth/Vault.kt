package com.otpfromphone.bluetooth

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import uniffi.otp_from_phone_ffi.generatePrivateKey
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * The phone's long-term identity and the list of paired laptops, encrypted at rest with an Android
 * Keystore AES-GCM key. Per PROTOCOL.md section 5 this key does NOT require biometrics, because the
 * Noise channel must work with the screen off. (The TOTP secrets, added later, use a different key
 * that does require a biometric on every use.)
 */
object Vault {
    // Named before the project was renamed; kept, because renaming would lose saved data.
    private const val ALIAS = "otpble_vault_v1"
    private const val PREFS = "otpble_vault"
    private const val K_PRIVATE = "phone_private"
    private const val K_HELPERS = "paired_helpers"

    private fun key(): SecretKey {
        val ks = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (ks.getKey(ALIAS, null) as? SecretKey)?.let { return it }
        val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        gen.init(
            KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .setUserAuthenticationRequired(false)
                .build()
        )
        return gen.generateKey()
    }

    /** Encrypt with the vault key (no biometric needed). Also used for account details. */
    fun seal(plain: ByteArray): String {
        val c = Cipher.getInstance("AES/GCM/NoPadding")
        c.init(Cipher.ENCRYPT_MODE, key())
        return Base64.encodeToString(c.iv + c.doFinal(plain), Base64.NO_WRAP)
    }

    fun open(s: String): ByteArray {
        val b = Base64.decode(s, Base64.NO_WRAP)
        val c = Cipher.getInstance("AES/GCM/NoPadding")
        c.init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(128, b, 0, 12))
        return c.doFinal(b, 12, b.size - 12)
    }

    private fun prefs(ctx: Context) = ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    /** This phone's 32-byte X25519 private key, created on first use. */
    @Synchronized
    fun privateKey(ctx: Context): ByteArray {
        prefs(ctx).getString(K_PRIVATE, null)?.let { return open(it) }
        val k = generatePrivateKey()
        prefs(ctx).edit().putString(K_PRIVATE, seal(k)).apply()
        return k
    }

    /** 32-byte public keys of paired laptops. */
    @Synchronized
    fun pairedHelpers(ctx: Context): List<ByteArray> {
        val s = prefs(ctx).getString(K_HELPERS, null) ?: return emptyList()
        val all = open(s)
        return all.toList().chunked(32).map { it.toByteArray() }
    }

    @Synchronized
    fun addHelper(ctx: Context, helper: ByteArray) {
        val cur = pairedHelpers(ctx)
        if (cur.any { it.contentEquals(helper) }) return
        save(ctx, cur + helper)
    }

    @Synchronized
    fun removeHelper(ctx: Context, helper: ByteArray) =
        save(ctx, pairedHelpers(ctx).filterNot { it.contentEquals(helper) })

    @Synchronized
    fun clearHelpers(ctx: Context) = save(ctx, emptyList())

    private fun save(ctx: Context, keys: List<ByteArray>) {
        val e = prefs(ctx).edit()
        if (keys.isEmpty()) e.remove(K_HELPERS) else e.putString(K_HELPERS, seal(keys.fold(ByteArray(0)) { a, b -> a + b }))
        e.apply()
    }

    /** Short comparable fingerprint, same format as the helper prints (first 8 bytes, hex, grouped). */
    fun fingerprint(key: ByteArray): String =
        key.take(8).chunked(2).joinToString("-") { pair -> pair.joinToString("") { "%02x".format(it) } }
}
