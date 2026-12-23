package com.otpfromphone.bluetooth

import android.app.KeyguardManager
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.os.SystemClock
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.UserNotAuthenticatedException
import android.view.View
import android.view.ViewGroup
import android.widget.ArrayAdapter
import android.widget.TextView
import androidx.appcompat.app.AppCompatActivity
import androidx.biometric.BiometricPrompt
import com.google.android.material.dialog.MaterialAlertDialogBuilder
import uniffi.otp_from_phone_ffi.DenyReason
import uniffi.otp_from_phone_ffi.registrableDomain

/**
 * Translucent activity opened by tapping the approval notification. It shows over the lockscreen
 * (manifest showWhenLocked/turnScreenOn). If the phone is locked it first asks the system to unlock
 * (PIN / fingerprint / face, the user's normal lockscreen), because BiometricPrompt over the keyguard
 * is cancelled or never shown on many devices.
 *
 * Then: pick the account linked to the site (with several, the one last used there is offered
 * first, with "Use another account" to switch), and open its secret with BiometricPrompt. The
 * secret's Keystore key needs that biometric, so the fingerprint is both the approval and the
 * decryption.
 *
 * A site no account is linked to gets nothing, and this screen doesn't ask whether to link one:
 * whoever is looking at a scam site believes it is the real one, so a question here would protect
 * nobody. What decides is the app's own list of services and their websites ([Account.belongsOn]): it
 * knows github.com is GitHub's, so a GitHub account can be used there at once. Any other site is
 * linked in the app, by typing the address (MainActivity).
 *
 * One screen belongs to one request, and closes when the request is over ([close]). Never show a
 * second request in it: BiometricPrompt keeps a visible prompt, text and all, but hands its result to
 * the newest caller, so the user would read one site and approve another.
 */
class ApproveActivity : AppCompatActivity() {

    companion object {
        /** The open approval screen, if any. Main thread only. */
        private var current: ApproveActivity? = null

        /** Request `id` is over: close its screen without answering. */
        fun close(id: Long) {
            current?.takeIf { it.requestId == id }?.closeUnanswered()
        }
    }

    private var requestId = -1L
    private var created = 0L
    private var finished = false
    /** The user unlocked the phone from this request ("Unlock to approve"): that is the approval. */
    private var unlockedHere = false
    /** "Unlock to approve" was tapped and the unlock is in progress. */
    private var unlockRequested = false
    /** Past the lock screen for this request (guards against the several unlock signals). */
    private var proceeded = false
    private var lockDialog: androidx.appcompat.app.AlertDialog? = null
    private var pendingOrigin = ""
    private var pendingUsername: String? = null
    private val keyguard by lazy { getSystemService(KeyguardManager::class.java) }

