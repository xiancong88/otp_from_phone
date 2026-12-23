package com.otpfromphone.bluetooth

import android.os.Handler
import android.os.Looper
import android.view.LayoutInflater
import android.view.View
import android.view.WindowManager
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import androidx.appcompat.app.AppCompatActivity
import androidx.biometric.BiometricPrompt
import com.google.android.material.button.MaterialButton
import com.google.android.material.color.MaterialColors
import uniffi.otp_from_phone_ffi.totpCode

/**
 * The main screen's accounts, grouped by site (sites A to Z, then accounts not linked to a site
 * yet), accounts A to Z within each group. An account linked to several sites shows under each.
 *
 * Locked by default: names only. "Show codes" takes one fingerprint and shows every current code
 * with a countdown; tap a code to copy it. The secrets stay in memory only while the codes are on
 * screen: leaving the screen, "Hide codes" or [AUTO_LOCK_MS] without a copy locks again and wipes
 * them. Screenshots are blocked while unlocked.
 */
class CodesList(
    private val activity: AppCompatActivity,
    private val container: LinearLayout,
    private val unlockButton: MaterialButton,
    private val searchBox: View,
    private val onManage: (Account) -> Unit,
) {
    companion object {
        private const val AUTO_LOCK_MS = 120_000L
        private const val TICK_MS = 250L
        private const val WARN_MS = 5_000L
        /** Show the search box from this many accounts. */
        private const val SEARCH_FROM = 5
    }

    private class Row(val account: Account, val code: TextView, val ring: CountdownRing)

    private class Current(val code: String, val validUntil: Long)

    private val main = Handler(Looper.getMainLooper())
    private val inflater = LayoutInflater.from(activity)
    private var accounts = emptyList<Account>()
    private var query = ""
    private val rows = mutableListOf<Row>()
    /** Account id -> secret, while unlocked. */
    private val secrets = HashMap<String, ByteArray>()
    private val current = HashMap<String, Current>()
    private var unlocking = false

    private val unlocked get() = secrets.isNotEmpty()

    private val tick = object : Runnable {
        override fun run() {
            updateCodes()
            if (unlocked) main.postDelayed(this, TICK_MS)
        }
    }
    private val autoLock = Runnable { lock() }

    init {
        unlockButton.setOnClickListener { if (unlocked) lock() else unlock() }
    }

    fun show(list: List<Account>) {
        accounts = list
        // Deleted accounts: wipe their secrets now.
        val ids = list.map { it.id }.toSet()
        secrets.keys.filter { it !in ids }.forEach { secrets.remove(it)?.fill(0); current.remove(it) }
        if (secrets.isEmpty()) lock()
        searchBox.visibility = if (list.size >= SEARCH_FROM) View.VISIBLE else View.GONE
        unlockButton.visibility = if (list.isEmpty()) View.GONE else View.VISIBLE
        render()
    }

    fun search(text: String) {
        query = text.trim()
        render()
    }

    /** Groups in display order: (site or null for "not linked", accounts). */
    private fun groups(): List<Pair<String?, List<Account>>> {
        val q = query.lowercase()
        fun matches(a: Account, site: String?) = q.isEmpty() ||
            listOfNotNull(site, a.displayName, a.issuer, a.name).any { it.lowercase().contains(q) }
        val byLabel = compareBy<Account, String>(String.CASE_INSENSITIVE_ORDER) { it.label }
        val sites = accounts.flatMap { it.sites }.distinct().sortedWith(String.CASE_INSENSITIVE_ORDER)
        val linked = sites.map { site -> site to accounts.filter { site in it.sites && matches(it, site) }.sortedWith(byLabel) }
        val unlinked = null to accounts.filter { it.sites.isEmpty() && matches(it, null) }.sortedWith(byLabel)
        return (linked + unlinked).filter { it.second.isNotEmpty() }
    }

    private fun render() {
        container.removeAllViews()
        rows.clear()
        val groups = groups()
        if (groups.isEmpty() && accounts.isNotEmpty()) {
            container.addView(message("No accounts match \"$query\"."))
            return
        }
        groups.forEach { (site, list) ->
            val header = inflater.inflate(R.layout.item_site_header, container, false)
            Icons.bindSite(header, site)
            header.findViewById<TextView>(R.id.title).text = site ?: "Not linked to a site yet"
            container.addView(header)
            list.forEach { a -> container.addView(row(a)) }
        }
        updateCodes()
    }

    private fun row(a: Account): View {
        val v = inflater.inflate(R.layout.item_code, container, false)
        val title = a.displayName ?: a.issuer.ifBlank { a.name.ifBlank { "Unnamed account" } }
        v.findViewById<TextView>(R.id.title).text = title
        v.findViewById<TextView>(R.id.subtitle).apply {
            text = a.name.takeIf { it.isNotBlank() && it != title } ?: ""
            visibility = if (text.isEmpty()) View.GONE else View.VISIBLE
        }
        val r = Row(a, v.findViewById(R.id.code), v.findViewById(R.id.ring))
        rows += r
        v.setOnClickListener { if (secrets.containsKey(a.id)) copy(a) else unlock() }
        v.setOnLongClickListener { onManage(a); true }
        v.findViewById<View>(R.id.more).setOnClickListener { onManage(a) }
        return v
    }

    private fun message(text: String) = TextView(activity).apply {
        val pad = (16 * resources.displayMetrics.density).toInt()
        setPadding(pad, pad, pad, pad)
        setTextColor(MaterialColors.getColor(container, com.google.android.material.R.attr.colorOnSurfaceVariant))
        this.text = text
    }

    private fun updateCodes() {
        val now = System.currentTimeMillis()
        val primary = MaterialColors.getColor(container, com.google.android.material.R.attr.colorPrimary)
        val error = MaterialColors.getColor(container, com.google.android.material.R.attr.colorError)
        val onSurface = MaterialColors.getColor(container, com.google.android.material.R.attr.colorOnSurface)
        val muted = MaterialColors.getColor(container, com.google.android.material.R.attr.colorOnSurfaceVariant)
        val track = MaterialColors.getColor(container, com.google.android.material.R.attr.colorSurfaceVariant)
        rows.forEach { r ->
            val a = r.account
            val secret = secrets[a.id]
            if (secret == null) {
                r.code.text = dots(a.digits)
                r.code.setTextColor(muted)
                r.ring.visibility = View.INVISIBLE
                return@forEach
            }
            val c = current[a.id]?.takeIf { now < it.validUntil } ?: runCatching {
                val t = totpCode(secret, a.algorithm, a.digits.toUInt(), a.period.toUInt(), now.toULong())
                Current(t.code, t.validUntilMs.toLong()).also { current[a.id] = it }
            }.getOrNull() ?: return@forEach
            val left = c.validUntil - now
            val ending = left < WARN_MS
            r.code.text = grouped(c.code)
            r.code.setTextColor(if (ending) error else onSurface)
            r.ring.visibility = View.VISIBLE
            r.ring.set(left / (a.period * 1000f), if (ending) error else primary, track)
        }
    }

    private fun unlock() {
        if (unlocking || accounts.isEmpty()) return
        unlocking = true
        Unlock(
            activity,
            title = "Show codes",
            onDone = { opened ->
                unlocking = false
                secrets.values.forEach { it.fill(0) }
                secrets.clear()
                secrets.putAll(opened)
                current.clear()
                if (secrets.isEmpty()) return@Unlock
                activity.window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
                unlockButton.text = "Hide codes"
                main.removeCallbacks(tick)
                main.post(tick)
                restartAutoLock()
                UiLog.d("codes shown (${secrets.size} account(s))")
            },
            onFail = { code, msg ->
                unlocking = false
                val cancelled = code == BiometricPrompt.ERROR_USER_CANCELED ||
                    code == BiometricPrompt.ERROR_NEGATIVE_BUTTON || code == BiometricPrompt.ERROR_CANCELED
                if (!cancelled) Toast.makeText(activity, msg, Toast.LENGTH_LONG).show()
            },
        ).start(accounts)
    }

    /** Wipe the secrets and show dots again. Safe to call any time. */
    fun lock() {
        main.removeCallbacks(tick)
        main.removeCallbacks(autoLock)
        val was = unlocked
        secrets.values.forEach { it.fill(0) }
        secrets.clear()
        current.clear()
        unlockButton.text = "Show codes"
        if (was) {
            activity.window.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
            updateCodes()
        }
    }

    private fun restartAutoLock() {
        main.removeCallbacks(autoLock)
        main.postDelayed(autoLock, AUTO_LOCK_MS)
    }

    private fun copy(a: Account) {
        val c = current[a.id] ?: return
        CodeClipboard.copy(activity, c.code, a.issuer.ifBlank { a.label })
        restartAutoLock()
    }

    private fun dots(digits: Int): String = grouped("•".repeat(digits))

    /** "123456" -> "123 456", "12345678" -> "1234 5678". */
    private fun grouped(code: String): String {
        val half = (code.length + 1) / 2
        return if (code.length >= 6) code.substring(0, half) + " " + code.substring(half) else code
    }
}
