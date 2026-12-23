package com.otpfromphone.bluetooth

import android.content.Context
import android.net.Uri
import android.provider.DocumentsContract
import android.text.InputType
import android.view.WindowManager
import android.widget.LinearLayout
import android.widget.TextView
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AlertDialog
import androidx.appcompat.app.AppCompatActivity
import com.google.android.material.dialog.MaterialAlertDialogBuilder
import com.google.android.material.textfield.TextInputEditText
import com.google.android.material.textfield.TextInputLayout
import uniffi.otp_from_phone_ffi.BackupEntry
import uniffi.otp_from_phone_ffi.OtpAccount
import uniffi.otp_from_phone_ffi.backupFileProblem
import uniffi.otp_from_phone_ffi.createBackup
import uniffi.otp_from_phone_ffi.openBackup
import uniffi.otp_from_phone_ffi.passphraseProblem
import java.text.DateFormat
import java.util.Date

/**
 * The encrypted backup: every account in one file, locked with a passphrase, saved wherever the user
 * chooses (Android's file picker: this phone, a USB stick, a cloud drive). The format and all the
 * cryptography are in Rust (`otp_from_phone_proto::backup`).
 *
 * Create it with the activity (in onCreate): file picker results have to be registered for by then.
 */
class BackupFlow(private val activity: AppCompatActivity, private val onChanged: () -> Unit) {

    companion object {
        private const val PREFS = "backup"
        private const val K_AT = "at"
        private const val K_OUTDATED = "outdated"
        /** Far more than any real backup: don't read a video someone picked by mistake. */
        private const val MAX_FILE = 4 * 1024 * 1024

        private fun prefs(ctx: Context) = ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

        /** An account was added or got a new key: the last backup doesn't have it. */
        fun outdated(ctx: Context) = prefs(ctx).edit().putBoolean(K_OUTDATED, true).apply()

        /** One line for the main screen. */
        fun state(ctx: Context): String {
            val at = prefs(ctx).getLong(K_AT, 0)
            val date = DateFormat.getDateInstance().format(Date(at))
            return when {
                at == 0L -> "No backup yet. If you lose this phone, you lose these codes."
                prefs(ctx).getBoolean(K_OUTDATED, false) -> "Accounts were added since the last backup ($date). Back up again."
                else -> "Last backup: $date."
            }
        }
    }

    /** The encrypted file, between making it and the user choosing where to save it. */
    private var file: ByteArray? = null

    private val saveAs = activity.registerForActivityResult(
        ActivityResultContracts.CreateDocument("application/octet-stream"),
    ) { uri -> save(uri) }

