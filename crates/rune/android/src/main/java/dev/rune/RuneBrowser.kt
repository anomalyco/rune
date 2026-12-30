package dev.rune

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.ContextWrapper
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import java.util.Locale

/**
 * AndroidX-free Chrome Custom Tabs launcher and pending auth-session tracker for
 * `Tx::open_in_app_browser` and `Tx::open_auth`.
 *
 * Uses the standard Custom Tabs `Intent` wire contract (`Intent.ACTION_VIEW` with a `null`
 * `IBinder` under `android.support.customtabs.extra.SESSION`) and falls back to the user's default
 * browser when no installed browser exposes `android.support.customtabs.action.CustomTabsService`.
 */
internal object RuneBrowser {
    private const val EXTRA_SESSION = "android.support.customtabs.extra.SESSION"
    private const val ACTION_CUSTOM_TABS_CONNECTION =
        "android.support.customtabs.action.CustomTabsService"

    internal class PendingAuthSession(
        val requestId: Long,
        val callbackScheme: String,
        var paused: Boolean = false,
    )

    /**
     * Returns `true` when [url] starts with [expectedScheme] followed by `:` and a non-empty body
     * (ASCII case-insensitive).
     */
    fun matchesCallbackScheme(url: String?, expectedScheme: String): Boolean {
        if (url.isNullOrBlank() || expectedScheme.isEmpty()) return false
        val trimmed = url.trim()
        val colon = trimmed.indexOf(':')
        if (colon <= 0 || colon == trimmed.length - 1) return false
        val scheme = trimmed.substring(0, colon)
        return scheme.equals(expectedScheme, ignoreCase = true)
    }

    /**
     * Opens an `http://` or `https://` [url] in a Custom Tab (or the default browser as fallback).
     * Returns `null` on success, or a human-readable error message on failure.
     */
    fun openCustomTab(context: Context, url: String): String? {
        val uri = Uri.parse(url)
        val scheme = uri.scheme?.lowercase(Locale.ROOT)
        if (scheme != "http" && scheme != "https") {
            return "in-app browser only supports http and https links"
        }
        val intent = buildCustomTabIntent(context, uri)
        val activity = findActivity(context)
        if (activity == null) {
            intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        val launcher = activity ?: context
        return try {
            launcher.startActivity(intent)
            null
        } catch (_: ActivityNotFoundException) {
            if (intent.`package` != null) {
                intent.`package` = null
                try {
                    launcher.startActivity(intent)
                    null
                } catch (_: ActivityNotFoundException) {
                    "no browser opens this link"
                } catch (e: RuntimeException) {
                    e.message ?: e.javaClass.simpleName
                }
            } else {
                "no browser opens this link"
            }
        } catch (e: RuntimeException) {
            e.message ?: e.javaClass.simpleName
        }
    }

    private fun buildCustomTabIntent(context: Context, uri: Uri): Intent {
        val intent = Intent(Intent.ACTION_VIEW, uri)
        val extras = Bundle()
        extras.putBinder(EXTRA_SESSION, null)
        intent.putExtras(extras)
        val pkg = findCustomTabsPackage(context, uri)
        if (pkg != null) {
            intent.`package` = pkg
        }
        return intent
    }

    @Suppress("DEPRECATION")
    private fun findCustomTabsPackage(context: Context, uri: Uri): String? {
        val pm = context.packageManager
        val probe = Intent(Intent.ACTION_VIEW, uri)
        val defaultPkg = try {
            pm.resolveActivity(probe, 0)?.activityInfo?.packageName
        } catch (_: RuntimeException) {
            null
        }
        if (defaultPkg != null && supportsCustomTabs(context, defaultPkg)) {
            return defaultPkg
        }
        val resolved = try {
            pm.queryIntentActivities(probe, 0)
        } catch (_: RuntimeException) {
            emptyList()
        }
        for (info in resolved) {
            val pkg = info.activityInfo?.packageName ?: continue
            if (supportsCustomTabs(context, pkg)) {
                return pkg
            }
        }
        return null
    }

    @Suppress("DEPRECATION")
    private fun supportsCustomTabs(context: Context, packageName: String): Boolean {
        val serviceIntent = Intent(ACTION_CUSTOM_TABS_CONNECTION).setPackage(packageName)
        return try {
            context.packageManager.resolveService(serviceIntent, 0) != null
        } catch (_: RuntimeException) {
            false
        }
    }

    private fun findActivity(context: Context): Activity? {
        var cur: Context? = context
        while (cur is ContextWrapper) {
            if (cur is Activity) return cur
            cur = cur.baseContext
        }
        return null
    }
}
