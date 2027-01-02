package dev.rune

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Color
import android.os.Build
import android.os.Bundle
import android.util.Log
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.Window
import android.view.WindowManager
import android.widget.TextView
import android.window.BackEvent
import android.window.OnBackAnimationCallback
import android.window.OnBackInvokedCallback
import android.window.OnBackInvokedDispatcher

/**
 * Default [Activity] hosting a full-screen edge-to-edge [RuneView].
 *
 * Reads the Rust shared library name from activity manifest meta-data `dev.rune.lib_name`
 * (defaulting to `rune_app`), requests [Window.FEATURE_NO_TITLE] so no system action bar covers
 * the edge-to-edge surface even when an app omits a `NoActionBar` theme, configures
 * `SOFT_INPUT_ADJUST_NOTHING` so soft keyboards report [dev.rune.RuneView] IME overlap without
 * resizing the layout viewport, forwards dark mode, system font scale, and lifecycle events, and delegates Back
 * presses to Rune (as `Key::Escape`). When Back is unconsumed, task-root activities move to the
 * back (preserving app state across launcher re-entry) while non-root activities finish.
 *
 * Declare `android:hardwareAccelerated="false"` on the `<activity>` element in
 * `AndroidManifest.xml` (not on `<application>`). Because [RuneView] renders into its own
 * GPU-backed `SurfaceView` `ANativeWindow`, `ViewRootImpl` does not need `ThreadedRenderer`
 * (`hwui`), and disabling it on the activity avoids triple-buffering `ViewRootImpl`'s full-screen
 * `BLASTBufferQueue` during IME insets animations (Android allows enabling hardware acceleration
 * per [Window] at runtime, not disabling it). Omit this attribute when embedding hardware-only
 * Android views (`WebView`, `TextureView`, or map views) in the same activity window, or set
 * [WindowManager.LayoutParams.FLAG_HARDWARE_ACCELERATED] on a `Dialog`'s `window` before calling
 * `show()`.
 */
open class RuneActivity : Activity() {

    protected lateinit var runeView: RuneView
        private set

    private class RetainedInstance(
        val hostToken: Long,
        val pendingPickRequestId: Long?,
        val pendingPhotoPickRequestId: Long?,
        val pendingPhotoPickRequestCodes: HashMap<Int, Long>?,
        val nextPhotoPickCodeOffset: Int,
        val pendingShareRequestId: Long?,
        val pendingShareRequestCodes: HashMap<Int, Long>?,
        val nextShareCodeOffset: Int,
        val pendingCredentialId: Long?,
        val pendingAuthSession: RuneBrowser.PendingAuthSession?,
        val pendingPaymentId: Long?,
        val colorScheme: Int,
    )

    private var lastDark: Boolean = false
    private var lastFontScale: Float = 1f
    private var lastLocaleTags: String = ""
    private var retainedHostToken: Long = 0L
    private var backCallback: Any? = null
    private var renderErrorView: TextView? = null
    private var backGestureInterceptEnabled: Boolean = false
    private var pendingPickRequestId: Long? = null
    private var pendingPhotoPickRequestId: Long? = null
    private val photoPickSlots = ShareRequestSlots(REQUEST_CODE_PHOTO_PICK, REQUEST_CODE_PHOTO_PICK_COUNT)
    private var pendingShareRequestId: Long? = null
    private val shareRequestSlots = ShareRequestSlots(REQUEST_CODE_SHARE, REQUEST_CODE_SHARE_COUNT)
    private var pendingAuthSession: RuneBrowser.PendingAuthSession? = null
    private lateinit var userPresence: RuneUserPresence
    private lateinit var payment: RunePayment
    private lateinit var displayFeatures: RuneDisplayFeatures
    private var activityMetaDataLoaded: Boolean = false
    private var cachedActivityMetaData: Bundle? = null

    private fun activityMetaData(): Bundle? {
        if (!activityMetaDataLoaded) {
            @Suppress("DEPRECATION")
            val info = packageManager.getActivityInfo(componentName, PackageManager.GET_META_DATA)
            cachedActivityMetaData = info.metaData
            activityMetaDataLoaded = true
        }
        return cachedActivityMetaData
    }

