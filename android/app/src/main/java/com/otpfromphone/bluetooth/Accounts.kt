package com.otpfromphone.bluetooth

import android.content.Context
import org.json.JSONArray
import org.json.JSONObject
import uniffi.otp_from_phone_ffi.BackupEntry
import uniffi.otp_from_phone_ffi.OtpAlgorithm
import uniffi.otp_from_phone_ffi.websitesFor
import java.util.UUID

/**
 * A saved TOTP account. `sites` are the registrable domains (e.g. "github.com") it is linked to;
 * `secretBox` is the secret sealed by [SecretBox] (needs a biometric to open).
 */
data class Account(
    val id: String,
    val issuer: String,
    val name: String,
    val algorithm: OtpAlgorithm,
    val digits: Int,
    val period: Int,
    val sites: List<String>,
    val secretBox: String,
    /** When this account last released a code, per site (unix ms): which one to offer first. */
    val lastUsed: Map<String, Long> = emptyMap(),
    /** -1: `secretBox` holds just this secret. Otherwise its entry in a batch box ([SecretBox.pack]). */
    val secretIndex: Int = -1,
    /** A name the user chose. Display only: `issuer` and `name` stay as the site set them. */
    val displayName: String? = null,
) {
    /** This account's secret from its opened box. Wipe both after use. */
    fun secretFrom(opened: ByteArray): ByteArray =
        if (secretIndex < 0) opened.copyOf() else SecretBox.unpack(opened, secretIndex)

    /** What the user and the laptop see: "GitHub (alice@example.com)". */
    val label: String get() = displayName ?: labelOf(issuer, name)

    /** The letter in the account's circle. */
    val initial: Char get() = (displayName ?: issuer.ifBlank { name }).firstOrNull()?.uppercaseChar() ?: '?'

    /** The app's own list says this account's service signs in on `site`, so it can't be a look-alike. */
    fun belongsOn(site: String) = site in websitesFor(issuer)

    fun sameIdentity(issuer: String, name: String) =
        this.issuer.equals(issuer, ignoreCase = true) && this.name.equals(name, ignoreCase = true)
}

fun labelOf(issuer: String, name: String): String = when {
    issuer.isNotBlank() && name.isNotBlank() -> "$issuer ($name)"
    issuer.isNotBlank() -> issuer
    name.isNotBlank() -> name
    else -> "Unnamed account"
}

/** The account list, stored as JSON sealed with the [Vault] key (names and links are private too). */
object Accounts {
    // Named before the project was renamed; kept, because renaming would lose saved data.
    private const val PREFS = "otpble_accounts"
    private const val K_LIST = "accounts"

    private fun prefs(ctx: Context) = ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    @Synchronized
    fun all(ctx: Context): List<Account> {
        val sealed = prefs(ctx).getString(K_LIST, null) ?: return emptyList()
        val arr = JSONArray(String(Vault.open(sealed), Charsets.UTF_8))
        return (0 until arr.length()).map { i ->
            val o = arr.getJSONObject(i)
            val sites = o.getJSONArray("sites")
            val used = o.optJSONObject("used")
            Account(
                id = o.getString("id"),
                issuer = o.getString("issuer"),
                name = o.getString("name"),
                algorithm = OtpAlgorithm.valueOf(o.getString("algorithm")),
                digits = o.getInt("digits"),
                period = o.getInt("period"),
                sites = (0 until sites.length()).map { sites.getString(it) },
                secretBox = o.getString("secret"),
                lastUsed = used?.keys()?.asSequence()?.associateWith { used.getLong(it) } ?: emptyMap(),
                secretIndex = o.optInt("index", -1),
                displayName = o.optString("display").ifBlank { null },
            )
        }
    }

