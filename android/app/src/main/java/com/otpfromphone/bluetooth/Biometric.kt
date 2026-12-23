package com.otpfromphone.bluetooth

import androidx.biometric.BiometricManager
import androidx.biometric.BiometricPrompt
import androidx.core.content.ContextCompat
import androidx.fragment.app.FragmentActivity
import javax.crypto.Cipher

/** BiometricPrompt bound to a Keystore cipher (strong biometrics only, as the key requires). */
object Biometric {
    const val STRONG = BiometricManager.Authenticators.BIOMETRIC_STRONG

    fun available(activity: FragmentActivity): Boolean =
        BiometricManager.from(activity).canAuthenticate(STRONG) == BiometricManager.BIOMETRIC_SUCCESS

    fun prompt(
        activity: FragmentActivity,
        title: String,
        subtitle: String?,
        description: String,
        negative: String,
        cipher: Cipher,
        onSuccess: (Cipher) -> Unit,
        onError: (code: Int, message: CharSequence) -> Unit,
    ) {
        val callback = object : BiometricPrompt.AuthenticationCallback() {
            override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                val c = result.cryptoObject?.cipher
                if (c == null) onError(-1, "no authenticated cipher") else onSuccess(c)
            }

            override fun onAuthenticationError(errorCode: Int, errString: CharSequence) = onError(errorCode, errString)
            // onAuthenticationFailed (one bad touch): the prompt stays up, nothing to do.
        }
        val info = BiometricPrompt.PromptInfo.Builder()
            .setTitle(title)
            .setDescription(description)
            .setAllowedAuthenticators(STRONG)
            .setNegativeButtonText(negative)
            .setConfirmationRequired(false)
        subtitle?.let { info.setSubtitle(it) }
        BiometricPrompt(activity, ContextCompat.getMainExecutor(activity), callback)
            .authenticate(info.build(), BiometricPrompt.CryptoObject(cipher))
    }

    /**
     * A fingerprint prompt without a cipher. A strong fingerprint makes the time-bound secret key
     * ([SecretBox]) usable for its window, so [onSuccess] can seal or open secrets right away.
     */
    fun confirm(
        activity: FragmentActivity,
        title: String,
        subtitle: String?,
        description: String,
        negative: String,
        onSuccess: () -> Unit,
        onError: (code: Int, message: CharSequence) -> Unit,
    ) {
        val callback = object : BiometricPrompt.AuthenticationCallback() {
            override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) = onSuccess()
            override fun onAuthenticationError(errorCode: Int, errString: CharSequence) = onError(errorCode, errString)
        }
        val info = BiometricPrompt.PromptInfo.Builder()
            .setTitle(title)
            .setDescription(description)
            .setAllowedAuthenticators(STRONG)
            .setNegativeButtonText(negative)
            .setConfirmationRequired(false)
        subtitle?.let { info.setSubtitle(it) }
        BiometricPrompt(activity, ContextCompat.getMainExecutor(activity), callback).authenticate(info.build())
    }
}
