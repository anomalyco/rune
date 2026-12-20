package dev.rune

import java.util.ArrayList
import java.util.HashMap
import java.util.HashSet

/**
 * Pure, framework-free intent planner, URI sanitizer, and session tracker backing Android's
 * native photo library picker (`Tx::pick_photos`).
 *
 * Kept strictly free of `android.*` imports so it compiles and executes directly on the JVM (via
 * `kotlinc` + `java`) in CI without `android.jar` or Gradle, while also being compiled into
 * `dev.rune` by `scripts/android-run.sh` and `rune android build`.
 *
 * Request-code allocation reuses [ShareRequestSlots] from `RuneShareState.kt`.
 */

internal const val PHOTO_FILTER_IMAGES: Int = 0
internal const val PHOTO_FILTER_VIDEOS: Int = 1
internal const val PHOTO_FILTER_IMAGES_AND_VIDEOS: Int = 2

internal const val ACTION_PICK_IMAGES: String = "android.provider.action.PICK_IMAGES"
internal const val EXTRA_PICK_IMAGES_MAX: String = "android.provider.extra.PICK_IMAGES_MAX"

/** String literal for API 35 `MediaStore.EXTRA_PICK_IMAGES_IN_ORDER` so `compileSdk = 34` compiles. */
internal const val EXTRA_PICK_IMAGES_IN_ORDER: String = "android.provider.extra.PICK_IMAGES_IN_ORDER"

internal const val ACTION_OPEN_DOCUMENT: String = "android.intent.action.OPEN_DOCUMENT"
internal const val CATEGORY_OPENABLE: String = "android.intent.category.OPENABLE"
internal const val DEFAULT_SYSTEM_PICK_IMAGES_MAX: Int = 100

internal data class PhotoIntentSpec(
    val action: String,
    val addOpenableCategory: Boolean,
    val mimeType: String?,
    val extraMimeTypes: List<String>,
    val allowMultiple: Boolean,
    val pickImagesMax: Int?,
    val pickImagesInOrder: Boolean,
)

internal fun isSystemPhotoPickerAvailable(sdkInt: Int, rExtVersion: Int): Boolean {
    return sdkInt >= 33 || (sdkInt >= 30 && rExtVersion >= 2)
}

internal fun supportsOrderedPhotoSelection(sdkInt: Int, rExtVersion: Int): Boolean {
    return sdkInt >= 35 || (sdkInt >= 30 && rExtVersion >= 9)
}

internal fun sanitizePhotoSelectionLimit(selectionLimit: Int): Int {
    return if (selectionLimit < 0) 1 else selectionLimit
}

/**
 * Plans the Android intent parameters for a photo pick request.
 *
 * `selectionLimit` encoding: `0` = unlimited (`None`), `1` = single (`Some(1)`), `n >= 2` = up to
 * `n` (`Some(n)`). Negative values are sanitized to `1`.
 *
 * On `ACTION_PICK_IMAGES`, AOSP `PhotoPickerActivity` rejects `EXTRA_PICK_IMAGES_MAX <= 1`,
 * `EXTRA_ALLOW_MULTIPLE`, and wildcard MIME type / `EXTRA_MIME_TYPES`, so single-select omits
 * `pickImagesMax` and mixed image+video selection leaves `mimeType` as `null`.
 */
internal fun planPhotoPickIntent(
    filter: Int,
    selectionLimit: Int,
    sdkInt: Int,
    rExtVersion: Int,
    systemMaxLimit: Int,
    forceOpenDocumentFallback: Boolean = false,
): PhotoIntentSpec {
    val limit = sanitizePhotoSelectionLimit(selectionLimit)
    val effectiveSystemMax = if (systemMaxLimit >= 2) systemMaxLimit else DEFAULT_SYSTEM_PICK_IMAGES_MAX
    if (!forceOpenDocumentFallback && isSystemPhotoPickerAvailable(sdkInt, rExtVersion)) {
        val mimeType = when (filter) {
            PHOTO_FILTER_IMAGES -> "image/*"
            PHOTO_FILTER_VIDEOS -> "video/*"
            else -> null
        }
        val pickImagesMax = when {
            limit == 1 -> null
            limit >= 2 -> minOf(limit, effectiveSystemMax)
            else -> effectiveSystemMax
        }
        return PhotoIntentSpec(
            action = ACTION_PICK_IMAGES,
            addOpenableCategory = false,
            mimeType = mimeType,
            extraMimeTypes = emptyList(),
            allowMultiple = false,
            pickImagesMax = pickImagesMax,
            pickImagesInOrder = pickImagesMax != null && supportsOrderedPhotoSelection(sdkInt, rExtVersion),
        )
    }
    val mimeType: String
    val extraMimeTypes: List<String>
    when (filter) {
        PHOTO_FILTER_IMAGES -> {
            mimeType = "image/*"
            extraMimeTypes = emptyList()
        }
        PHOTO_FILTER_VIDEOS -> {
            mimeType = "video/*"
            extraMimeTypes = emptyList()
        }
        else -> {
            mimeType = "*/*"
            extraMimeTypes = listOf("image/*", "video/*")
        }
    }
    return PhotoIntentSpec(
        action = ACTION_OPEN_DOCUMENT,
        addOpenableCategory = true,
        mimeType = mimeType,
        extraMimeTypes = extraMimeTypes,
        allowMultiple = limit != 1,
        pickImagesMax = null,
        pickImagesInOrder = false,
    )
}

