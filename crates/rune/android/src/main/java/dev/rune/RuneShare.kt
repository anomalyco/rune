package dev.rune

import android.app.Activity
import android.app.PendingIntent
import android.content.ActivityNotFoundException
import android.content.BroadcastReceiver
import android.content.ClipData
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import java.util.ArrayList
import java.util.HashMap

/**
 * AndroidX-free coordinator for `Tx::share` backed by `Intent.createChooser`, a one-shot
 * `EXTRA_CHOSEN_COMPONENT` broadcast receiver, and [RuneShareProvider] for local files.
 *
 * Pure session-lifecycle transitions (exclusivity, at-most-once delivery, settle-window survival,
 * and detach/rebind buffering) live in [ShareSessionTracker]. This object owns only the Android
 * platform resources (`BroadcastReceiver`, `PendingIntent`, main-looper settle timer) and protects
 * both with a single synchronized lock.
 */
internal object RuneShare {

    internal const val STATUS_CHOSEN: Int = 0
    internal const val STATUS_DISMISSED: Int = 1
    internal const val STATUS_FAILED: Int = 2
    internal const val STATUS_BUSY: Int = 3

    private const val SETTLE_DELAY_MS: Long = 120L
    private const val ACTION_PREFIX: String = ".rune.SHARE_CHOSEN."

    private class AndroidResources(
        val appContext: Context,
        val receiver: BroadcastReceiver?,
        val pendingIntent: PendingIntent?,
        var settleRunnable: Runnable? = null,
    )

    /** Isolated API 31+ helper so ART on API 26–30 never verifies `PendingIntent.FLAG_MUTABLE`. */
    private object Api31 {
        fun mutableFlag(): Int = PendingIntent.FLAG_MUTABLE
    }

    /** Isolated API 33+ helper so ART on API 26–32 never verifies API 33 receiver/parcelable APIs. */
    private object Api33 {
        fun registerReceiverNotExported(
            context: Context,
            receiver: BroadcastReceiver,
            filter: IntentFilter,
        ) {
            context.registerReceiver(receiver, filter, Context.RECEIVER_NOT_EXPORTED)
        }

        fun getChosenComponent(intent: Intent): ComponentName? {
            return intent.getParcelableExtra(Intent.EXTRA_CHOSEN_COMPONENT, ComponentName::class.java)
        }
    }

    private val lock = Any()
    private val mainHandler = Handler(Looper.getMainLooper())
    private val tracker = ShareSessionTracker<RuneView>()
    private val resources = HashMap<Long, AndroidResources>()