    private val pick = activity.registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri -> uri?.let(::read) }

    private fun dialog() = MaterialAlertDialogBuilder(activity)

    private fun tell(title: String, message: String) {
        dialog().setTitle(title).setMessage(message).setPositiveButton("OK", null).show()
    }

    // ---- backing up ----------------------------------------------------------------------

    fun backUp() {
        if (Accounts.all(activity).isEmpty()) return
        askPassphrase(
            title = "Choose a backup passphrase",
            message = "It locks the backup file, which holds all your accounts. You need it to restore them.\n\n" +
                "Nobody can recover it if you forget it. Write it down and keep it somewhere safe, not only on this phone.",
            new = true,
        ) { passphrase ->
            val accounts = Accounts.all(activity)
            Unlock(
                activity,
                title = "Back up accounts",
                onDone = { secrets -> encrypt(accounts, secrets, passphrase) },
                onFail = { _, msg -> tell("Not backed up", msg) },
            ).start(accounts)
        }
    }

    private fun encrypt(accounts: List<Account>, secrets: Map<String, ByteArray>, passphrase: String) {
        inBackground(
            "Encrypting…",
            work = {
                try {
                    val entries = accounts.map { a ->
                        val secret = checkNotNull(secrets[a.id]) { "${a.label} couldn't be unlocked" }
                        BackupEntry(
                            OtpAccount(a.issuer, a.name, secret, a.algorithm, a.digits.toUInt(), a.period.toUInt()),
                            a.sites, a.displayName,
                        )
                    }
                    createBackup(entries, passphrase)
                } finally {
                    secrets.values.forEach { it.fill(0) }
                }
            },
            onError = { tell("Not backed up", it) },
        ) {
            file = it
            saveAs.launch("OTP from phone %tF.otpbackup".format(Date()))
        }
    }

    private fun save(uri: Uri?) {
        val bytes = file
        file = null
        if (uri == null) return tell("Not backed up", "No place to save the file was chosen.")
        inBackground(
            "Saving…",
            work = {
                val files = activity.contentResolver
                try {
                    // Null if Android restarted the app while the picker was open.
                    checkNotNull(bytes) { "Android closed the app meanwhile. Please try again." }
                    files.openOutputStream(uri, "wt").use { checkNotNull(it) { "The file can't be written." }.write(bytes) }
                    // A backup that isn't there when needed is worse than none: check that it arrived.
                    val saved = files.openInputStream(uri).use { it?.readBytes() }
                    check(saved != null && saved.contentEquals(bytes)) { "The file wasn't saved completely." }
                } catch (e: Exception) {
                    runCatching { DocumentsContract.deleteDocument(files, uri) } // nothing usable: don't leave it
                    throw e
                }
            },
            onError = { tell("Not backed up", it) },
        ) {
            prefs(activity).edit().putLong(K_AT, System.currentTimeMillis()).putBoolean(K_OUTDATED, false).apply()
            UiLog.d("backup saved")
            tell(
                "Backup saved",
                "Keep a copy somewhere other than this phone, or it is lost with the phone. The passphrase is not in it.",
            )
            onChanged()
        }
    }

    // ---- restoring -----------------------------------------------------------------------

    fun restore() {
        if (!Biometric.available(activity)) {
            return tell("Fingerprint needed", "Accounts are protected by your fingerprint. Set one up in your phone's settings first.")
        }
        pick.launch(arrayOf("*/*")) // file managers don't know the type of .otpbackup files
    }

    private fun read(uri: Uri) = inBackground(
        "Reading…",
        work = {
            activity.contentResolver.openInputStream(uri).use { input ->
                val buffer = java.io.ByteArrayOutputStream()
                val chunk = ByteArray(64 * 1024)
                while (true) {
                    val n = checkNotNull(input) { "The file can't be read." }.read(chunk)
                    if (n < 0) break
                    buffer.write(chunk, 0, n)
                    check(buffer.size() <= MAX_FILE) { "That isn't a backup made by this app." }
                }
                buffer.toByteArray().also { file -> backupFileProblem(file)?.let { error(it.replaceFirstChar(Char::uppercase) + ".") } }
            }
        },
        onError = { tell("Can't restore", it) },
    ) { unlock(it, "Enter the passphrase you chose when you made this backup.") }

    private fun unlock(backup: ByteArray, message: String) {
        askPassphrase("Backup passphrase", message, new = false) { passphrase ->
            inBackground(
                "Opening…",
                work = { openBackup(backup, passphrase) },
                onError = { unlock(backup, "Couldn't open it: $it.") },
            ) { choose(it) }
        }
    }

    private fun choose(entries: List<BackupEntry>) {
        val wipe = { entries.forEach { it.account.secret.fill(0) } }
        if (entries.isEmpty()) return tell("Nothing to restore", "This backup has no accounts.")
        val saved = entries.map { Accounts.find(activity, it.account.issuer, it.account.account) != null }
        val labels = entries.mapIndexed { i, e ->
            val label = e.displayName ?: labelOf(e.account.issuer, e.account.account)
            if (saved[i]) "$label  (replaces the one on this phone)" else label
        }
        // Accounts already here start unticked: theirs may be newer than the backup's.
        checklist(activity, "Restore accounts", labels, "Restore", onCancel = wipe, ticked = { !saved[it] }) { checked ->
            val chosen = entries.filterIndexed { i, _ -> checked[i] }
            Biometric.confirm(
                activity,
                title = if (chosen.size == 1) "Restore 1 account" else "Restore ${chosen.size} accounts",
                subtitle = null,
                description = "Confirm with your fingerprint to store them securely on this phone.",
                negative = "Cancel",
                onSuccess = {
                    try {
                        store(chosen)
                        UiLog.d("restored ${chosen.size} account(s)")
                        tell("Restored", "New phone? Pair your computer again: a backup doesn't include paired computers.")
                    } catch (e: Exception) {
                        tell("Not restored", e.message ?: "Something went wrong.")
                    } finally {
                        wipe()
                        onChanged()
                    }
                },
                onError = { _, msg -> wipe(); tell("Not restored", msg.toString()) },
            )
        }
    }

    /** All or nothing: sealed first, then saved in one go. */
    private fun store(chosen: List<BackupEntry>) {
        // One box for all, as for an import; a key too long for that gets its own.
        val (packable, long) = chosen.partition { it.account.secret.size <= SecretBox.MAX_PACKED }
        val sealed = long.map { Accounts.Restored(it, SecretBox.seal(it.account.secret), -1) }.toMutableList()
        if (packable.isNotEmpty()) {
            val packed = SecretBox.pack(packable.map { it.account.secret })
            val box = try {
                SecretBox.seal(packed)
            } finally {
                packed.fill(0)
            }
            packable.forEachIndexed { i, e -> sealed += Accounts.Restored(e, box, i) }
        }
        Accounts.restore(activity, sealed)
    }

    // ---- helpers -------------------------------------------------------------------------

    /** Run `work` on its own thread behind a waiting dialog, then `onDone` or `onError` on the main thread. */
    private fun <T> inBackground(title: String, work: () -> T, onError: (String) -> Unit, onDone: (T) -> Unit) {
        val waiting = dialog().setTitle(title).setMessage("This takes a moment.").setCancelable(false).show()
        Thread {
            val result = runCatching(work)
            activity.runOnUiThread {
                if (activity.isDestroyed) return@runOnUiThread
                waiting.dismiss()
                result.fold(onDone) {
                    UiLog.d("${title.trimEnd('…')} failed: ${it.javaClass.simpleName}")
                    onError(it.words ?: "Something went wrong")
                }
            }
        }.start()
    }

    /** `new`: type it twice, and it has to be long enough. */
    private fun askPassphrase(title: String, message: String, new: Boolean, onOk: (String) -> Unit) {
        val pad = (24 * activity.resources.displayMetrics.density).toInt()
        val box = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(pad, pad / 3, pad, 0)
            addView(TextView(activity).apply { text = message; setPadding(0, 0, 0, pad / 2) })
        }
        fun field(hint: String): Pair<TextInputLayout, TextInputEditText> {
            val layout = TextInputLayout(activity).apply {
                this.hint = hint
                endIconMode = TextInputLayout.END_ICON_PASSWORD_TOGGLE
            }
            val input = TextInputEditText(layout.context).apply {
                inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
            }
            layout.addView(input)
            box.addView(layout)
            return layout to input
        }
        val (firstLayout, first) = field("Passphrase")
        val second = if (new) field("Type it again") else null
        val scroll = android.widget.ScrollView(activity).apply { addView(box) }
        val d = dialog().setTitle(title).setView(scroll).setNegativeButton("Cancel", null).setPositiveButton("Next", null).show()
        d.window?.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        // Set here, so a mistake doesn't close the dialog.
        d.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener {
            val passphrase = first.text.toString()
            val problem = if (new) passphraseProblem(passphrase) else null
            firstLayout.error = problem?.replaceFirstChar { it.uppercase() }
            second?.first?.error = if (problem == null && second?.second?.text.toString() != passphrase) "These don't match" else null
            if (firstLayout.error == null && second?.first?.error == null) {
                d.dismiss()
                onOk(passphrase)
            }
        }
    }
}