internal fun isValidContentUri(uri: String): Boolean {
    if (!uri.startsWith("content://", ignoreCase = true) || uri.length <= 10) {
        return false
    }
    var hasAuthorityChar = false
    for (i in 10 until uri.length) {
        val ch = uri[i]
        if (ch.isISOControl() || ch.isWhitespace()) {
            return false
        }
        if (!hasAuthorityChar) {
            if (ch == '/' || ch == '?' || ch == '#') {
                return false
            }
            hasAuthorityChar = true
        }
    }
    return hasAuthorityChar
}

/**
 * Filters [rawUris] to valid `content://` URIs, preserves exact selection order while keeping the
 * first occurrence of any duplicate, and clamps to [selectionLimit] when `>= 1` (`0` = unlimited).
 */
internal fun normalizePickedPhotoUris(rawUris: List<String>, selectionLimit: Int): List<String> {
    val limit = sanitizePhotoSelectionLimit(selectionLimit)
    val seen = HashSet<String>(rawUris.size)
    val out = ArrayList<String>(rawUris.size)
    for (raw in rawUris) {
        val candidate = raw.trim()
        if (!isValidContentUri(candidate) || !seen.add(candidate)) {
            continue
        }
        out.add(candidate)
        if (limit >= 1 && out.size >= limit) {
            break
        }
    }
    return out
}

internal sealed class PhotoPickOutcome {
    data class Picked(val uris: List<String>) : PhotoPickOutcome()
    object Cancelled : PhotoPickOutcome()
    data class Error(val message: String) : PhotoPickOutcome()
}

internal data class PhotoPickDelivery<V : Any>(
    val requestId: Long,
    val view: V,
    val outcome: PhotoPickOutcome,
)

internal sealed class PhotoPickRebindResult<out V : Any> {
    object Done : PhotoPickRebindResult<Nothing>()
    object Active : PhotoPickRebindResult<Nothing>()
    class Flush<V : Any>(val delivery: PhotoPickDelivery<V>) : PhotoPickRebindResult<V>()
}

/**
 * Caller-synchronized lifecycle tracker for Android photo picker sessions.
 *
 * Mirrors [ShareSessionTracker]: enforces at-most-one active session per view identity (`===`),
 * at-most-once terminal delivery per `requestId`, and survival across configuration-change
 * detach/rebind (buffering any outcome arriving while detached until [rebind] flushes it).
 */
internal class PhotoPickSessionTracker<V : Any> {

    private class Entry<V : Any>(
        val requestId: Long,
        val selectionLimit: Int,
        var view: V?,
        var finished: Boolean = false,
        var buffered: PhotoPickOutcome? = null,
    )

    private val entries = HashMap<Long, Entry<V>>()

    fun isBusyFor(view: V, requestId: Long): Boolean {
        for (entry in entries.values) {
            if (!entry.finished && entry.requestId != requestId && entry.view === view) {
                return true
            }
        }
        return false
    }

    fun tryBegin(requestId: Long, view: V, selectionLimit: Int): Boolean {
        if (isBusyFor(view, requestId) || entries.containsKey(requestId)) {
            return false
        }
        entries[requestId] = Entry(
            requestId = requestId,
            selectionLimit = sanitizePhotoSelectionLimit(selectionLimit),
            view = view,
        )
        return true
    }

    fun selectionLimit(requestId: Long): Int? {
        val entry = entries[requestId] ?: return null
        return if (entry.finished) null else entry.selectionLimit
    }

    fun finish(requestId: Long, outcome: PhotoPickOutcome): PhotoPickDelivery<V>? {
        val entry = entries[requestId] ?: return null
        if (entry.finished) return null
        entry.finished = true
        val target = entry.view
        return if (target != null) {
            entries.remove(requestId)
            PhotoPickDelivery(requestId, target, outcome)
        } else {
            entry.buffered = outcome
            null
        }
    }

    fun detach(view: V): Long? {
        var detachedId: Long? = null
        for (entry in entries.values) {
            if (entry.view === view) {
                entry.view = null
                if (detachedId == null) {
                    detachedId = entry.requestId
                }
            }
        }
        return detachedId
    }

    fun rebind(requestId: Long, newView: V): PhotoPickRebindResult<V> {
        val entry = entries[requestId] ?: return PhotoPickRebindResult.Done
        entry.view = newView
        val pending = entry.buffered
        if (pending != null) {
            entry.buffered = null
            entries.remove(requestId)
            return PhotoPickRebindResult.Flush(PhotoPickDelivery(requestId, newView, pending))
        }
        return if (entry.finished) {
            entries.remove(requestId)
            PhotoPickRebindResult.Done
        } else {
            PhotoPickRebindResult.Active
        }
    }

    fun cancelForView(view: V): List<PhotoPickDelivery<V>> {
        val ids = ArrayList<Long>()
        for (entry in entries.values) {
            if (entry.view === view) {
                ids.add(entry.requestId)
            }
        }
        val out = ArrayList<PhotoPickDelivery<V>>(ids.size)
        for (id in ids) {
            finish(id, PhotoPickOutcome.Cancelled)?.let { out.add(it) }
        }
        return out
    }

    fun removeAllDetached(): List<Long> {
        val removed = ArrayList<Long>()
        val it = entries.values.iterator()
        while (it.hasNext()) {
            val entry = it.next()
            if (entry.view == null) {
                removed.add(entry.requestId)
                it.remove()
            }
        }
        return removed
    }

    fun hasPending(requestId: Long): Boolean = entries.containsKey(requestId)
}
