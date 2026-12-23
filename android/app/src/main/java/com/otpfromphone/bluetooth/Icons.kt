package com.otpfromphone.bluetooth

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.view.View
import android.widget.ImageView
import android.widget.TextView
import java.io.File

/**
 * Site icons, one per registrable domain, sent by the browser extension from Chrome's favicon
 * cache. Display only (the codes list and the approval screen's account picker): never used to decide anything, and never shown on the
 * "new site" confirmation, where a look-alike site could borrow a real site's icon.
 *
 * Kept only for sites you approved a code for, so every stored icon belongs to one of your accounts.
 */
object Icons {
    private const val MAX_BYTES = 4096
    private const val MAX_PX = 64

    private fun dir(ctx: Context) = File(ctx.filesDir, "icons")

    private fun file(ctx: Context, site: String): File? {
        // Registrable domains only: letters, digits, dots and hyphens (punycode for the rest).
        if (!site.matches(Regex("[a-z0-9.-]{1,253}")) || site.startsWith(".")) return null
        return File(dir(ctx), "$site.png")
    }

    /** Store `png` for `site` if it decodes as a small image. */
    fun save(ctx: Context, site: String, png: ByteArray) {
        if (png.size > MAX_BYTES) return
        val f = file(ctx, site) ?: return
        val opts = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        BitmapFactory.decodeByteArray(png, 0, png.size, opts)
        if (opts.outWidth !in 1..MAX_PX || opts.outHeight !in 1..MAX_PX) return
        runCatching {
            dir(ctx).mkdirs()
            val tmp = File(dir(ctx), "$site.tmp")
            tmp.writeBytes(png)
            tmp.renameTo(f)
        }.onFailure { UiLog.d("icon for $site not saved: ${it.message}") }
    }

    fun get(ctx: Context, site: String): Bitmap? {
        val f = file(ctx, site)?.takeIf { it.isFile } ?: return null
        return runCatching { BitmapFactory.decodeFile(f.path) }.getOrNull()
    }

    /** The icon for an account: its first linked site that has one. */
    fun forAccount(ctx: Context, a: Account): Bitmap? = a.sites.firstNotNullOfOrNull { get(ctx, it) }

    /** Fill a row's avatar (`R.id.avatar` letter, `R.id.siteIcon` image) for an account. */
    fun bindAccount(row: View, a: Account) = bind(row, a.initial, forAccount(row.context, a))

    /** The same for a site's group header. */
    fun bindSite(row: View, site: String?) =
        bind(row, site?.firstOrNull()?.uppercaseChar() ?: '?', site?.let { get(row.context, it) })

    private fun bind(row: View, letter: Char, icon: Bitmap?) {
        row.findViewById<TextView>(R.id.avatar).text = letter.toString()
        row.findViewById<ImageView>(R.id.siteIcon).apply {
            setImageBitmap(icon)
            visibility = if (icon != null) View.VISIBLE else View.GONE
        }
    }

    /** Icons for sites no account uses any more. */
    fun prune(ctx: Context, keep: Collection<String>) {
        dir(ctx).listFiles()?.forEach { f ->
            if (f.name.removeSuffix(".png") !in keep) f.delete()
        }
    }
}
