package dev.rune

import android.content.ClipDescription
import android.content.ContentProvider
import android.content.ContentValues
import android.content.Context
import android.content.pm.PackageManager
import android.content.pm.ProviderInfo
import android.database.Cursor
import android.database.MatrixCursor
import android.net.Uri
import android.os.Build
import android.os.ParcelFileDescriptor
import android.provider.OpenableColumns
import android.webkit.MimeTypeMap
import java.io.File
import java.io.FileNotFoundException
import java.io.IOException
import java.security.SecureRandom
import java.util.Locale

/**
 * Unexported read-only [ContentProvider] serving files shared via `Tx::share` on Android under
 * `content://<package>.rune.share/file/<token>/<displayName>`.
 *
 * Each registered file receives a fresh 128-bit random opaque token stored in a bounded FIFO table
 * ([MAX_ENTRIES]). Entries are intentionally kept past `onResume`/`onActivityResult` so target
 * apps (such as Gmail or Drive) can finish streaming uploads after the chooser closes.
 *
 * Apps that share files via `Tx::share` declare this provider in `AndroidManifest.xml` with
 * `android:exported="false"` and `android:grantUriPermissions="true"`. Apps that omit it can
 * still share text and URLs and receive `ShareError::Failed` when sharing files without crashing.
 */
class RuneShareProvider : ContentProvider() {

    override fun onCreate(): Boolean = true

    override fun getType(uri: Uri): String? = resolveEntry(uri)?.mime

    override fun getStreamTypes(uri: Uri, mimeTypeFilter: String): Array<String>? {
        val entry = resolveEntry(uri) ?: return null
        return if (ClipDescription.compareMimeTypes(entry.mime, mimeTypeFilter)) {
            arrayOf(entry.mime)
        } else {
            null
        }
    }

    override fun query(
        uri: Uri,
        projection: Array<out String>?,
        selection: String?,
        selectionArgs: Array<out String>?,
        sortOrder: String?,
    ): Cursor? {
        val entry = resolveEntry(uri) ?: return null
        val cols = if (projection != null && projection.isNotEmpty()) {
            projection
        } else {
            DEFAULT_PROJECTION
        }
        val cursor = MatrixCursor(cols, 1)
        val row = arrayOfNulls<Any>(cols.size)
        for (i in cols.indices) {
            row[i] = when (cols[i]) {
                OpenableColumns.DISPLAY_NAME -> entry.displayName
                OpenableColumns.SIZE -> entry.file.length()
                else -> null
            }
        }
        cursor.addRow(row)
        return cursor
    }