    @Suppress("DEPRECATION")
    private fun takeRetainedInstance(): RetainedInstance? {
        return lastNonConfigurationInstance as? RetainedInstance
    }

    /** Override to supply the Rust cdylib name without manifest meta-data. */
    protected open fun nativeLibraryName(): String {
        return activityMetaData()?.getString(META_LIB_NAME) ?: DEFAULT_LIB_NAME
    }

    /**
     * Optional splash overlay displayed above [runeView] until [RuneView.onFirstFrame] fires.
     *
     * Returns `null` by default unless activity manifest meta-data `dev.rune.splash` is set to
     * `"banner"` or a `@drawable/...` resource ID. Override to supply a custom [View].
     */
    protected open fun createSplashView(): View? {
        return try {
            RuneSplash.createFromMetaData(this, activityMetaData())
        } catch (_: PackageManager.NameNotFoundException) {
            null
        }
    }

    private fun isDark(config: Configuration): Boolean {
        return (config.uiMode and Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES
    }

    private fun fontScale(config: Configuration): Float {
        val scale = config.fontScale
        return if (scale.isFinite() && scale > 0f) scale else 1f
    }

    private fun localeTags(config: Configuration): String {
        return RuneView.resolveLocaleTags(this, config)
    }

    @Suppress("DEPRECATION")
    private fun configureEdgeToEdge() {
        window.setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_NOTHING)
        if (Build.VERSION.SDK_INT >= 30) {
            window.setDecorFitsSystemWindows(false)
        } else {
            window.decorView.systemUiVisibility = (
                View.SYSTEM_UI_FLAG_LAYOUT_STABLE
                    or View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                    or View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION
                )
        }
        window.statusBarColor = Color.TRANSPARENT
        window.navigationBarColor = Color.TRANSPARENT
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        requestWindowFeature(Window.FEATURE_NO_TITLE)
        configureEdgeToEdge()
        lastDark = isDark(resources.configuration)
        lastFontScale = fontScale(resources.configuration)
        lastLocaleTags = localeTags(resources.configuration)
        val retained = takeRetainedInstance()
        val hostToken = retained?.hostToken ?: 0L
        pendingPickRequestId = retained?.pendingPickRequestId
        pendingPhotoPickRequestId = retained?.pendingPhotoPickRequestId
        retained?.pendingPhotoPickRequestCodes?.let { photoPickSlots.restore(it) }
        photoPickSlots.setOffset(retained?.nextPhotoPickCodeOffset ?: 0)
        pendingShareRequestId = retained?.pendingShareRequestId
        retained?.pendingShareRequestCodes?.let { shareRequestSlots.restore(it) }
        shareRequestSlots.setOffset(retained?.nextShareCodeOffset ?: 0)
        RuneView.stageSavedState(savedInstanceState?.getByteArray(KEY_SAVED_STATE))
        RuneView.stageNotificationLaunch(savedInstanceState != null)
        runeView = RuneView(this, nativeLibraryName(), hostToken)
        runeView.autoRegisterMemoryCallbacks = false
        userPresence = RuneUserPresence(this, runeView, REQUEST_CODE_USER_PRESENCE)
        retained?.pendingCredentialId?.let { userPresence.restorePendingCredentialId(it) }
        payment = RunePayment(this, runeView, REQUEST_CODE_PAYMENT)
        retained?.pendingPaymentId?.let { payment.restorePendingRequestId(it) }
        displayFeatures = RuneDisplayFeatures(this, runeView)
        runeView.onDocumentPick = { requestId, intent ->
            launchDocumentPicker(requestId, intent)
        }
        runeView.onPhotoPick = { requestId, filter, selectionLimit ->
            launchPhotoPicker(requestId, filter, selectionLimit)
        }
        runeView.onPhotoPickFinished = { finishedId ->
            clearPendingPhotoPickIfMatches(finishedId)
        }
        pendingPhotoPickRequestId?.let { id ->
            if (!runeView.rebindPendingPhotoPick(id)) {
                clearPendingPhotoPickIfMatches(id)
            }
        }
        runeView.onShare = { requestId, intent ->
            launchShare(requestId, intent)
        }
        runeView.onShareFinished = { finishedId ->
            clearPendingShareIfMatches(finishedId)
        }
        pendingShareRequestId?.let { id ->
            if (!runeView.rebindPendingShare(id)) {
                clearPendingShareIfMatches(id)
            }
        }
        runeView.onUserPresence = { requestId, reason, cancelLabel, allowDeviceCredential ->
            launchUserPresence(requestId, reason, cancelLabel, allowDeviceCredential)
        }
        pendingAuthSession = retained?.pendingAuthSession
        runeView.onAuthSession = { requestId, url, callbackScheme ->
            launchAuthSession(requestId, url, callbackScheme)
        }
        runeView.onPayment = { requestId, environment, isReadyJson, paymentDataJson ->
            launchPayment(requestId, environment, isReadyJson, paymentDataJson)
        }
        val splashView = createSplashView()
        if (splashView == null) {
            setContentView(runeView)
        } else {
            setContentView(RuneSplash.wrapWithSplash(this, runeView, splashView))
        }
        // Apply system bar appearance after setContentView so PhoneWindow.mDecor is installed on
        // API 30+, keeping any explicit scheme already synced during RuneView initialization.
        val initialColorScheme = if (runeView.colorScheme != RuneView.COLOR_SCHEME_SYSTEM) {
            runeView.colorScheme
        } else {
            retained?.colorScheme ?: RuneView.COLOR_SCHEME_SYSTEM
        }
        RuneView.applySystemBarAppearance(window, initialColorScheme, lastDark)
        runeView.requestFocus()
        actionBar?.hide()
        if (savedInstanceState == null) {
            configureInspectSocketFromIntent(intent)
            dispatchViewIntent(intent)
            dispatchShareIntent(intent)
            dispatchNotificationIntent(intent)
        }

        runeView.onBackGestureInterceptChanged = { enabled ->
            setBackGestureInterceptEnabled(enabled)
        }
        runeView.onRenderErrorInternal = { message ->
            showDefaultRenderError(message)
        }
        runeView.onRenderErrorClearedInternal = {
            clearDefaultRenderError()
        }
    }

