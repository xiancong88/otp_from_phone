package com.otpfromphone.bluetooth

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.ColorStateList
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import android.view.View
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import androidx.activity.enableEdgeToEdge
import androidx.appcompat.app.AppCompatActivity
import androidx.core.content.ContextCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import com.android.billingclient.api.ProductDetails
import com.google.android.material.button.MaterialButton
import com.google.android.material.dialog.MaterialAlertDialogBuilder
import com.google.android.material.textfield.TextInputEditText
import com.google.mlkit.vision.barcode.common.Barcode
import com.google.mlkit.vision.codescanner.GmsBarcodeScannerOptions
import com.google.mlkit.vision.codescanner.GmsBarcodeScanning
import uniffi.otp_from_phone_ffi.MigrationBatch
import uniffi.otp_from_phone_ffi.OtpAccount
import uniffi.otp_from_phone_ffi.accountFromKey
import uniffi.otp_from_phone_ffi.parseMigration
import uniffi.otp_from_phone_ffi.parseOffer
import uniffi.otp_from_phone_ffi.parseOtpauth
import uniffi.otp_from_phone_ffi.websitesFor

/** Accounts, paired computers, settings, support, and (hidden by default) the timestamped log. */
class MainActivity : AppCompatActivity() {

    private lateinit var statusDot: View
    private lateinit var statusText: TextView
    private lateinit var statusDetail: TextView
    private lateinit var accountsList: LinearLayout
    private lateinit var computersText: TextView
    private lateinit var logView: TextView
    private lateinit var tipJar: TipJar
    private lateinit var codes: CodesList
    private lateinit var backup: BackupFlow

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        setContentView(R.layout.activity_main)
        // Draw behind the system bars, but keep content clear of them (and of display cutouts).
        ViewCompat.setOnApplyWindowInsetsListener(findViewById(R.id.root)) { v, insets ->
            val bars = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
            v.setPadding(bars.left, bars.top, bars.right, bars.bottom)
            insets
        }

