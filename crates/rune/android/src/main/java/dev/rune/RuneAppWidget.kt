package dev.rune

import android.appwidget.AppWidgetManager
import android.content.ComponentName
import android.content.Context
import android.content.Intent

/**
 * Process-wide helper for requesting Android home screen `AppWidget` refreshes from Rust.
 *
 * Constructed on the UI thread inside [RuneView] and cached across threads by Rust's Android
 * widget bridge so background tasks can trigger widget updates after writing an atomic snapshot
 * file without touching the UI thread or performing a background `FindClass`.
 */
class RuneAppWidget private constructor(private val appContext: Context) {

    /**
     * Broadcasts an explicit [AppWidgetManager.ACTION_APPWIDGET_UPDATE] intent for every active
     * widget instance hosted by [providerClass] (either a package-relative name such as
     * `".InboxWidgetProvider"` or a fully qualified class name).
     *
     * Returns `true` when at least one widget instance is pinned and the update broadcast was
     * dispatched, or `false` when no instances are active or the broadcast could not be sent.
     */
    fun requestUpdate(providerClass: String): Boolean {
        val component = resolveComponent(providerClass) ?: return false
        return try {
            val manager = AppWidgetManager.getInstance(appContext) ?: return false
            val ids = manager.getAppWidgetIds(component)
            if (ids == null || ids.isEmpty()) return false
            val intent = Intent(AppWidgetManager.ACTION_APPWIDGET_UPDATE).apply {
                setComponent(component)
                putExtra(AppWidgetManager.EXTRA_APPWIDGET_IDS, ids)
            }
            appContext.sendBroadcast(intent)
            true
        } catch (_: RuntimeException) {
            false
        }
    }

    /**
     * Calls [AppWidgetManager.notifyAppWidgetViewDataChanged] for collection views (such as
     * `ListView`, `GridView`, or `StackView`) identified by [viewId] across all active instances
     * of [providerClass].
     *
     * Returns `true` when at least one instance is active and Android accepted the notification.
     */
    fun notifyViewDataChanged(providerClass: String, viewId: Int): Boolean {
        if (viewId == 0) return false
        val component = resolveComponent(providerClass) ?: return false
        return try {
            val manager = AppWidgetManager.getInstance(appContext) ?: return false
            val ids = manager.getAppWidgetIds(component)
            if (ids == null || ids.isEmpty()) return false
            @Suppress("DEPRECATION")
            manager.notifyAppWidgetViewDataChanged(ids, viewId)
            true
        } catch (_: RuntimeException) {
            false
        }
    }

    private fun resolveComponent(providerClass: String): ComponentName? {
        if (providerClass.isEmpty() || providerClass == ".") return null
        val pkg = appContext.packageName
        if (pkg.isEmpty()) return null
        val fqcn = if (providerClass[0] == '.') pkg + providerClass else providerClass
        return ComponentName(pkg, fqcn)
    }

    companion object {
        @Volatile
        private var instance: RuneAppWidget? = null

        /** Returns the process-wide [RuneAppWidget] bound to `context.applicationContext`. */
        fun getOrCreate(context: Context): RuneAppWidget {
            instance?.let { return it }
            return synchronized(this) {
                instance ?: RuneAppWidget(context.applicationContext).also { instance = it }
            }
        }
    }
}