    /**
     * Toggles interception of Android 13+ system Back / Android 14+ predictive back gestures on
     * this activity's [OnBackInvokedDispatcher].
     *
     * Registers [OnBackAnimationCallback] (API 34+) / [OnBackInvokedCallback] (API 33) only while
     * [enabled] is `true` and unregisters it cleanly when `false`, allowing Android to play its
     * native predictive back-to-home animation whenever Rune has no active `on_back_gesture`
     * handler, poppable overlay, or stacked page.
     */
    fun setBackGestureInterceptEnabled(enabled: Boolean) {
        if (backGestureInterceptEnabled == enabled) {
            if (enabled && backCallback == null) {
                registerBackCallback()
            }
            return
        }
        backGestureInterceptEnabled = enabled
        if (enabled) {
            registerBackCallback()
        } else {
            unregisterBackCallback()
        }
    }

    private fun registerBackCallback() {
        if (Build.VERSION.SDK_INT < 33 ||
            !backGestureInterceptEnabled ||
            backCallback != null ||
            isDestroyed ||
            !::runeView.isInitialized
        ) {
            return
        }
        val cb: OnBackInvokedCallback = if (Build.VERSION.SDK_INT >= 34) {
            Api34BackCallback.create(runeView, ::onUnhandledBack)
        } else {
            OnBackInvokedCallback {
                if (!runeView.handleBack()) {
                    onUnhandledBack()
                }
            }
        }
        backCallback = cb
        try {
            onBackInvokedDispatcher.registerOnBackInvokedCallback(
                OnBackInvokedDispatcher.PRIORITY_DEFAULT,
                cb,
            )
        } catch (_: Throwable) {
            backCallback = null
        }
    }

    private fun unregisterBackCallback() {
        if (Build.VERSION.SDK_INT < 33) {
            return
        }
        val cb = backCallback as? OnBackInvokedCallback ?: return
        backCallback = null
        try {
            onBackInvokedDispatcher.unregisterOnBackInvokedCallback(cb)
        } catch (_: Throwable) {
            // Ignore teardown races if the window dispatcher is already unavailable.
        }
    }

    override fun onAttachedToWindow() {
        super.onAttachedToWindow()
        if (backGestureInterceptEnabled) {
            registerBackCallback()
        }
    }

