package dev.rune

import android.animation.ValueAnimator
import android.app.Activity
import android.content.Context
import android.content.res.Configuration
import android.content.res.Resources
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView

/**
 * Opt-in launch splash helper for [RuneActivity].
 *
 * Activated only when the activity manifest sets `dev.rune.splash` meta-data to `"banner"` or a
 * `@drawable/...` resource ID, or when a [RuneActivity] subclass overrides
 * [RuneActivity.createSplashView]. Hosts [RuneView] and the splash overlay inside a [FrameLayout]
 * and dismisses the splash automatically when [RuneView.onFirstFrame] fires (150 ms alpha fade-out
 * followed by `removeView`, or immediate `removeView` when `ANIMATOR_DURATION_SCALE == 0f`).
 */
internal object RuneSplash {

    const val FADE_DURATION_MS: Long = 150L
    const val VALUE_BANNER: String = "banner"

    private const val DARK_BG_COLOR: Int = 0xFF121212.toInt()
    private const val LIGHT_BG_COLOR: Int = 0xFFFFFFFF.toInt()
    private const val DARK_TEXT_COLOR: Int = 0xFFEAEAEA.toInt()
    private const val LIGHT_TEXT_COLOR: Int = 0xFF1A1A1A.toInt()
    private const val ICON_SIZE_DP: Float = 72f
    private const val LABEL_TOP_MARGIN_DP: Float = 16f
    private const val LABEL_TEXT_SIZE_SP: Float = 18f

    fun createFromMetaData(activity: Activity, metaData: Bundle?): View? {
        if (metaData == null || !metaData.containsKey(RuneActivity.META_SPLASH)) {
            return null
        }
        val resId = metaData.getInt(RuneActivity.META_SPLASH, 0)
        if (resId != 0) {
            return createDrawableSplash(activity, resId)
        }
        val value = metaData.getString(RuneActivity.META_SPLASH)?.trim()
        if (value.equals(VALUE_BANNER, ignoreCase = true)) {
            return createBannerSplash(activity)
        }
        return null
    }

    private fun createDrawableSplash(activity: Activity, resId: Int): View? {
        val drawable = try {
            activity.getDrawable(resId)
        } catch (_: Resources.NotFoundException) {
            null
        } ?: return null
        return ImageView(activity).apply {
            setImageDrawable(drawable)
            scaleType = ImageView.ScaleType.CENTER_INSIDE
            setBackgroundColor(resolveBackgroundColor(activity))
            isClickable = false
            isFocusable = false
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        }
    }

    private fun createBannerSplash(activity: Activity): View {
        val dark = isNightMode(activity)
        val container = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            setBackgroundColor(resolveBackgroundColor(activity))
            isClickable = false
            isFocusable = false
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        }
        val pm = activity.packageManager
        val appInfo = activity.applicationInfo
        val iconPx = dpToPx(activity, ICON_SIZE_DP)
        val iconView = ImageView(activity).apply {
            setImageDrawable(pm.getApplicationIcon(appInfo))
            scaleType = ImageView.ScaleType.FIT_CENTER
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        }
        container.addView(iconView, LinearLayout.LayoutParams(iconPx, iconPx))

        val label = pm.getApplicationLabel(appInfo)?.toString()?.trim()
        if (!label.isNullOrEmpty()) {
            val textView = TextView(activity).apply {
                text = label
                setTextSize(TypedValue.COMPLEX_UNIT_SP, LABEL_TEXT_SIZE_SP)
                setTextColor(if (dark) DARK_TEXT_COLOR else LIGHT_TEXT_COLOR)
                gravity = Gravity.CENTER
                importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
            }
            val lp = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply {
                topMargin = dpToPx(activity, LABEL_TOP_MARGIN_DP)
            }
            container.addView(textView, lp)
        }
        return container
    }

    fun wrapWithSplash(activity: Activity, runeView: RuneView, splashView: View): FrameLayout {
        val container = FrameLayout(activity)
        val fill = FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT,
            ViewGroup.LayoutParams.MATCH_PARENT,
        )
        container.addView(runeView, fill)
        if (!runeView.hasPresentedFirstFrame) {
            container.addView(splashView, FrameLayout.LayoutParams(fill))
            runeView.onFirstFrameInternal = {
                dismissSplash(activity, container, splashView)
            }
        }
        return container
    }

    fun dismissSplash(context: Context, container: ViewGroup, splashView: View) {
        if (splashView.parent !== container) return
        if (!shouldAnimate(context)) {
            container.removeView(splashView)
            return
        }
        splashView.animate()
            .alpha(0f)
            .setDuration(FADE_DURATION_MS)
            .withEndAction {
                if (splashView.parent === container) {
                    container.removeView(splashView)
                }
            }
            .start()
    }

    fun shouldAnimate(context: Context): Boolean {
        val scale = try {
            Settings.Global.getFloat(
                context.contentResolver,
                Settings.Global.ANIMATOR_DURATION_SCALE,
                1f,
            )
        } catch (_: Throwable) {
            1f
        }
        if (scale == 0f) {
            return false
        }
        if (Build.VERSION.SDK_INT >= 26 && !ValueAnimator.areAnimatorsEnabled()) {
            return false
        }
        return true
    }

    private fun isNightMode(context: Context): Boolean {
        return (context.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) ==
            Configuration.UI_MODE_NIGHT_YES
    }

    private fun resolveBackgroundColor(activity: Activity): Int {
        val typed = TypedValue()
        if (activity.theme.resolveAttribute(android.R.attr.windowBackground, typed, true) &&
            typed.type in TypedValue.TYPE_FIRST_COLOR_INT..TypedValue.TYPE_LAST_COLOR_INT
        ) {
            return typed.data
        }
        return if (isNightMode(activity)) DARK_BG_COLOR else LIGHT_BG_COLOR
    }

    private fun dpToPx(context: Context, dp: Float): Int {
        return TypedValue.applyDimension(
            TypedValue.COMPLEX_UNIT_DIP,
            dp,
            context.resources.displayMetrics,
        ).toInt()
    }
}