    @Throws(FileNotFoundException::class)
    override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
        if (mode != "r") {
            throw SecurityException("RuneShareProvider is read-only")
        }
        val entry = resolveEntry(uri)
            ?: throw FileNotFoundException("No shared file for $uri")
        if (!entry.file.isFile) {
            throw FileNotFoundException("Shared file missing for $uri")
        }
        return ParcelFileDescriptor.open(entry.file, ParcelFileDescriptor.MODE_READ_ONLY)
    }

    override fun insert(uri: Uri, values: ContentValues?): Uri? {
        throw UnsupportedOperationException("RuneShareProvider is read-only")
    }

    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?): Int {
        throw UnsupportedOperationException("RuneShareProvider is read-only")
    }

    override fun update(
        uri: Uri,
        values: ContentValues?,
        selection: String?,
        selectionArgs: Array<out String>?,
    ): Int {
        throw UnsupportedOperationException("RuneShareProvider is read-only")
    }

    private fun resolveEntry(uri: Uri): SharedEntry? {
        val ctx = context ?: return null
        if (uri.authority != authority(ctx)) return null
        val segments = uri.pathSegments
        if (segments.size != 3 || segments[0] != PATH_FILE) return null
        val token = segments[1]
        val displayName = segments[2]
        val entry = synchronized(lock) { entries[token] } ?: return null
        if (entry.displayName != displayName || !entry.file.isFile) return null
        return entry
    }

    internal data class RegisteredFile(
        val uri: Uri,
        val mime: String,
    )

    private class SharedEntry(
        val file: File,
        val displayName: String,
        val mime: String,
    )

    /** Isolated API 33+ helper so ART on API 26–32 never verifies `ComponentInfoFlags`. */
    private object Api33 {
        fun resolveProvider(pm: PackageManager, authority: String): ProviderInfo? {
            return pm.resolveContentProvider(authority, PackageManager.ComponentInfoFlags.of(0L))
        }
    }

    companion object {
        private const val AUTHORITY_SUFFIX = ".rune.share"
        private const val PATH_FILE = "file"
        private const val MAX_ENTRIES = 512
        private const val TOKEN_BYTES = 16
        private const val DEFAULT_MIME = "application/octet-stream"
        private val HEX_CHARS = "0123456789abcdef".toCharArray()
        private val DEFAULT_PROJECTION = arrayOf(
            OpenableColumns.DISPLAY_NAME,
            OpenableColumns.SIZE,
        )

        private val lock = Any()
        private val rng = SecureRandom()
        private val entries = LinkedHashMap<String, SharedEntry>()

        fun authority(context: Context): String = context.packageName + AUTHORITY_SUFFIX

        /** Generates a 128-bit cryptographically random 32-character lowercase hex token. */
        internal fun randomHexToken(): String {
            val bytes = ByteArray(TOKEN_BYTES)
            rng.nextBytes(bytes)
            val out = CharArray(TOKEN_BYTES * 2)
            for (i in 0 until TOKEN_BYTES) {
                val v = bytes[i].toInt() and 0xFF
                out[i * 2] = HEX_CHARS[v ushr 4]
                out[i * 2 + 1] = HEX_CHARS[v and 0x0F]
            }
            return String(out)
        }

        /**
         * Verifies the host manifest declares this provider for [authority] belonging to this
         * package, with `exported="false"` and `grantUriPermissions="true"`. Returns `null` when
         * usable, or a descriptive error string.
         */
        fun checkDeclared(context: Context): String? {
            val auth = authority(context)
            val info = if (Build.VERSION.SDK_INT >= 33) {
                Api33.resolveProvider(context.packageManager, auth)
            } else {
                @Suppress("DEPRECATION")
                context.packageManager.resolveContentProvider(auth, 0)
            }
            if (info == null || info.packageName != context.packageName) {
                return "share file provider ($auth) is not declared in AndroidManifest.xml"
            }
            if (info.exported) {
                return "share file provider ($auth) must set android:exported=\"false\""
            }
            if (!info.grantUriPermissions) {
                return "share file provider ($auth) must set android:grantUriPermissions=\"true\""
            }
            return null
        }

        /** Registers [path] under a fresh opaque token and returns its `content://` URI and MIME. */
        @Throws(IOException::class)
        internal fun registerFile(
            context: Context,
            path: String,
            displayName: String,
            mimeHint: String,
        ): RegisteredFile {
            val canonical = try {
                File(path).canonicalFile
            } catch (e: IOException) {
                throw IOException("cannot resolve shared file: ${e.message ?: path}", e)
            }
            if (!canonical.isFile || !canonical.canRead()) {
                throw IOException("shared file is not a readable regular file: $path")
            }
            val safeName = displayName.ifEmpty { "file" }
            val mime = resolveMime(safeName, mimeHint)
            val token = synchronized(lock) {
                var candidate = randomHexToken()
                while (entries.containsKey(candidate)) {
                    candidate = randomHexToken()
                }
                while (entries.size >= MAX_ENTRIES) {
                    val it = entries.entries.iterator()
                    if (!it.hasNext()) break
                    it.next()
                    it.remove()
                }
                entries[candidate] = SharedEntry(canonical, safeName, mime)
                candidate
            }
            val uri = Uri.Builder()
                .scheme("content")
                .authority(authority(context))
                .appendPath(PATH_FILE)
                .appendPath(token)
                .appendPath(safeName)
                .build()
            return RegisteredFile(uri, mime)
        }

        private fun resolveMime(displayName: String, mimeHint: String): String {
            if (mimeHint.isNotEmpty()) return mimeHint
            val dot = displayName.lastIndexOf('.')
            if (dot > 0 && dot + 1 < displayName.length) {
                val ext = displayName.substring(dot + 1).lowercase(Locale.ROOT)
                val mapped = MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext)
                if (!mapped.isNullOrEmpty()) return mapped
            }
            return DEFAULT_MIME
        }
    }
}