    override fun onDetachedFromWindow() {
        unregisterBackCallback()
        super.onDetachedFromWindow()
    }

    override fun onStart() {
        super.onStart()
        displayFeatures.start()
        runeView.onStart()
    }

    override fun onResume() {
        super.onResume()
        lastLocaleTags = localeTags(resources.configuration)
        runeView.onResume()
        val pendingAuth = pendingAuthSession
        if (pendingAuth != null && pendingAuth.paused) {
            pendingAuthSession = null
            runeView.deliverAuthSessionCancelled(pendingAuth.requestId)
        }
    }

    override fun onPause() {
        if (!isChangingConfigurations) {
            pendingAuthSession?.paused = true
        }
        userPresence.onPause()
        runeView.onPause()
        super.onPause()
    }

    override fun onStop() {
        runeView.onStop()
        displayFeatures.stop()
        super.onStop()
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        if (::runeView.isInitialized) {
            val bytes = runeView.saveInstanceState()
            if (bytes != null) {
                if (bytes.size <= RuneView.MAX_SAVED_STATE_BYTES) {
                    outState.putByteArray(KEY_SAVED_STATE, bytes)
                } else {
                    Log.w(
                        TAG,
                        "Dropping saved state (${bytes.size} bytes exceeds ${RuneView.MAX_SAVED_STATE_BYTES}-byte limit)",
                    )
                }
            }
        }
    }

    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        if (::runeView.isInitialized) {
            runeView.onTrimMemory(level)
        }
    }

    @Suppress("DEPRECATION")
    @Deprecated("Deprecated in Android 14; kept as fallback for older APIs.")
    override fun onLowMemory() {
        super.onLowMemory()
        if (::runeView.isInitialized) {
            runeView.onLowMemory()
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        dispatchViewIntent(intent)
        dispatchShareIntent(intent)
        dispatchNotificationIntent(intent)
    }

    /**
     * Forwards the opt-in `dev.rune.INSPECT_SOCKET` string extra to [RuneView.configureInspectSocket]
     * only when this APK is debuggable (`ApplicationInfo.FLAG_DEBUGGABLE`) and the intent was not
     * replayed from Recents history.
     */
    private fun configureInspectSocketFromIntent(intent: Intent?) {
        if (intent == null || !::runeView.isInitialized) return
        val isDebuggable = (applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE) != 0
        if (!isDebuggable) return
        if ((intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0) return
        val endpoint = intent.getStringExtra(EXTRA_INSPECT_SOCKET)
        if (!endpoint.isNullOrEmpty()) {
            runeView.configureInspectSocket(endpoint)
        }
    }

    /**
     * Forwards the data URI of an [Intent.ACTION_VIEW] intent to `App::on_open_url`, skipping
     * intents replayed from Android Recents ([Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY]) and
     * null/blank data URIs.
     */
    protected open fun dispatchViewIntent(intent: Intent?): Boolean {
        if (!::runeView.isInitialized) return false
        val pendingAuth = pendingAuthSession
        if (pendingAuth != null &&
            intent != null &&
            intent.action == Intent.ACTION_VIEW &&
            (intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) == 0
        ) {
            val data = intent.dataString
            if (data != null && RuneBrowser.matchesCallbackScheme(data, pendingAuth.callbackScheme)) {
                pendingAuthSession = null
                runeView.deliverAuthSessionDone(pendingAuth.requestId, data)
                return true
            }
        }
        return runeView.handleViewIntent(intent)
    }

    /** Launches a Custom Tab for `Tx::open_auth` and tracks it until redirect or return. */
    protected open fun launchAuthSession(requestId: Long, url: String, callbackScheme: String) {
        pendingAuthSession = RuneBrowser.PendingAuthSession(requestId, callbackScheme)
        val err = RuneBrowser.openCustomTab(this, url)
        if (err != null) {
            if (pendingAuthSession?.requestId == requestId) {
                pendingAuthSession = null
            }
            runeView.deliverAuthSessionFailed(requestId, err)
        }
    }

    /**
     * Forwards shared text, subject, HTML, and `content://` stream URIs of an
     * [Intent.ACTION_SEND] or [Intent.ACTION_SEND_MULTIPLE] intent to `App::on_share`, skipping
     * intents replayed from Android Recents ([Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY]) and
     * empty shares.
     */
    protected open fun dispatchShareIntent(intent: Intent?): Boolean {
        if (!::runeView.isInitialized) return false
        return runeView.handleShareIntent(intent)
    }

    /**
     * Forwards a Rune notification tap intent to `rune-notify`, skipping intents replayed from
     * Android Recents ([Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY]) and intents without Rune
     * notification extras.
     */
    protected open fun dispatchNotificationIntent(intent: Intent?): Boolean {
        if (!::runeView.isInitialized) return false
        return runeView.handleNotificationIntent(intent)
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        val dark = isDark(newConfig)
        if (dark != lastDark) {
            lastDark = dark
            runeView.onDarkModeChanged(dark)
        }
        val scale = fontScale(newConfig)
        if (scale != lastFontScale) {
            lastFontScale = scale
            runeView.onTextScaleChanged(scale)
        }
        val locales = localeTags(newConfig)
        if (locales != lastLocaleTags) {
            lastLocaleTags = locales
            runeView.onLocalesChanged(locales)
        }
    }

    /** Starts a Storage Access Framework picker intent on behalf of [runeView]. */
    @Suppress("DEPRECATION")
    protected open fun launchDocumentPicker(requestId: Long, intent: Intent) {
        pendingPickRequestId = requestId
        try {
            startActivityForResult(intent, REQUEST_CODE_DOCUMENT_PICK)
        } catch (e: ActivityNotFoundException) {
            pendingPickRequestId = null
            runeView.deliverDocumentPickError(
                requestId,
                e.message ?: "no Android document picker activity is available",
            )
        } catch (e: SecurityException) {
            pendingPickRequestId = null
            runeView.deliverDocumentPickError(
                requestId,
                e.message ?: "permission denied launching Android document picker",
            )
        }
    }

    private fun clearPendingPhotoPickIfMatches(requestId: Long) {
        if (pendingPhotoPickRequestId == requestId) {
            pendingPhotoPickRequestId = null
        }
    }

    /** Starts the Android system photo picker (with `ACTION_OPEN_DOCUMENT` fallback) for [runeView]. */
    @Suppress("DEPRECATION")
    protected open fun launchPhotoPicker(requestId: Long, filter: Int, selectionLimit: Int) {
        val active = pendingPhotoPickRequestId
        if (active != null && active != requestId) {
            runeView.deliverPhotoPickError(requestId, "a photo picker is already open")
            return
        }
        val code = photoPickSlots.allocate(requestId)
        if (code == null) {
            runeView.deliverPhotoPickError(requestId, "too many concurrent photo pick requests")
            return
        }
        val primarySpec = RunePhotoPicker.planPrimarySpec(filter, selectionLimit)
        val primaryIntent = RunePhotoPicker.buildIntent(primarySpec)
        pendingPhotoPickRequestId = requestId
        try {
            try {
                startActivityForResult(primaryIntent, code)
            } catch (e: RuntimeException) {
                if (primarySpec.action == ACTION_PICK_IMAGES &&
                    (e is ActivityNotFoundException || e is SecurityException || e is IllegalArgumentException)
                ) {
                    val fallbackIntent = RunePhotoPicker.buildIntent(
                        RunePhotoPicker.planFallbackSpec(filter, selectionLimit),
                    )
                    startActivityForResult(fallbackIntent, code)
                } else {
                    throw e
                }
            }
        } catch (e: Throwable) {
            photoPickSlots.release(code)
            clearPendingPhotoPickIfMatches(requestId)
            runeView.deliverPhotoPickError(requestId, e.message ?: "failed to launch photo picker")
        }
    }

    private fun clearPendingShareIfMatches(requestId: Long) {
        if (pendingShareRequestId == requestId) {
            pendingShareRequestId = null
        }
    }

    /** Starts the Android system share chooser on behalf of [runeView]. */
    @Suppress("DEPRECATION")
    protected open fun launchShare(requestId: Long, intent: Intent) {
        val active = pendingShareRequestId
        if (active != null && active != requestId) {
            runeView.deliverShareBusy(requestId)
            return
        }
        val code = shareRequestSlots.allocate(requestId)
        if (code == null) {
            runeView.deliverShareBusy(requestId)
            return
        }
        pendingShareRequestId = requestId
        try {
            startActivityForResult(intent, code)
        } catch (e: Throwable) {
            shareRequestSlots.release(code)
            clearPendingShareIfMatches(requestId)
            when (e) {
                is ActivityNotFoundException -> runeView.deliverShareFailed(
                    requestId,
                    e.message ?: "no Android activity is available to handle sharing",
                )
                is SecurityException -> runeView.deliverShareFailed(
                    requestId,
                    e.message ?: "permission denied launching Android share sheet",
                )
                else -> throw e
            }
        }
    }

    /** Starts a biometric or device-credential user-presence prompt on behalf of [runeView]. */
    protected open fun launchUserPresence(
        requestId: Long,
        reason: String,
        cancelLabel: String?,
        allowDeviceCredential: Boolean,
    ) {
        userPresence.launch(requestId, reason, cancelLabel, allowDeviceCredential)
    }

    /** Starts a Google Pay sheet on behalf of [runeView] when `play-services-wallet` is bundled. */
    protected open fun launchPayment(
        requestId: Long,
        environment: Int,
        isReadyJson: String,
        paymentDataJson: String,
    ) {
        payment.launch(requestId, environment, isReadyJson, paymentDataJson)
    }

    @Suppress("DEPRECATION")
    @Deprecated("Deprecated in Android 11; used to keep dev.rune free of AndroidX dependencies.")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        if (userPresence.onActivityResult(requestCode, resultCode)) {
            return
        }
        if (payment.onActivityResult(requestCode, resultCode, data)) {
            return
        }
        if (requestCode == REQUEST_CODE_DOCUMENT_PICK) {
            val requestId = pendingPickRequestId
            pendingPickRequestId = null
            if (requestId != null) {
                runeView.onDocumentPickActivityResult(requestId, resultCode, data)
                return
            }
        }
        if (photoPickSlots.contains(requestCode)) {
            val requestId = photoPickSlots.release(requestCode)
            if (requestId != null && !runeView.onPhotoPickActivityResult(requestId, resultCode, data)) {
                clearPendingPhotoPickIfMatches(requestId)
            }
            return
        }
        if (shareRequestSlots.contains(requestCode)) {
            val requestId = shareRequestSlots.release(requestCode)
            if (requestId != null && !runeView.onShareActivityResult(requestId)) {
                clearPendingShareIfMatches(requestId)
            }
            return
        }
        super.onActivityResult(requestCode, resultCode, data)
    }

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray,
    ) {
        if ((requestCode == REQUEST_CODE_POST_NOTIFICATIONS ||
                requestCode == REQUEST_CODE_READ_CALENDAR) &&
            ::runeView.isInitialized &&
            runeView.handleRequestPermissionsResult(requestCode, permissions, grantResults)
        ) {
            return
        }
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
    }

    private fun showDefaultRenderError(message: String) {
        if (isDestroyed || isFinishing) return
        if (::runeView.isInitialized && runeView.onRenderError != null) return
        val content = window.findViewById<ViewGroup>(Window.ID_ANDROID_CONTENT) ?: return
        val dark = isDark(resources.configuration)
        val padPx = (ERROR_PADDING_DP * resources.displayMetrics.density).toInt()
        val textView = renderErrorView ?: TextView(this).also { tv ->
            tv.gravity = Gravity.CENTER
            tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, ERROR_TEXT_SIZE_SP)
            tv.setPadding(padPx, padPx, padPx, padPx)
            tv.isClickable = true
            tv.isFocusable = true
            tv.setTextIsSelectable(true)
            content.addView(
                tv,
                ViewGroup.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT,
                    ViewGroup.LayoutParams.MATCH_PARENT,
                ),
            )
            renderErrorView = tv
        }
        textView.setBackgroundColor(if (dark) ERROR_DARK_BG_COLOR else ERROR_LIGHT_BG_COLOR)
        textView.setTextColor(if (dark) ERROR_DARK_TEXT_COLOR else ERROR_LIGHT_TEXT_COLOR)
        val detail = message.trim()
        textView.text = if (detail.isEmpty()) {
            "Unable to start graphics rendering."
        } else {
            "Unable to start graphics rendering.\n\n$detail"
        }
    }

    private fun clearDefaultRenderError() {
        val tv = renderErrorView ?: return
        renderErrorView = null
        (tv.parent as? ViewGroup)?.removeView(tv)
    }

    /**
     * Called when Rune did not consume a Back press.
     *
     * Matches Android 12+'s root-activity Back behaviour: moves a task-root activity to the back
     * so the activity, [runeView], and Rust app state survive returning from the launcher, and
     * finishes non-root activities (or falls back to [finish] if the task cannot be moved).
     */
    protected open fun onUnhandledBack() {
        if (isTaskRoot && moveTaskToBack(true)) {
            return
        }
        finish()
    }

    @Suppress("DEPRECATION")
    @Deprecated("Deprecated in Android 13; kept for API < 33 fallback.")
    override fun onBackPressed() {
        if (!runeView.handleBack()) {
            onUnhandledBack()
        }
    }

    @Suppress("DEPRECATION")
    @Deprecated("Deprecated in Android framework; used to keep dev.rune free of AndroidX dependencies.")
    override fun onRetainNonConfigurationInstance(): Any? {
        val retainedScheme = if (::runeView.isInitialized) {
            runeView.colorScheme
        } else {
            RuneView.COLOR_SCHEME_SYSTEM
        }
        val hostToken = if (::runeView.isInitialized) {
            runeView.detachForConfigChange()
        } else {
            0L
        }
        retainedHostToken = hostToken
        val pickId = pendingPickRequestId
        pendingPickRequestId = null
        val photoPickId = pendingPhotoPickRequestId
        pendingPhotoPickRequestId = null
        val photoPickCodes = if (photoPickSlots.isEmpty()) {
            null
        } else {
            photoPickSlots.snapshot().also { photoPickSlots.clear() }
        }
        val photoPickCodeOffset = photoPickSlots.offset()
        val shareId = pendingShareRequestId
        pendingShareRequestId = null
        val shareCodes = if (shareRequestSlots.isEmpty()) {
            null
        } else {
            shareRequestSlots.snapshot().also { shareRequestSlots.clear() }
        }
        val shareCodeOffset = shareRequestSlots.offset()
        val credId = if (::userPresence.isInitialized) {
            userPresence.takePendingCredentialId()
        } else {
            null
        }
        val paymentId = if (::payment.isInitialized) {
            payment.takePendingRequestId()
        } else {
            null
        }
        if (hostToken == 0L &&
            pickId == null &&
            photoPickId == null &&
            photoPickCodes == null &&
            shareId == null &&
            shareCodes == null &&
            credId == null &&
            pendingAuthSession == null &&
            paymentId == null
        ) {
            return null
        }
        val authSession = pendingAuthSession
        pendingAuthSession = null
        return RetainedInstance(
            hostToken = hostToken,
            pendingPickRequestId = pickId,
            pendingPhotoPickRequestId = photoPickId,
            pendingPhotoPickRequestCodes = photoPickCodes,
            nextPhotoPickCodeOffset = photoPickCodeOffset,
            pendingShareRequestId = shareId,
            pendingShareRequestCodes = shareCodes,
            nextShareCodeOffset = shareCodeOffset,
            pendingCredentialId = credId,
            pendingAuthSession = authSession,
            pendingPaymentId = paymentId,
            colorScheme = retainedScheme,
        )
    }

    override fun onDestroy() {
        unregisterBackCallback()
        if (::displayFeatures.isInitialized) {
            displayFeatures.stop()
        }
        if (::runeView.isInitialized) {
            runeView.detachNotificationActivity(this)
        }
        if (isChangingConfigurations) {
            retainedHostToken = 0L
            if (::userPresence.isInitialized) {
                userPresence.detachForConfigChange()
            }
            if (::payment.isInitialized) {
                payment.detachForConfigChange()
            }
            if (::runeView.isInitialized) {
                runeView.onDocumentPick = null
                runeView.onPhotoPick = null
                runeView.onPhotoPickFinished = null
                runeView.onShare = null
                runeView.onShareFinished = null
                runeView.onUserPresence = null
                runeView.onAuthSession = null
                runeView.onPayment = null
                runeView.onBackGestureInterceptChanged = null
                runeView.onFirstFrameInternal = null
                runeView.onFirstFrame = null
                runeView.onRenderErrorInternal = null
                runeView.onRenderErrorClearedInternal = null
                runeView.onRenderError = null
                renderErrorView = null
                runeView.detachForConfigChange()
            }
        } else {
            val abandonedToken = retainedHostToken
            retainedHostToken = 0L
            if (abandonedToken != 0L) {
                RuneView.destroyParkedHost(abandonedToken)
            }
            pendingPhotoPickRequestId = null
            photoPickSlots.clear()
            pendingShareRequestId = null
            shareRequestSlots.clear()
            pendingAuthSession = null
            if (::userPresence.isInitialized) {
                userPresence.onDestroy()
            }
            if (::payment.isInitialized) {
                payment.onDestroy()
            }
            if (::runeView.isInitialized) {
                runeView.onDocumentPick = null
                runeView.onPhotoPick = null
                runeView.onPhotoPickFinished = null
                runeView.onShare = null
                runeView.onShareFinished = null
                runeView.onUserPresence = null
                runeView.onAuthSession = null
                runeView.onPayment = null
                runeView.onBackGestureInterceptChanged = null
                runeView.onFirstFrameInternal = null
                runeView.onFirstFrame = null
                runeView.onRenderErrorInternal = null
                runeView.onRenderErrorClearedInternal = null
                runeView.onRenderError = null
                renderErrorView = null
                runeView.onDestroy()
            }
        }
        super.onDestroy()
    }

    /** Isolated API 34+ helper so ART on API 26–33 never verifies `OnBackAnimationCallback`. */
    private object Api34BackCallback {
        fun create(
            view: RuneView,
            onUnhandled: () -> Unit,
        ): OnBackInvokedCallback = object : OnBackAnimationCallback {
            override fun onBackStarted(backEvent: BackEvent) {
                view.handleBackStarted(backEvent.touchY, backEvent.swipeEdge)
            }

            override fun onBackProgressed(backEvent: BackEvent) {
                view.handleBackProgressed(
                    backEvent.progress,
                    backEvent.touchY,
                    backEvent.swipeEdge,
                )
            }

            override fun onBackCancelled() {
                view.handleBackCancelled()
            }

            override fun onBackInvoked() {
                if (!view.handleBackCommitted()) {
                    onUnhandled()
                }
            }
        }
    }

    companion object {
        const val META_LIB_NAME: String = "dev.rune.lib_name"
        const val META_SPLASH: String = "dev.rune.splash"
        const val DEFAULT_LIB_NAME: String = "rune_app"
        const val KEY_SAVED_STATE: String = "dev.rune.saved_state"
        const val EXTRA_INSPECT_SOCKET: String = "dev.rune.INSPECT_SOCKET"
        private const val TAG: String = "RuneActivity"
        private const val REQUEST_CODE_DOCUMENT_PICK: Int = 0x5255
        private const val REQUEST_CODE_USER_PRESENCE: Int = 0x5256
        const val REQUEST_CODE_POST_NOTIFICATIONS: Int = 0x5257
        private const val REQUEST_CODE_SHARE: Int = 0x5258
        private const val REQUEST_CODE_SHARE_COUNT: Int = 8
        private const val REQUEST_CODE_PHOTO_PICK: Int = 0x5260
        private const val REQUEST_CODE_PHOTO_PICK_COUNT: Int = 8
        private const val REQUEST_CODE_PAYMENT: Int = 0x5268
        const val REQUEST_CODE_READ_CALENDAR: Int = 0x5269
        private const val ERROR_DARK_BG_COLOR: Int = 0xFF121212.toInt()
        private const val ERROR_LIGHT_BG_COLOR: Int = 0xFFFFFFFF.toInt()
        private const val ERROR_DARK_TEXT_COLOR: Int = 0xFFEAEAEA.toInt()
        private const val ERROR_LIGHT_TEXT_COLOR: Int = 0xFF1A1A1A.toInt()
        private const val ERROR_PADDING_DP: Float = 24f
        private const val ERROR_TEXT_SIZE_SP: Float = 15f
    }
}
