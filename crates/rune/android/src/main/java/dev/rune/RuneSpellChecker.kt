package dev.rune

import android.content.Context
import android.view.textservice.SentenceSuggestionsInfo
import android.view.textservice.SpellCheckerSession
import android.view.textservice.SuggestionsInfo
import android.view.textservice.TextInfo
import android.view.textservice.TextServicesManager
import java.util.Locale

/**
 * Lazily managed Android [SpellCheckerSession] wrapper for [RuneView].
 *
 * Obtains [TextServicesManager] on first check and creates a [SpellCheckerSession] with
 * `referToSpellCheckerLanguageSettings = true`, gracefully returning `false` (no-op) when no
 * system spell checker service is installed or spell checking is disabled in system settings.
 *
 * Delivers asynchronous `getSentenceSuggestions` responses as flat UTF-16 `(offset, length)` span
 * arrays plus flattened replacement suggestions so Rust can convert UTF-16 spans safely to UTF-8
 * byte ranges and wake the active window.
 */
internal class RuneSpellChecker(
    private val context: Context,
    private val onResult: (
        requestId: Long,
        offsetsUtf16: IntArray,
        lengthsUtf16: IntArray,
        suggestionCounts: IntArray,
        flatSuggestions: Array<String>,
    ) -> Unit,
) {
    private val lock = Any()
    private var session: SpellCheckerSession? = null
    private var sessionUnavailable: Boolean = false
    private var closed: Boolean = false
    private var locale: Locale? = null
    private var sessionGeneration: Long = 0L
    private val pendingRequestIds = ArrayDeque<Long>()

    private fun createListener(
        expectedGeneration: Long,
    ): SpellCheckerSession.SpellCheckerSessionListener =
        object : SpellCheckerSession.SpellCheckerSessionListener {
            override fun onGetSuggestions(results: Array<out SuggestionsInfo>?) {
                // Sentence-level checking (`getSentenceSuggestions`) delivers via onGetSentenceSuggestions.
            }

            override fun onGetSentenceSuggestions(results: Array<out SentenceSuggestionsInfo>?) {
                handleSentenceSuggestions(expectedGeneration, results)
            }
        }

    private fun handleSentenceSuggestions(
        expectedGeneration: Long,
        results: Array<out SentenceSuggestionsInfo>?,
    ) {
        val ssi = results?.firstOrNull { it != null }
        val requestId = synchronized(lock) {
            if (closed || expectedGeneration != sessionGeneration) return
            resolveRequestIdLocked(ssi)
        } ?: return

        if (ssi == null) {
            onResult(requestId, IntArray(0), IntArray(0), IntArray(0), emptyArray())
            return
        }

        val total = ssi.suggestionsCount.coerceIn(0, MAX_SPANS)
        val offsets = ArrayList<Int>(total)
        val lengths = ArrayList<Int>(total)
        val counts = ArrayList<Int>(total)
        val flat = ArrayList<String>()

        for (i in 0 until total) {
            val info = ssi.getSuggestionsInfoAt(i) ?: continue
            val attrs = info.suggestionsAttributes
            val inDictionary = (attrs and SuggestionsInfo.RESULT_ATTR_IN_THE_DICTIONARY) != 0
            val looksLikeTypo = (attrs and SuggestionsInfo.RESULT_ATTR_LOOKS_LIKE_TYPO) != 0
            if (inDictionary || !looksLikeTypo) continue

            val offset = ssi.getOffsetAt(i)
            val length = ssi.getLengthAt(i)
            if (length <= 0) continue

            val rawCount = info.suggestionsCount
            var added = 0
            if (rawCount > 0) {
                val limit = rawCount.coerceAtMost(MAX_SUGGESTIONS_PER_SPAN)
                for (j in 0 until limit) {
                    val candidate = info.getSuggestionAt(j)
                    if (!candidate.isNullOrEmpty()) {
                        flat.add(candidate)
                        added += 1
                    }
                }
            }
            offsets.add(offset)
            lengths.add(length)
            counts.add(added)
        }

        onResult(
            requestId,
            offsets.toIntArray(),
            lengths.toIntArray(),
            counts.toIntArray(),
            flat.toTypedArray(),
        )
    }

    /**
     * Enqueues an asynchronous sentence-level spell check for [text].
     *
     * Returns `true` when dispatched to an active [SpellCheckerSession], or `false` when this
     * wrapper is closed or no system spell checker is installed or enabled.
     */
    fun check(requestId: Long, text: String, maxSuggestions: Int): Boolean {
        if (requestId <= 0L || text.isEmpty()) return false
        val limit = maxSuggestions.coerceIn(1, MAX_SUGGESTIONS_PER_SPAN)
        val cookie = (requestId and REQUEST_ID_PART_MASK).toInt()
        val seq = ((requestId ushr REQUEST_ID_PART_BITS) and REQUEST_ID_PART_MASK).toInt()
        val info = TextInfo(text, cookie, seq)

        synchronized(lock) {
            if (closed) return false
            val active = ensureSessionLocked() ?: return false
            while (pendingRequestIds.size >= MAX_PENDING) {
                pendingRequestIds.removeFirst()
            }
            pendingRequestIds.addLast(requestId)
            return try {
                active.getSentenceSuggestions(arrayOf(info), limit)
                true
            } catch (_: Throwable) {
                pendingRequestIds.remove(requestId)
                closeSessionQuietly(active)
                if (session === active) {
                    session = null
                    sessionGeneration += 1L
                    pendingRequestIds.clear()
                }
                false
            }
        }
    }

    /**
     * Updates the preferred [Locale] from a comma-separated BCP-47 tag list (matching
     * `RuneView.localeTags`). Resets any open [SpellCheckerSession] when the primary locale
     * changes so the next check reopens with the updated locale.
     */
    fun updateLocale(languageTags: String) {
        val primaryTag = languageTags
            .split(',')
            .map { it.trim() }
            .firstOrNull { it.isNotEmpty() }
        val nextLocale = primaryTag?.let { Locale.forLanguageTag(it) }
        val toClose: SpellCheckerSession? = synchronized(lock) {
            if (closed || nextLocale == locale) return
            locale = nextLocale
            sessionUnavailable = false
            sessionGeneration += 1L
            pendingRequestIds.clear()
            val old = session
            session = null
            old
        }
        closeSessionQuietly(toClose)
    }

    /**
     * Allows re-probing [TextServicesManager] on resume in case the user enabled a system spell
     * checker in Android Settings while the app was backgrounded.
     */
    fun onResume() {
        synchronized(lock) {
            if (!closed && sessionUnavailable) {
                sessionUnavailable = false
            }
        }
    }

    /**
     * Releases the active [SpellCheckerSession] when the hosting view detaches from its window
     * while leaving this wrapper reusable if the view re-attaches later.
     */
    fun releaseSession() {
        val toClose: SpellCheckerSession? = synchronized(lock) {
            sessionGeneration += 1L
            pendingRequestIds.clear()
            val old = session
            session = null
            old
        }
        closeSessionQuietly(toClose)
    }

    /** Permanently closes the [SpellCheckerSession] on Activity teardown or config detach. */
    fun close() {
        val toClose: SpellCheckerSession? = synchronized(lock) {
            closed = true
            sessionGeneration += 1L
            pendingRequestIds.clear()
            val old = session
            session = null
            old
        }
        closeSessionQuietly(toClose)
    }

    private fun ensureSessionLocked(): SpellCheckerSession? {
        if (closed || sessionUnavailable) return null
        val existing = session
        if (existing != null) {
            val disconnected = try {
                existing.isSessionDisconnected
            } catch (_: Throwable) {
                true
            }
            if (!disconnected) {
                return existing
            }
            session = null
            sessionGeneration += 1L
            pendingRequestIds.clear()
            closeSessionQuietly(existing)
        }

        val tsm = try {
            context.getSystemService(Context.TEXT_SERVICES_MANAGER_SERVICE) as? TextServicesManager
        } catch (_: Throwable) {
            null
        }
        if (tsm == null) {
            sessionUnavailable = true
            return null
        }

        val nextGeneration = sessionGeneration + 1L
        val created = try {
            tsm.newSpellCheckerSession(null, locale, createListener(nextGeneration), true)
        } catch (_: Throwable) {
            null
        }
        if (created == null) {
            sessionUnavailable = true
            return null
        }
        sessionGeneration = nextGeneration
        session = created
        return created
    }

    private fun resolveRequestIdLocked(ssi: SentenceSuggestionsInfo?): Long? {
        if (pendingRequestIds.isEmpty()) return null
        if (ssi != null) {
            val count = ssi.suggestionsCount.coerceIn(0, MAX_SPANS)
            for (i in 0 until count) {
                val info = ssi.getSuggestionsInfoAt(i) ?: continue
                val cookie = info.cookie
                val seq = info.sequence
                if (cookie != 0 || seq != 0) {
                    val candidate =
                        ((seq.toLong() and REQUEST_ID_PART_MASK) shl REQUEST_ID_PART_BITS) or
                            (cookie.toLong() and REQUEST_ID_PART_MASK)
                    val idx = pendingRequestIds.indexOf(candidate)
                    if (idx >= 0) {
                        pendingRequestIds.removeAt(idx)
                        return candidate
                    }
                    // Unknown, duplicate, evicted, or already-removed request ID: discard cleanly
                    // instead of misattributing this callback to the oldest pending request.
                    return null
                }
            }
        }
        // Only fall back to FIFO when the callback carries no cookie/sequence metadata at all
        // (for example, a null or empty SentenceSuggestionsInfo for clean text).
        return pendingRequestIds.removeFirst()
    }

    private fun closeSessionQuietly(target: SpellCheckerSession?) {
        if (target == null) return
        try {
            target.cancel()
        } catch (_: Throwable) {
            // Ignore IPC teardown races.
        }
        try {
            target.close()
        } catch (_: Throwable) {
            // Ignore IPC teardown races.
        }
    }

    companion object {
        private const val MAX_SPANS: Int = 512
        private const val MAX_SUGGESTIONS_PER_SPAN: Int = 5
        private const val MAX_PENDING: Int = 64
        private const val REQUEST_ID_PART_BITS: Int = 31
        private const val REQUEST_ID_PART_MASK: Long = 0x7FFF_FFFFL
    }
}