    fun start(
        view: RuneView,
        context: Context,
        requestId: Long,
        title: String?,
        text: String?,
        filePaths: Array<String>,
        fileNames: Array<String>,
        fileMimes: Array<String>,
        launcher: ((requestId: Long, intent: Intent) -> Unit)?,
        hostActivity: Activity?,
    ) {
        if (synchronized(lock) { tracker.isBusyFor(view, requestId) }) {
            deliverOnMain(view, requestId, STATUS_BUSY, null)
            return
        }

        val appContext = context.applicationContext
        val registered = ArrayList<RuneShareProvider.RegisteredFile>(filePaths.size)
        if (filePaths.isNotEmpty()) {
            if (fileNames.size != filePaths.size || fileMimes.size != filePaths.size) {
                deliverOnMain(view, requestId, STATUS_FAILED, "mismatched Android share file metadata arrays")
                return
            }
            RuneShareProvider.checkDeclared(appContext)?.let { err ->
                deliverOnMain(view, requestId, STATUS_FAILED, err)
                return
            }
            for (i in filePaths.indices) {
                try {
                    registered.add(
                        RuneShareProvider.registerFile(appContext, filePaths[i], fileNames[i], fileMimes[i]),
                    )
                } catch (e: Throwable) {
                    deliverOnMain(view, requestId, STATUS_FAILED, e.message ?: e.javaClass.simpleName)
                    return
                }
            }
        }

        val intentMime = when (registered.size) {
            0 -> "text/plain"
            1 -> registered[0].mime
            else -> {
                val first = registered[0].mime
                if (registered.all { it.mime == first }) first else "*/*"
            }
        }

        val target = if (registered.size >= 2) {
            Intent(Intent.ACTION_SEND_MULTIPLE).apply {
                val uris = ArrayList<Uri>(registered.size)
                for (entry in registered) {
                    uris.add(entry.uri)
                }
                putParcelableArrayListExtra(Intent.EXTRA_STREAM, uris)
            }
        } else {
            Intent(Intent.ACTION_SEND).apply {
                if (registered.size == 1) {
                    putExtra(Intent.EXTRA_STREAM, registered[0].uri)
                }
            }
        }
        target.type = intentMime
        if (!text.isNullOrEmpty()) {
            target.putExtra(Intent.EXTRA_TEXT, text)
        }
        if (!title.isNullOrEmpty()) {
            target.putExtra(Intent.EXTRA_SUBJECT, title)
            target.putExtra(Intent.EXTRA_TITLE, title)
        }
        if (registered.isNotEmpty()) {
            val clip = ClipData(
                title ?: "",
                arrayOf(intentMime),
                ClipData.Item(registered[0].uri),
            )
            for (i in 1 until registered.size) {
                clip.addItem(ClipData.Item(registered[i].uri))
            }
            target.clipData = clip
            target.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }

        if (launcher == null) {
            val chooser = Intent.createChooser(target, title)
            if (registered.isNotEmpty()) {
                chooser.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            val launchContext: Context = hostActivity ?: context
            if (hostActivity == null) {
                chooser.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            try {
                launchContext.startActivity(chooser)
                deliverOnMain(view, requestId, STATUS_DISMISSED, null)
            } catch (e: ActivityNotFoundException) {
                deliverOnMain(
                    view,
                    requestId,
                    STATUS_FAILED,
                    e.message ?: "no Android activity is available to handle sharing",
                )
            } catch (e: SecurityException) {
                deliverOnMain(
                    view,
                    requestId,
                    STATUS_FAILED,
                    e.message ?: "permission denied launching Android share sheet",
                )
            }
            return
        }

        val pkg = appContext.packageName
        val action = pkg + ACTION_PREFIX + RuneShareProvider.randomHexToken()
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(ctx: Context?, intent: Intent?) {
                val chosen = if (intent != null) extractChosenComponent(intent) else null
                if (chosen != null) {
                    finishAndDeliver(requestId, STATUS_CHOSEN, chosen.flattenToShortString())
                } else {
                    finishAndDeliver(requestId, STATUS_DISMISSED, null)
                }
            }
        }
        var registeredReceiver: BroadcastReceiver? = null
        var pendingIntent: PendingIntent? = null
        val chooser: Intent = try {
            val filter = IntentFilter(action)
            if (Build.VERSION.SDK_INT >= 33) {
                Api33.registerReceiverNotExported(appContext, receiver, filter)
            } else {
                @Suppress("UnspecifiedRegisterReceiverFlag")
                appContext.registerReceiver(receiver, filter)
            }
            registeredReceiver = receiver
            val callbackIntent = Intent(action).setPackage(pkg)
            var flags = PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_ONE_SHOT
            if (Build.VERSION.SDK_INT >= 31) {
                flags = flags or Api31.mutableFlag()
            }
            val piCode = (requestId xor (requestId ushr 32)).toInt()
            val pi = PendingIntent.getBroadcast(appContext, piCode, callbackIntent, flags)
            pendingIntent = pi
            Intent.createChooser(target, title, pi.intentSender)
        } catch (_: Throwable) {
            registeredReceiver?.let { r -> runCatching { appContext.unregisterReceiver(r) } }
            pendingIntent?.let { pi -> runCatching { pi.cancel() } }
            registeredReceiver = null
            pendingIntent = null
            Intent.createChooser(target, title)
        }
        if (registered.isNotEmpty()) {
            chooser.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        val began = synchronized(lock) {
            if (tracker.tryBegin(requestId, view)) {
                resources[requestId] = AndroidResources(appContext, registeredReceiver, pendingIntent)
                true
            } else {
                false
            }
        }
        if (!began) {
            registeredReceiver?.let { r -> runCatching { appContext.unregisterReceiver(r) } }
            pendingIntent?.let { pi -> runCatching { pi.cancel() } }
            deliverOnMain(view, requestId, STATUS_BUSY, null)
            return
        }
        try {
            launcher(requestId, chooser)
        } catch (t: Throwable) {
            finishAndDeliver(requestId, STATUS_FAILED, t.message ?: t.javaClass.simpleName)
        }
    }

    /**
     * Called when `Activity.onActivityResult` returns for a share chooser. Waits briefly
     * ([SETTLE_DELAY_MS]) when a chosen-component broadcast receiver is active so split-screen
     * `PendingIntent` broadcasts win before falling back to [STATUS_DISMISSED].
     *
     * Returns `true` when [requestId] matched an active session (still settling or just finished
     * inline), or `false` when no matching active session exists.
     */
    fun onActivityResult(requestId: Long): Boolean {
        var settle: Runnable? = null
        var immediateDismiss = false
        var active = true
        synchronized(lock) {
            when (tracker.onActivityResult(requestId)) {
                ShareActivityResultAction.IGNORE_DONE -> active = false
                ShareActivityResultAction.ALREADY_SETTLING -> active = true
                ShareActivityResultAction.START_SETTLE -> {
                    val res = resources[requestId]
                    if (res?.receiver == null) {
                        immediateDismiss = true
                    } else {
                        val r = Runnable {
                            finishAndDeliver(requestId, STATUS_DISMISSED, null)
                        }
                        res.settleRunnable = r
                        settle = r
                    }
                }
            }
        }
        if (immediateDismiss) {
            finishAndDeliver(requestId, STATUS_DISMISSED, null)
        } else {
            settle?.let { mainHandler.postDelayed(it, SETTLE_DELAY_MS) }
        }
        return active
    }

    /** Completes [requestId] from a host launcher or direct embedder delivery helper. */
    fun complete(view: RuneView, requestId: Long, status: Int, value: String?) {
        val hasSession = synchronized(lock) { tracker.hasPending(requestId) }
        if (hasSession) {
            finishAndDeliver(requestId, status, value)
        } else {
            deliverOnMain(view, requestId, status, value)
        }
    }

    /** Detaches [view] for configuration-change recreation without cancelling active sessions. */
    fun detachForView(view: RuneView) {
        synchronized(lock) {
            tracker.detach(view)
        }
    }

    /**
     * Rebinds a surviving session after configuration-change recreation and flushes any buffered
     * outcome immediately. Returns `true` if a session existed for [requestId], `false` otherwise.
     */
    fun rebind(requestId: Long, view: RuneView): Boolean {
        return when (val result = synchronized(lock) { tracker.rebind(requestId, view) }) {
            is ShareRebindResult.Done -> false
            is ShareRebindResult.Active -> true
            is ShareRebindResult.Flush -> {
                deliverOnMain(
                    result.delivery.view,
                    result.delivery.requestId,
                    result.delivery.outcome.status,
                    result.delivery.outcome.value,
                )
                true
            }
        }
    }

    /** Cancels and delivers [STATUS_DISMISSED] for every session still bound to [view] on destroy. */
    fun cancelForView(view: RuneView) {
        val toRelease = ArrayList<AndroidResources>()
        val deliveries = synchronized(lock) {
            val list = tracker.cancelForView(view, STATUS_DISMISSED)
            for (d in list) {
                resources.remove(d.requestId)?.let { toRelease.add(it) }
            }
            list
        }
        for (res in toRelease) {
            releaseResources(res)
        }
        for (d in deliveries) {
            deliverOnMain(d.view, d.requestId, d.outcome.status, d.outcome.value)
        }
    }

    /** Releases receivers, `PendingIntent`s, and timers for detached sessions when a parked host dies. */
    fun cancelAllDetached() {
        val toRelease = ArrayList<AndroidResources>()
        synchronized(lock) {
            for (id in tracker.removeAllDetached()) {
                resources.remove(id)?.let { toRelease.add(it) }
            }
        }
        for (res in toRelease) {
            releaseResources(res)
        }
    }

    private fun finishAndDeliver(requestId: Long, status: Int, value: String?) {
        var delivery: ShareDelivery<RuneView>? = null
        var res: AndroidResources? = null
        synchronized(lock) {
            if (!tracker.hasPending(requestId)) return
            delivery = tracker.finish(requestId, ShareOutcome(status, value))
            res = resources.remove(requestId)
        }
        res?.let { releaseResources(it) }
        delivery?.let { d -> deliverOnMain(d.view, d.requestId, d.outcome.status, d.outcome.value) }
    }

    private fun releaseResources(res: AndroidResources) {
        res.settleRunnable?.let { mainHandler.removeCallbacks(it) }
        res.receiver?.let { r -> runCatching { res.appContext.unregisterReceiver(r) } }
        res.pendingIntent?.let { pi -> runCatching { pi.cancel() } }
    }

    private fun extractChosenComponent(intent: Intent): ComponentName? {
        return if (Build.VERSION.SDK_INT >= 33) {
            Api33.getChosenComponent(intent)
        } else {
            @Suppress("DEPRECATION")
            intent.getParcelableExtra<ComponentName>(Intent.EXTRA_CHOSEN_COMPONENT)
        }
    }

    private fun deliverOnMain(view: RuneView, requestId: Long, status: Int, value: String?) {
        if (Looper.myLooper() === Looper.getMainLooper()) {
            view.dispatchShareResult(requestId, status, value)
        } else {
            mainHandler.post {
                view.dispatchShareResult(requestId, status, value)
            }
        }
    }
}