        statusDot = findViewById(R.id.statusDot)
        statusText = findViewById(R.id.statusText)
        statusDetail = findViewById(R.id.statusDetail)
        accountsList = findViewById(R.id.accountsList)
        computersText = findViewById(R.id.computersText)
        logView = findViewById(R.id.log)
        codes = CodesList(this, accountsList, findViewById(R.id.unlockCodes), findViewById(R.id.searchBox), ::manage)
        findViewById<TextInputEditText>(R.id.searchInput).addTextChangedListener(object : android.text.TextWatcher {
            override fun afterTextChanged(s: android.text.Editable?) = codes.search(s?.toString() ?: "")
            override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) {}
            override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) {}
        })

        findViewById<View>(R.id.addScan).setOnClickListener { scanQr() }
        findViewById<View>(R.id.addKey).setOnClickListener { addByKey() }
        backup = BackupFlow(this, ::refreshAccounts)
        findViewById<View>(R.id.backUp).setOnClickListener { codes.lock(); backup.backUp() }
        findViewById<View>(R.id.restore).setOnClickListener { codes.lock(); backup.restore() }
        findViewById<View>(R.id.exportAccounts).setOnClickListener { codes.lock(); ExportFlow(this).start() }
        findViewById<View>(R.id.pair).setOnClickListener { scanQr() }
        findViewById<View>(R.id.forget).setOnClickListener { confirmForgetAll() }

        val pasteBox = findViewById<View>(R.id.pasteBox)
        findViewById<View>(R.id.pasteToggle).setOnClickListener {
            it.visibility = View.GONE
            pasteBox.visibility = View.VISIBLE
        }
        val pasteInput = findViewById<TextInputEditText>(R.id.pasteInput)
        findViewById<View>(R.id.pastePair).setOnClickListener { confirmAndPair(pasteInput.text.toString().trim()) }

        findViewById<View>(R.id.battery).setOnClickListener {
            startActivity(Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS))
        }
        findViewById<View>(R.id.fsi).apply {
            if (Build.VERSION.SDK_INT >= 34) {
                setOnClickListener {
                    startActivity(
                        Intent(Settings.ACTION_MANAGE_APP_USE_FULL_SCREEN_INTENT).setData(Uri.parse("package:$packageName"))
                    )
                }
            } else {
                isEnabled = false
                alpha = 0.5f
            }
        }

        val logToggle = findViewById<MaterialButton>(R.id.logToggle)
        logToggle.setOnClickListener {
            val show = logView.visibility != View.VISIBLE
            logView.visibility = if (show) View.VISIBLE else View.GONE
            logToggle.text = if (show) "Hide log" else "Show log"
        }
        UiLog.snapshot().forEach { logView.append(it + "\n") }
        UiLog.listener = { line ->
            runOnUiThread {
                logView.append(line + "\n")
                refreshStatus()
            }
        }

        ensurePermissionsThenStart()
        tipJar = TipJar(this, ::showTips, ::thankForTip, ::tipPending).also { it.start() }
    }

    override fun onResume() {
        super.onResume()
        refreshStatus()
        refreshAccounts()
    }

    /** Leaving the screen hides the codes and wipes their secrets. */
    override fun onStop() {
        codes.lock()
        super.onStop()
    }

    override fun onDestroy() {
        tipJar.end()
        UiLog.listener = null
        super.onDestroy()
    }

    private fun dialog() = MaterialAlertDialogBuilder(this)

    private fun toast(msg: String, long: Boolean = false) =
        Toast.makeText(this, msg, if (long) Toast.LENGTH_LONG else Toast.LENGTH_SHORT).show()

    // ---- status --------------------------------------------------------------------------

    private fun refreshStatus() {
        val service = GattService.instance
        val keys = Vault.pairedHelpers(this)
        statusText.text = service?.status ?: "Starting…"
        statusDetail.text = when {
            keys.isEmpty() -> "Not paired with a computer yet."
            keys.size == 1 -> "Paired with 1 computer."
            else -> "Paired with ${keys.size} computers."
        }
        val color = when (service?.health) {
            GattService.Health.CONNECTED -> R.color.status_ok
            GattService.Health.PROBLEM, null -> R.color.status_bad
            else -> R.color.status_wait
        }
        // Without full-screen alerts a request can't wake a phone whose screen is off (Android 14+
        // ignores other ways for apps to turn the screen on), so say so prominently.
        val fsiOff = Build.VERSION.SDK_INT >= 34 &&
            !getSystemService(android.app.NotificationManager::class.java).canUseFullScreenIntent()
        findViewById<TextView>(R.id.fsiState).text = when {
            Build.VERSION.SDK_INT < 34 -> "Requests can wake the screen."
            fsiOff -> "Off: requests can't wake the screen when it's off. Tap to allow."
            else -> "On: requests wake the screen when it's off."
        }
        if (fsiOff) {
            statusDetail.text = "${statusDetail.text}\nTurn on Full-screen alerts (Phone settings) so requests can wake the screen."
        }
        statusDot.backgroundTintList = ColorStateList.valueOf(
            ContextCompat.getColor(this, if (fsiOff && color == R.color.status_ok) R.color.status_wait else color)
        )
        computersText.text = if (keys.isEmpty()) {
            "No computer paired yet. On your computer, open the extension's setup page and click \"Pair a phone\"."
        } else {
            keys.joinToString("\n") { "Computer ${Vault.fingerprint(it)}" }
        }
    }

    private fun confirmForgetAll() {
        dialog()
            .setTitle("Forget all paired computers?")
            .setMessage("They won't be able to request codes until you pair them again.")
            .setNegativeButton("Cancel", null)
            .setPositiveButton("Forget") { _, _ ->
                Vault.clearHelpers(this)
                GattService.instance?.reloadPairedHelpers()
                refreshStatus()
            }
            .show()
    }

    // ---- support (tip jar) ---------------------------------------------------------------

    private fun showTips(products: List<ProductDetails>) {
        val box = findViewById<LinearLayout>(R.id.tipButtons)
        box.removeAllViews()
        products.forEach { p ->
            val price = p.oneTimePurchaseOfferDetails?.formattedPrice ?: return@forEach
            box.addView(MaterialButton(this, null, com.google.android.material.R.attr.materialButtonOutlinedStyle).apply {
                text = "${p.name}  ·  $price"
                setOnClickListener { tipJar.buy(p) }
            })
        }
        findViewById<View>(R.id.supportSection).visibility = View.VISIBLE
    }

    private fun thankForTip() {
        dialog()
            .setTitle("Thank you!")
            .setMessage("Your tip helps keep OTP from phone free, with no ads.")
            .setPositiveButton("OK", null)
            .show()
    }

    private fun tipPending() = toast("Thanks! Your tip goes through once the payment completes.", long = true)

    // ---- accounts ------------------------------------------------------------------------

    private fun refreshAccounts() {
        val list = runCatching { Accounts.all(this) }.getOrElse {
            UiLog.d("cannot read accounts: ${it.message}")
            emptyList()
        }
        listOf(R.id.exportAccounts, R.id.backUp, R.id.backupState).forEach {
            findViewById<View>(it).visibility = if (list.isEmpty()) View.GONE else View.VISIBLE
        }
        findViewById<TextView>(R.id.backupState).text = BackupFlow.state(this)
        codes.show(list)
        if (list.isEmpty()) {
            accountsList.removeAllViews()
            val pad = (16 * resources.displayMetrics.density).toInt()
            accountsList.addView(TextView(this).apply {
                setPadding(pad, pad, pad, pad)
                setTextColor(statusDetail.currentTextColor)
                text = "No accounts yet. When a site offers two-factor sign-in with an authenticator app, " +
                    "tap Scan QR code and scan the code it shows.\n\nMoving from Google Authenticator? There, tap " +
                    "Transfer accounts, then Export, and scan its codes from a second device.\n\n" +
                    "Have a backup from this app? Tap Restore backup."
            })
            return
        }
        Icons.prune(this, list.flatMap { it.sites })
    }

    private fun manage(a: Account) {
        val actions = mutableListOf<Pair<String, () -> Unit>>()
        actions += "Rename" to { rename(a) }
        actions += "Link to a site…" to { linkToSite(a) }
        if (a.sites.isNotEmpty()) {
            actions += "Unlink from ${a.sites.joinToString()}" to { Accounts.unlinkAll(this, a.id); refreshAccounts() }
        }
        actions += "Delete account" to { confirmDelete(a) }
        dialog()
            .setTitle(a.label)
            .setItems(actions.map { it.first }.toTypedArray()) { _, which -> actions[which].second() }
            .setNegativeButton("Close", null)
            .show()
    }

    private fun textDialog(
        title: String, hint: String, value: String, message: String?,
        cancel: String = "Cancel", onCancel: () -> Unit = {}, onOk: (String) -> Unit,
    ) {
        val layout = com.google.android.material.textfield.TextInputLayout(this).apply { this.hint = hint }
        val input = TextInputEditText(layout.context).apply { setText(value); setSelection(value.length) }
        layout.addView(input)
        val pad = (24 * resources.displayMetrics.density).toInt()
        val frame = android.widget.FrameLayout(this).apply { setPadding(pad, pad / 3, pad, 0); addView(layout) }
        val d = dialog().setTitle(title).setView(frame).setNegativeButton(cancel) { _, _ -> onCancel() }
            .setPositiveButton("Save") { _, _ -> onOk(input.text.toString()) }
        message?.let { d.setMessage(it) }
        d.show()
    }

    private fun rename(a: Account) {
        val original = labelOf(a.issuer, a.name)
        textDialog("Rename", "Name", a.label, "Leave empty to go back to \"$original\".") { name ->
            Accounts.rename(this, a.id, name)
            refreshAccounts()
        }
    }

    /**
     * The website of an account whose service the app doesn't know, or another one for any account.
     * The user types the address: a request from the computer never asks to link the site it came from
     * (see ApproveActivity).
     */
    private fun linkToSite(a: Account, cancel: String = "Cancel", next: () -> Unit = {}) {
        textDialog(
            "Which website is ${a.label} for?", "Website, e.g. github.com",
            if (a.sites.isEmpty()) websitesFor(a.issuer).firstOrNull() ?: "" else "",
            "Your computer gets this account's codes only on its linked websites. Type the address you know, " +
                "not one from a message or a page you're unsure about.",
            cancel, onCancel = next,
        ) { input ->
            val text = input.trim().lowercase()
            val site = uniffi.otp_from_phone_ffi.registrableDomain(if ("://" in text) text else "https://$text")
            if (site == null) {
                toast("\"$input\" isn't a website address", long = true)
                linkToSite(a, cancel, next)
            } else {
                Accounts.link(this, a.id, site)
                toast("Linked to $site")
                refreshAccounts()
                next()
            }
        }
    }

    /**
     * Accounts just saved: link those of services the app knows to their main website, as the user
     * agreed when adding them. Returns those it doesn't know. (A replaced account keeps its sites.)
     */
    private fun linkKnown(saved: List<OtpAccount>): List<Account> {
        val new = saved.mapNotNull { Accounts.find(this, it.issuer, it.account) }.filter { it.sites.isEmpty() }
        return new.filter { a ->
            val site = websitesFor(a.issuer).firstOrNull()
            site?.let { Accounts.link(this, a.id, it) }
            site == null
        }
    }

    /** Ask for the website of each of these accounts in turn. */
    private fun linkEach(accounts: List<Account>) {
        val a = accounts.firstOrNull() ?: return
        linkToSite(a, cancel = if (accounts.size > 1) "Skip" else "Later") { linkEach(accounts.drop(1)) }
    }

    private fun confirmDelete(a: Account) {
        dialog()
            .setTitle("Delete ${a.label}?")
            .setMessage("To add it again you'll need the site's QR code or setup key. Make sure you have another way to sign in.")
            .setNegativeButton("Cancel", null)
            .setPositiveButton("Delete") { _, _ -> Accounts.remove(this, a.id); refreshAccounts() }
            .show()
    }

    private fun addByKey() {
        val form = layoutInflater.inflate(R.layout.dialog_add_key, null)
        val issuer = form.findViewById<TextInputEditText>(R.id.issuerInput)
        val name = form.findViewById<TextInputEditText>(R.id.nameInput)
        val key = form.findViewById<TextInputEditText>(R.id.keyInput)
        dialog()
            .setTitle("Enter setup key")
            .setMessage("Use this when the site offers \"can't scan the code?\" and shows a key instead.")
            .setView(form)
            .setNegativeButton("Cancel", null)
            .setPositiveButton("Next") { _, _ ->
                val acc = try {
                    accountFromKey(issuer.text.toString(), name.text.toString(), key.text.toString())
                } catch (e: Exception) {
                    toast(e.words ?: "Not a valid setup key", long = true)
                    return@setPositiveButton
                }
                if (acc.issuer.isBlank()) {
                    acc.secret.fill(0)
                    toast("Enter the site or service name", long = true)
                    return@setPositiveButton
                }
                confirmAdd(acc)
            }
            .show()
    }

    private fun confirmAdd(acc: OtpAccount) {
        if (!Biometric.available(this)) {
            acc.secret.fill(0)
            dialog()
                .setTitle("Fingerprint needed")
                .setMessage("Accounts are protected by your fingerprint. Set one up in your phone's settings first.")
                .setPositiveButton("OK", null)
                .show()
            return
        }
        val label = labelOf(acc.issuer, acc.account)
        val existing = Accounts.find(this, acc.issuer, acc.account)
        val site = websitesFor(acc.issuer).firstOrNull()
        dialog()
            .setTitle(if (existing != null) "Replace $label?" else "Add $label?")
            .setMessage(
                if (existing != null) "This phone already has $label. Replace it if you set up two-factor again on the site. It keeps its linked sites."
                else if (site != null) "Its codes will be sent only to $site. You can change that later with ⋮ next to the account."
                else "Next, you'll enter the website it's for."
            )
            .setOnCancelListener { acc.secret.fill(0) }
            .setNegativeButton("Cancel") { _, _ -> acc.secret.fill(0) }
            .setPositiveButton(if (existing != null) "Replace" else "Add") { _, _ -> saveAccount(acc, label) }
            .show()
    }

    private fun saveAccount(acc: OtpAccount, label: String) {
        Biometric.confirm(
            this,
            title = "Save account",
            subtitle = label,
            description = "Confirm with your fingerprint to store it securely on this phone.",
            negative = "Cancel",
            onSuccess = {
                try {
                    val box = SecretBox.seal(acc.secret)
                    Accounts.upsert(this, acc.issuer, acc.account, acc.algorithm, acc.digits.toInt(), acc.period.toInt(), box)
                    UiLog.d("account saved: $label")
                    toast("Saved $label")
                    linkEach(linkKnown(listOf(acc)))
                } catch (e: Exception) {
                    toast("Couldn't save: ${e.message}", long = true)
                } finally {
                    acc.secret.fill(0)
                    refreshAccounts()
                }
            },
            onError = { _, msg ->
                acc.secret.fill(0)
                toast("Not saved: $msg")
            },
        )
    }

    // ---- importing from Google Authenticator ---------------------------------------------

    /** One export QR code: pick which accounts to import, then save them with one fingerprint. */
    private fun importBatch(b: MigrationBatch) {
        val part = if (b.size > 1u) " (${b.index + 1u} of ${b.size})" else ""
        val wipeAll = { b.accounts.forEach { it.secret.fill(0) } }
        if (b.accounts.isEmpty()) {
            dialog()
                .setTitle("Nothing to import$part")
                .setMessage(if (b.skipped.isEmpty()) "This code has no accounts." else "Not supported:\n" + b.skipped.joinToString("\n"))
                .setPositiveButton("OK", null)
                .show()
            return
        }
        if (!Biometric.available(this)) {
            wipeAll()
            dialog()
                .setTitle("Fingerprint needed")
                .setMessage("Accounts are protected by your fingerprint. Set one up in your phone's settings first.")
                .setPositiveButton("OK", null)
                .show()
            return
        }
        val labels = b.accounts.map { a ->
            val label = labelOf(a.issuer, a.account)
            val site = websitesFor(a.issuer).firstOrNull()
            when {
                Accounts.find(this, a.issuer, a.account) != null -> "$label  (replaces the saved one)"
                site != null -> "$label  →  $site"
                else -> label
            }
        }
        checklist(this, "Import accounts$part", labels, "Import", onCancel = wipeAll) { checked ->
            val chosen = b.accounts.filterIndexed { i, _ -> checked[i] }
            b.accounts.filterIndexed { i, _ -> !checked[i] }.forEach { it.secret.fill(0) }
            if (chosen.isNotEmpty()) saveBatch(chosen, b)
        }
    }

    private fun saveBatch(chosen: List<OtpAccount>, b: MigrationBatch) {
        val wipe = { chosen.forEach { it.secret.fill(0) } }
        val n = chosen.size
        Biometric.confirm(
            this,
            title = if (n == 1) "Save 1 account" else "Save $n accounts",
            subtitle = null,
            description = "Confirm with your fingerprint to store them securely on this phone.",
            negative = "Cancel",
            onSuccess = {
                try {
                    val packed = SecretBox.pack(chosen.map { it.secret })
                    val box = try {
                        SecretBox.seal(packed)
                    } finally {
                        packed.fill(0)
                    }
                    chosen.forEachIndexed { i, a ->
                        Accounts.upsert(this, a.issuer, a.account, a.algorithm, a.digits.toInt(), a.period.toInt(), box, i)
                    }
                    UiLog.d("imported $n account(s) from a Google Authenticator export")
                    afterImport(n, b, linkKnown(chosen))
                } catch (e: Exception) {
                    toast("Couldn't save: ${e.message}", long = true)
                } finally {
                    wipe()
                    refreshAccounts()
                }
            },
            onError = { _, msg ->
                wipe()
                toast("Not saved: $msg")
            },
        )
    }

    /** `unknown`: the accounts whose website the app doesn't know. */
    private fun afterImport(n: Int, b: MigrationBatch, unknown: List<Account>) {
        val more = b.index + 1u < b.size
        val lines = mutableListOf(if (n == 1) "Imported 1 account." else "Imported $n accounts.")
        if (unknown.isNotEmpty()) {
            lines += "\nThe app doesn't know the website of ${unknown.joinToString { it.label }}. Your computer can " +
                "get those codes once you've entered it: now, or later with ⋮ next to the account, then \"Link to a site…\"."
        }
        if (b.skipped.isNotEmpty()) lines += "\nNot supported:\n" + b.skipped.joinToString("\n")
        val d = dialog().setTitle("Done").setMessage(lines.joinToString("\n"))
        if (unknown.isNotEmpty()) d.setNeutralButton("Enter websites") { _, _ -> linkEach(unknown) }
        if (more) {
            d.setNegativeButton("Later", null)
                .setPositiveButton("Scan code ${b.index + 2u} of ${b.size}") { _, _ -> scanQr() }
        } else {
            d.setPositiveButton("OK", null)
        }
        d.show()
    }

    // ---- scanning and pairing ------------------------------------------------------------

    /** One scanner for both kinds of QR code: an account (otpauth://) or a computer (otp-from-phone://pair). */
    private fun scanQr() {
        val options = GmsBarcodeScannerOptions.Builder().setBarcodeFormats(Barcode.FORMAT_QR_CODE).build()
        GmsBarcodeScanning.getClient(this, options).startScan()
            .addOnSuccessListener { b -> b.rawValue?.let { route(it.trim()) } }
            .addOnFailureListener { UiLog.d("QR scan failed: ${it.message}") }
    }

    private fun route(raw: String) {
        when {
            raw.startsWith("otpauth://", ignoreCase = true) -> {
                val acc = try {
                    parseOtpauth(raw)
                } catch (e: Exception) {
                    toast(e.words ?: "Not a valid account code", long = true)
                    return
                }
                confirmAdd(acc)
            }
            raw.startsWith("otpauth-migration://", ignoreCase = true) -> {
                val batch = try {
                    parseMigration(raw)
                } catch (e: Exception) {
                    toast(e.words ?: "Not a valid export code", long = true)
                    return
                }
                importBatch(batch)
            }
            raw.startsWith("otp-from-phone://", ignoreCase = true) -> confirmAndPair(raw)
            else -> toast("That QR code isn't an account or a pairing code.", long = true)
        }
    }

    private fun confirmAndPair(uri: String) {
        val info = try {
            parseOffer(uri)
        } catch (e: Exception) {
            toast("Not a valid pairing code", long = true)
            UiLog.d("rejected pairing link: ${e.message}")
            return
        }
        dialog()
            .setTitle("Pair with \"${info.name}\"?")
            .setMessage("Only continue if this code is on your own computer's screen right now. A computer you pair can request codes (you still approve each one with your fingerprint).")
            .setNegativeButton("Cancel", null)
            .setPositiveButton("Pair") { _, _ ->
                val service = GattService.instance
                val err = if (service == null) "the background service is not running" else service.beginPairing(uri)
                toast(err ?: "Pairing… your computer connects in a few seconds.", long = true)
            }
            .show()
    }

    // ---- permissions / service -----------------------------------------------------------

    private fun ensurePermissionsThenStart() {
        val needed = buildList {
            add(Manifest.permission.BLUETOOTH_CONNECT)
            add(Manifest.permission.BLUETOOTH_ADVERTISE)
            if (Build.VERSION.SDK_INT >= 33) add(Manifest.permission.POST_NOTIFICATIONS)
        }.filter { checkSelfPermission(it) != PackageManager.PERMISSION_GRANTED }
        if (needed.isEmpty()) startService() else requestPermissions(needed.toTypedArray(), 1)
    }

    override fun onRequestPermissionsResult(code: Int, perms: Array<out String>, results: IntArray) {
        super.onRequestPermissionsResult(code, perms, results)
        if (results.all { it == PackageManager.PERMISSION_GRANTED }) startService()
        else {
            UiLog.d("permissions denied: ${perms.zip(results.toList()).filter { it.second != 0 }.map { it.first }}")
            dialog()
                .setTitle("Permissions needed")
                .setMessage("The app needs Nearby devices (Bluetooth) to talk to your computer, and Notifications to ask you to approve each code. You can allow them in the app's settings.")
                .setNegativeButton("Not now", null)
                .setPositiveButton("Open settings") { _, _ ->
                    startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS).setData(Uri.parse("package:$packageName")))
                }
                .show()
        }
    }

    private fun startService() = startForegroundService(Intent(this, GattService::class.java))
}