    private fun save(ctx: Context, list: List<Account>) {
        val arr = JSONArray()
        list.forEach { a ->
            arr.put(
                JSONObject()
                    .put("id", a.id).put("issuer", a.issuer).put("name", a.name)
                    .put("algorithm", a.algorithm.name).put("digits", a.digits).put("period", a.period)
                    .put("sites", JSONArray(a.sites)).put("secret", a.secretBox)
                    .put("used", JSONObject(a.lastUsed))
                    .put("index", a.secretIndex)
                    .put("display", a.displayName ?: "")
            )
        }
        prefs(ctx).edit().putString(K_LIST, Vault.seal(arr.toString().toByteArray(Charsets.UTF_8))).apply()
    }

    /** Accounts linked to `site` (a registrable domain). */
    fun forSite(ctx: Context, site: String): List<Account> = all(ctx).filter { site in it.sites }

    fun find(ctx: Context, issuer: String, name: String): Account? = all(ctx).find { it.sameIdentity(issuer, name) }

    /**
     * Add an account, or replace the secret and settings of the one with the same issuer and name
     * (the user set up 2FA again on the site). A replaced account keeps its linked sites.
     */
    @Synchronized
    fun upsert(
        ctx: Context, issuer: String, name: String, algorithm: OtpAlgorithm, digits: Int, period: Int,
        secretBox: String, secretIndex: Int = -1,
    ) {
        val list = all(ctx).toMutableList()
        val i = list.indexOfFirst { it.sameIdentity(issuer, name) }
        if (i >= 0) {
            list[i] = list[i].copy(
                algorithm = algorithm, digits = digits, period = period, secretBox = secretBox, secretIndex = secretIndex,
            )
        } else {
            list += Account(
                UUID.randomUUID().toString(), issuer, name, algorithm, digits, period, emptyList(), secretBox,
                secretIndex = secretIndex,
            )
        }
        save(ctx, list)
        BackupFlow.outdated(ctx)
    }

    /** An account from a backup file, with its secret sealed for this phone. */
    class Restored(val entry: BackupEntry, val secretBox: String, val secretIndex: Int)

    /** Add accounts from a backup, all in one save. One already here gets the backup's key and settings, and its sites too. */
    @Synchronized
    fun restore(ctx: Context, restored: List<Restored>) {
        val list = all(ctx).toMutableList()
        restored.forEach { r ->
            val a = r.entry.account
            val i = list.indexOfFirst { it.sameIdentity(a.issuer, a.account) }
            val old = list.getOrNull(i)
            val new = Account(
                old?.id ?: UUID.randomUUID().toString(), a.issuer, a.account, a.algorithm, a.digits.toInt(), a.period.toInt(),
                (old?.sites.orEmpty() + r.entry.sites).distinct(), r.secretBox, old?.lastUsed.orEmpty(), r.secretIndex,
                r.entry.displayName ?: old?.displayName,
            )
            if (old != null) list[i] = new else list += new
        }
        save(ctx, list)
    }

    @Synchronized
    fun link(ctx: Context, id: String, site: String) =
        save(ctx, all(ctx).map { if (it.id == id && site !in it.sites) it.copy(sites = it.sites + site) else it })

    /** Blank `displayName` goes back to the site's own name. */
    @Synchronized
    fun rename(ctx: Context, id: String, displayName: String) = save(
        ctx,
        all(ctx).map { if (it.id == id) it.copy(displayName = displayName.trim().ifBlank { null }) else it },
    )

    /** After re-sealing a box with a new key: point every account that shared it at the new one. */
    @Synchronized
    fun replaceBox(ctx: Context, oldBox: String, newBox: String) =
        save(ctx, all(ctx).map { if (it.secretBox == oldBox) it.copy(secretBox = newBox) else it })

    @Synchronized
    fun markUsed(ctx: Context, id: String, site: String) = save(
        ctx,
        all(ctx).map { if (it.id == id) it.copy(lastUsed = it.lastUsed + (site to System.currentTimeMillis())) else it },
    )

    @Synchronized
    fun unlinkAll(ctx: Context, id: String) =
        save(ctx, all(ctx).map { if (it.id == id) it.copy(sites = emptyList(), lastUsed = emptyMap()) else it })

    @Synchronized
    fun remove(ctx: Context, id: String) = save(ctx, all(ctx).filterNot { it.id == id })
}
