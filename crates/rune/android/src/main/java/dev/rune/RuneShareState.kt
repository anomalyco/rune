package dev.rune

/**
 * Pure, framework-free state machines backing Android outgoing shares (`Tx::share`).
 *
 * Kept strictly free of `android.*` imports so it compiles and executes directly on the JVM (via
 * `kotlinc` + `java`) in CI without `android.jar` or Gradle, while also being compiled into
 * `dev.rune` by `scripts/android-run.sh` and `rune android build`.
 */

internal data class ShareOutcome(
    val status: Int,
    val value: String?,
)

internal data class ShareDelivery<V : Any>(
    val requestId: Long,
    val view: V,
    val outcome: ShareOutcome,
)

internal enum class ShareActivityResultAction {
    /** No active session matches `requestId` (already finished or unknown). */
    IGNORE_DONE,

    /** Session is already settling; keep waiting for its existing timer. */
    ALREADY_SETTLING,

    /** Arm the main-looper settle window before dismissing. */
    START_SETTLE,
}

internal sealed class ShareRebindResult<out V : Any> {
    /** No surviving or buffered session exists for `requestId`. */
    object Done : ShareRebindResult<Nothing>()

    /** Session is still active and now bound to the replacement view. */
    object Active : ShareRebindResult<Nothing>()

    /** Session completed while detached; flush [delivery] to the replacement view now. */
    class Flush<V : Any>(val delivery: ShareDelivery<V>) : ShareRebindResult<V>()
}

/**
 * Fixed-size rotating pool of `Activity.startActivityForResult` request codes.
 *
 * A code stays reserved until Android delivers `onActivityResult` for that code (or
 * `startActivityForResult` throws, or the activity is destroyed without a configuration change).
 * When every slot is still awaiting a result, [allocate] returns `null` rather than evicting an
 * outstanding code so a delayed `onActivityResult` can never collide with a newer chooser.
 */
internal class ShareRequestSlots(
    private val base: Int,
    private val count: Int,
) {
    private val reserved = HashMap<Int, Long>()
    private var nextOffset: Int = 0

    init {
        require(count > 0) { "count must be positive" }
    }

    fun contains(code: Int): Boolean = code in base until (base + count)

    fun allocate(requestId: Long): Int? {
        for (i in 0 until count) {
            val offset = (nextOffset + i) % count
            val candidate = base + offset
            if (!reserved.containsKey(candidate)) {
                nextOffset = (offset + 1) % count
                reserved[candidate] = requestId
                return candidate
            }
        }
        return null
    }

    fun release(code: Int): Long? = reserved.remove(code)

    fun isEmpty(): Boolean = reserved.isEmpty()

    fun snapshot(): HashMap<Int, Long> = HashMap(reserved)

    fun restore(saved: Map<Int, Long>) {
        reserved.clear()
        for ((code, requestId) in saved) {
            if (contains(code)) {
                reserved[code] = requestId
            }
        }
    }

    fun clear() {
        reserved.clear()
    }

    fun offset(): Int = nextOffset

    fun setOffset(v: Int) {
        val mod = v % count
        nextOffset = if (mod < 0) mod + count else mod
    }
}

/**
 * Caller-synchronized lifecycle tracker for Android share sessions.
 *
 * Enforces:
 * - At most one active (unfinished) session per view identity (`===`).
 * - At-most-once terminal delivery per `requestId`.
 * - Survival across configuration-change detach/rebind (including while settling), buffering any
 *   outcome that arrives while detached (`view == null`) until [rebind] flushes it.
 */
internal class ShareSessionTracker<V : Any> {

    private class Entry<V : Any>(
        val requestId: Long,
        var view: V?,
        var settling: Boolean = false,
        var finished: Boolean = false,
        var buffered: ShareOutcome? = null,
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

    fun tryBegin(requestId: Long, view: V): Boolean {
        if (isBusyFor(view, requestId) || entries.containsKey(requestId)) {
            return false
        }
        entries[requestId] = Entry(requestId = requestId, view = view)
        return true
    }

    fun onActivityResult(requestId: Long): ShareActivityResultAction {
        val entry = entries[requestId] ?: return ShareActivityResultAction.IGNORE_DONE
        if (entry.finished) return ShareActivityResultAction.IGNORE_DONE
        if (entry.settling) return ShareActivityResultAction.ALREADY_SETTLING
        entry.settling = true
        return ShareActivityResultAction.START_SETTLE
    }

    fun finish(requestId: Long, outcome: ShareOutcome): ShareDelivery<V>? {
        val entry = entries[requestId] ?: return null
        if (entry.finished) return null
        entry.finished = true
        entry.settling = false
        val target = entry.view
        return if (target != null) {
            entries.remove(requestId)
            ShareDelivery(requestId, target, outcome)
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

    fun rebind(requestId: Long, newView: V): ShareRebindResult<V> {
        val entry = entries[requestId] ?: return ShareRebindResult.Done
        entry.view = newView
        val pending = entry.buffered
        if (pending != null) {
            entry.buffered = null
            entries.remove(requestId)
            return ShareRebindResult.Flush(ShareDelivery(requestId, newView, pending))
        }
        return if (entry.finished) {
            entries.remove(requestId)
            ShareRebindResult.Done
        } else {
            ShareRebindResult.Active
        }
    }

    fun cancelForView(view: V, dismissedStatus: Int = 1): List<ShareDelivery<V>> {
        val ids = ArrayList<Long>()
        for (entry in entries.values) {
            if (entry.view === view) {
                ids.add(entry.requestId)
            }
        }
        val out = ArrayList<ShareDelivery<V>>(ids.size)
        val outcome = ShareOutcome(dismissedStatus, null)
        for (id in ids) {
            finish(id, outcome)?.let { out.add(it) }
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