    /** "The user unlocked the phone", however they did it. */
    private val userPresent = object : android.content.BroadcastReceiver() {
        override fun onReceive(c: android.content.Context, i: Intent) {
            if (lockDialog != null) proceed(pendingOrigin, pendingUsername, "phone unlocked")
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        created = SystemClock.elapsedRealtime()
        UiLog.d("ApproveActivity created")
        // Show over the lock screen, turn the screen on, and keep it on while the request waits
        // (until approved, denied, or expired), so the user never has to wake the phone first.
        setShowWhenLocked(true)
        setTurnScreenOn(true)
        window.addFlags(android.view.WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        androidx.core.content.ContextCompat.registerReceiver(
            this, userPresent, android.content.IntentFilter(Intent.ACTION_USER_PRESENT),
            androidx.core.content.ContextCompat.RECEIVER_NOT_EXPORTED,
        )
        start(intent)
    }

    override fun onDestroy() {
        if (current === this) current = null
        unregisterReceiver(userPresent)
        super.onDestroy()
    }

    private fun start(i: Intent) {
        requestId = i.getLongExtra(GattService.EXTRA_ID, -1)
        if (GattService.instance?.isWaiting(requestId) != true) {
            UiLog.d("request #$requestId is already over: nothing to approve")
            return closeUnanswered()
        }
        current?.closeUnanswered() // the same request, opened again from its notification
        current = this
        val origin = i.getStringExtra(GattService.EXTRA_ORIGIN) ?: "?"
        val username = i.getStringExtra(GattService.EXTRA_USERNAME)
        pendingOrigin = origin
        pendingUsername = username

        if (keyguard.isKeyguardLocked) {
            UiLog.d("phone locked: showing the request over the lock screen")
            askOverLockScreen(origin, username)
        } else {
            chooseAccount(origin, username)
        }
    }

    /**
     * The phone is locked. With full-screen alerts this screen opens (and turns the screen on) by
     * itself, possibly with nobody looking, so don't ask Android to unlock straight away: that gets
     * cancelled at once and would read as "declined". Show the request first; unlock only when the
     * user taps Unlock. A cancelled unlock comes back here instead of declining.
     */
    private fun askOverLockScreen(origin: String, username: String?) {
        if (over || proceeded) return
        unlockRequested = false
        val host = Uri.parse(origin).host ?: origin
        lockDialog = dialog()
            .setTitle("Sign-in code requested")
            .setMessage("Your computer is asking for the code for $host.\n\nUnlocking your phone approves it.")
            .setNegativeButton("Deny") { _, _ -> finishWith(DenyReason.DENIED) }
            .setPositiveButton("Unlock to approve") { _, _ ->
                unlockRequested = true
                keyguard.requestDismissKeyguard(
                    this,
                    object : KeyguardManager.KeyguardDismissCallback() {
                        override fun onDismissSucceeded() = proceed(origin, username, "unlocked")
                        override fun onDismissCancelled() = afterUnlockAttempt(origin, username, "unlock cancelled")
                        override fun onDismissError() = afterUnlockAttempt(origin, username, "unlock reported an error")
                    },
                )
            }
            .show()
    }

    /**
     * Some phones (Samsung) report cancelled/error even though the user did unlock, e.g. when the
     * fingerprint unlocks the lock screen directly. Trust the lock state, not the callback: if the
     * phone is unlocked now, carry on; otherwise show the request again.
     */
    private fun afterUnlockAttempt(origin: String, username: String?, why: String) {
        window.decorView.postDelayed({
            when {
                over || proceeded -> {}
                !keyguard.isKeyguardLocked -> proceed(origin, username, "$why, but the phone is unlocked")
                else -> {
                    UiLog.d("$why: asking again")
                    askOverLockScreen(origin, username)
                }
            }
        }, 400)
    }

    /**
     * Carry on after the phone got unlocked. It counts as the approval only if the user asked for it
     * with "Unlock to approve"; an unlock of their own (e.g. just picking the phone up) leads to the
     * usual fingerprint prompt instead.
     */
    private fun proceed(origin: String, username: String?, why: String) {
        if (over || proceeded) return
        proceeded = true
        lockDialog?.dismiss()
        unlockedHere = unlockRequested
        UiLog.d("$why (+${SystemClock.elapsedRealtime() - created} ms; counts as approval: $unlockedHere)")
        chooseAccount(origin, username)
    }

    private fun chooseAccount(origin: String, username: String?) {
        val host = Uri.parse(origin).host ?: origin
        val site = registrableDomain(origin)
        if (site == null) {
            explain("Can't use codes here", "$host isn't an address codes can be sent to.", DenyReason.NO_MATCH)
            return
        }
        if (!Biometric.available(this)) {
            explain(
                "Fingerprint needed",
                "Codes are protected by your fingerprint. Set one up in your phone's settings, then try again.",
                DenyReason.DENIED,
            )
            return
        }
        val all = Accounts.all(this)
        if (all.isEmpty()) {
            explain(
                "No accounts yet",
                "Open OTP from phone and tap \"Add account\" to scan the site's two-factor QR code.",
                DenyReason.NO_MATCH,
            )
            return
        }
        // Code pages often don't show the username, so with several accounts on a site, offer the
        // one last used there (most people use the same one most of the time).
        // None linked yet: accounts of the service this site is known to belong to.
        val linked = all.filter { site in it.sites }.sortedByDescending { it.lastUsed[site] ?: 0L }
        val usable = linked.ifEmpty { all.filter { it.belongsOn(site) } }
        // The username from the site's login page (sent only if the user let the extension watch
        // this site) picks the account by exact name. It only chooses what is offered first: the
        // fingerprint is still required, and "Use another account" still switches.
        val hinted = username?.trim()?.takeIf { it.isNotEmpty() }
            ?.let { u -> usable.firstOrNull { it.name.equals(u, ignoreCase = true) } }
        // "Use another account": this site's accounts, then accounts not linked to any site yet (e.g. a
        // Google Authenticator import), so a second account can be added to a site the user has
        // linked before (never to a new one: see explainNotLinked). Shown only when
        // there is something to switch to; accounts already used on other sites stay out of the list
        // (the account menu's "Link to a site…" covers an account shared between sites).
        val choices = (if (linked.isEmpty()) usable else linked + all.filter { it.sites.isEmpty() }).takeIf { it.size > 1 }
        val first = hinted ?: usable.firstOrNull()?.takeIf { usable.size == 1 || site in it.lastUsed }
        when {
            first != null -> release(first, site, linking = site !in first.sites, others = choices)
            usable.isNotEmpty() -> pickFor(site, choices ?: usable)
            else -> explainNotLinked(site)
        }
    }

    /** No account is linked to `site`: send nothing, and say where to link one if the site is right. */
    private fun explainNotLinked(site: String) = explain(
        "No account for $site",
        "None of your accounts is linked to $site, so no code was sent.\n\n" +
            "Check the address bar on your computer: scam sites use names that look similar. If this is a " +
            "site you know, open OTP from phone, tap ⋮ next to its account, then \"Link to a site…\", " +
            "and type the address yourself.",
        DenyReason.NO_MATCH,
    )

    /**
     * Choose among `accounts` for `site`; one not used there yet gets linked on approval. Each is
     * shown with its own site's icon (from the sites it is already linked to, so the requesting site
     * can't choose what appears here).
     */
    private fun pickFor(site: String, accounts: List<Account>) {
        val adapter = object : ArrayAdapter<Account>(this, 0, accounts) {
            override fun getView(position: Int, convertView: View?, parent: ViewGroup): View {
                val a = accounts[position]
                val row = convertView ?: layoutInflater.inflate(R.layout.item_account, parent, false).apply {
                    isClickable = false // let the list handle the tap
                    isFocusable = false
                }
                Icons.bindAccount(row, a)
                row.findViewById<TextView>(R.id.title).text = a.label
                row.findViewById<TextView>(R.id.subtitle).apply {
                    text = if (site in a.sites) "" else "Not used on $site yet"
                    visibility = if (text.isEmpty()) View.GONE else View.VISIBLE
                }
                return row
            }
        }
        dialog()
            .setTitle("Which account for $site?")
            .setAdapter(adapter) { _, which -> release(accounts[which], site, linking = site !in accounts[which].sites) }
            .setNegativeButton("Cancel") { _, _ -> finishWith(DenyReason.DENIED) }
            .show()
    }

    /** `others`: the accounts the user may switch to ("Use another account"), or null for none. */
    private fun release(account: Account, site: String, linking: Boolean, others: List<Account>? = null) {
        when {
            SecretBox.isLegacy(account.secretBox) -> releaseLegacy(account, site, linking, others)
            // The user unlocked the phone from this request: that was the approval. Only offer a
            // switch (a tap, no fingerprint) when another account could be meant.
            unlockedHere && others != null -> dialog()
                .setTitle("Send the code for $site?")
                .setMessage(account.label)
                .setNegativeButton("Use another account") { _, _ -> pickFor(site, others) }
                .setPositiveButton("Send") { _, _ -> sendNow(account, site, linking) }
                .show()
            unlockedHere -> sendNow(account, site, linking)
            else -> askFingerprint(account, site, linking, others)
        }
    }

    private fun description(account: Account, site: String, linking: Boolean, others: List<Account>?) = when {
        linking -> "This sends the code and links ${account.label} to $site for next time."
        others != null -> "The account for this site. Only approve if you just asked for a code."
        else -> "Your computer is asking for this site's sign-in code. Only approve if you just asked for it."
    }

    /** Handles the prompt's buttons and errors the same way for both kinds of prompt. */
    private fun onPromptError(code: Int, msg: CharSequence, site: String, others: List<Account>?) {
        UiLog.d("biometric error $code: $msg")
        if (over) return // closing this screen cancels its prompt: not the user's answer
        if (others != null && code == BiometricPrompt.ERROR_NEGATIVE_BUTTON) return pickFor(site, others)
        val locked = code == BiometricPrompt.ERROR_LOCKOUT || code == BiometricPrompt.ERROR_LOCKOUT_PERMANENT
        finishWith(if (locked) DenyReason.LOCKED_OUT else DenyReason.DENIED)
    }

    /** The one fingerprint of an approval on an unlocked phone. */
    private fun askFingerprint(account: Account, site: String, linking: Boolean, others: List<Account>?) {
        Biometric.confirm(
            this,
            title = "Sign in to $site?",
            subtitle = account.label,
            description = description(account, site, linking, others),
            negative = if (others != null) "Use another account" else "Deny",
            onSuccess = onSuccess@{
                if (over) return@onSuccess
                UiLog.d("biometric OK (+${SystemClock.elapsedRealtime() - created} ms after activity start)")
                sendNow(account, site, linking, afterFingerprint = true)
            },
            onError = { code, msg -> onPromptError(code, msg, site, others) },
        )
        UiLog.d("BiometricPrompt shown (+${SystemClock.elapsedRealtime() - created} ms after activity start)")
    }

    /** Open the secret (the key is in its window after the unlock or fingerprint) and send the code. */
    private fun sendNow(account: Account, site: String, linking: Boolean, afterFingerprint: Boolean = false) {
        if (over) return
        val opened = try {
            SecretBox.open(account.secretBox)
        } catch (e: UserNotAuthenticatedException) {
            // The window passed (picking took a while), or the unlock wasn't strong enough to count
            // (e.g. face unlock on some phones): ask for a fingerprint instead.
            if (afterFingerprint) return explain("Something went wrong", "Your fingerprint wasn't accepted for ${account.label}.", DenyReason.DENIED)
            UiLog.d("unlock didn't open the key (${e.message}); asking for a fingerprint")
            return askFingerprint(account, site, linking, null)
        } catch (e: KeyPermanentlyInvalidatedException) {
            return explainFingerprintsChanged(account)
        } catch (e: Exception) {
            UiLog.d("cannot open secret: ${e.message}")
            return explain("Something went wrong", "Couldn't unlock ${account.label}: ${e.message}", DenyReason.DENIED)
        }
        approveWith(opened, account, site, linking)
    }

    /** An account saved before the 10-second key: its key needs a fingerprint bound to the cipher. */
    private fun releaseLegacy(account: Account, site: String, linking: Boolean, others: List<Account>?) {
        val cipher = try {
            SecretBox.legacyOpenCipher(account.secretBox)
        } catch (e: KeyPermanentlyInvalidatedException) {
            return explainFingerprintsChanged(account)
        } catch (e: Exception) {
            UiLog.d("cannot open secret: ${e.message}")
            return explain("Something went wrong", "Couldn't unlock ${account.label}: ${e.message}", DenyReason.DENIED)
        }
        Biometric.prompt(
            this,
            title = "Sign in to $site?",
            subtitle = account.label,
            description = description(account, site, linking, others),
            negative = if (others != null) "Use another account" else "Deny",
            cipher = cipher,
            onSuccess = { c ->
                if (over) return@prompt
                val opened = try {
                    SecretBox.legacyOpen(c, account.secretBox)
                } catch (e: Exception) {
                    UiLog.d("decrypt failed: ${e.message}")
                    return@prompt finishWith(DenyReason.DENIED)
                }
                // Move this box to the 10-second key while the fingerprint still counts, so later
                // approvals need only one authentication.
                try {
                    Accounts.replaceBox(this, account.secretBox, SecretBox.seal(opened))
                    UiLog.d("moved ${account.label} to the new key")
                } catch (e: Exception) {
                    UiLog.d("couldn't move ${account.label} to the new key yet: ${e.message}")
                }
                approveWith(opened, account, site, linking)
            },
            onError = { code, msg -> onPromptError(code, msg, site, others) },
        )
    }

    private fun explainFingerprintsChanged(account: Account) = explain(
        "Add your accounts again",
        "Your phone's fingerprints changed, so saved accounts can no longer be unlocked " +
            "(Android's rule). Remove ${account.label} in the app and add it again.",
        DenyReason.DENIED,
    )

    /** `opened`: the decrypted box (wiped here; a batch box holds other accounts' secrets too). */
    private fun approveWith(opened: ByteArray, account: Account, site: String, linking: Boolean) {
        val secret = try {
            account.secretFrom(opened)
        } finally {
            opened.fill(0)
        }
        val sent = try {
            val here = Accounts.forSite(this, site).size + if (linking) 1 else 0
            GattService.instance?.approve(requestId, site, secret, account, multipleOnSite = here > 1) ?: false
        } finally {
            secret.fill(0)
        }
        if (sent) {
            if (linking) {
                Accounts.link(this, account.id, site)
                UiLog.d("linked ${account.label} to $site")
            }
            Accounts.markUsed(this, account.id, site)
        } else {
            UiLog.d("not released: request #$requestId is already over")
        }
        closeUnanswered() // approve() already closed it, unless the request was over
    }

    /** A dialog whose dismissal (back, tap outside) counts as declining. */
    private fun dialog() = MaterialAlertDialogBuilder(this).setOnCancelListener { finishWith(DenyReason.DENIED) }

    /** Tell the user why nothing can be sent, then answer the laptop with `reason`. */
    private fun explain(title: String, message: String, reason: DenyReason) {
        UiLog.d("not released: $title")
        dialog()
            .setTitle(title)
            .setMessage(message)
            .setPositiveButton("OK") { _, _ -> finishWith(reason) }
            .show()
    }

    /** This screen has done its part, or is being closed: whatever still arrives is no answer. */
    private val over get() = finished || isFinishing || isDestroyed

    private fun closeUnanswered() {
        finished = true
        finishQuietly()
    }

    private fun finishWith(reason: DenyReason) {
        if (over) return
        finished = true
        GattService.instance?.deny(requestId, reason)
        finishQuietly()
    }

    private fun finishQuietly() {
        finish()
        overridePendingTransition(0, 0)
    }
}
