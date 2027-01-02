package dev.rune

import android.animation.ValueAnimator
import android.app.Activity
import android.app.LocaleManager
import android.app.UiModeManager
import android.content.ActivityNotFoundException
import android.content.BroadcastReceiver
import android.content.ClipDescription
import android.content.ComponentCallbacks2
import android.content.Context
import android.content.ContextWrapper
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.database.ContentObserver
import android.graphics.PixelFormat
import android.graphics.Rect
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.ParcelFileDescriptor
import android.provider.OpenableColumns
import android.provider.Settings
import android.text.InputType
import android.text.format.DateFormat
import android.util.Log
import android.util.SparseArray
import android.view.Choreographer
import android.view.Display
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.PointerIcon
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.ViewConfiguration
import android.view.ViewStructure
import android.view.Window
import android.view.WindowInsets
import android.view.WindowInsetsAnimation
import android.view.WindowInsetsController
import android.view.WindowManager
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityManager
import android.view.accessibility.AccessibilityNodeInfo
import android.view.accessibility.AccessibilityNodeProvider
import android.view.autofill.AutofillManager
import android.view.autofill.AutofillValue
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputContentInfo
import android.view.inputmethod.InputMethodManager
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.io.InputStream
import java.util.Collections
import java.util.IdentityHashMap
import java.util.Locale
import java.util.function.Consumer
import org.json.JSONObject

/**
 * Native Android [SurfaceView] hosting one Rune [LayerHost], driven on demand by [Choreographer].
 *
 * Loads [libName] via [System.loadLibrary] (which triggers `JNI_OnLoad` from `rune::android_main!`),
 * forwards surface lifecycle, touch pointers (including batched historical samples), the system
 * long-press timeout, display density, system font scale (`Configuration.fontScale`),
 * system-bar/cutout insets, separate IME keyboard inset, dark mode, and back navigation to Rust,
 * and tears down the GPU swapchain synchronously inside
 * [surfaceDestroyed].
 */
open class RuneView @JvmOverloads constructor(
    context: Context,
    libName: String,
    retainedHostToken: Long = 0L,
) : SurfaceView(context), SurfaceHolder.Callback2, Choreographer.FrameCallback {

    private val mainHandler = Handler(Looper.getMainLooper())
    @Volatile
    private var detached = false
    private var parkedHostToken: Long = retainedHostToken
    private var frameScheduled = false
    private var vsyncCallback: Any? = null
    private var postedVsyncCallback = false
    private var surfaceTranslucent = false
    private var excludeFromCapture = false
    private var excludeFromCaptureRequested = false
    private var runeAppliedFlagSecure = false
    private var surfaceSecure = false
    private var surfaceAttached = false
    private var firstFramePresented = false
    private var lastRenderError: String? = null
    private var backGestureInterceptEnabled = false
    private val deviceSignals = RuneDeviceSignals(
        context = context,
        findActivity = { findActivity(context) },
        onShake = {
            if (!detached && !destroyed && isAttachedToWindow) {
                nativeShake()
            }
        },
        onScreenshot = {
            if (!detached && !destroyed && isAttachedToWindow) {
                nativeScreenshot()
            }
        },
    )
    private var currentColorScheme: Int = COLOR_SCHEME_SYSTEM
    private var colorSchemeApplied = false
    private var currentPointerIconType: Int = POINTER_ICON_ARROW
    private var mousePrimaryPressed = false
    private var pointerCaptureRequested = false
    private var pointerCaptured = false
    private var votedRefreshHz: Float = 0f
    private var imeEnabled = false
    private var imeInputType: Int = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE
    private var imeOptions: Int = EditorInfo.IME_FLAG_NO_EXTRACT_UI or EditorInfo.IME_FLAG_NO_FULLSCREEN
    private var imeAutofillHint: String? = null
    private var imeAutofillOff: Boolean = false
    private var imeAcceptsContent: Boolean = false
    private var autofillVirtualId: Int = 0
    private var nextAutofillVirtualId: Int = 1
    private val autofillFieldBounds = Rect()
    private val autofillManager: Any? = if (Build.VERSION.SDK_INT >= 26) {
        context.getSystemService(AutofillManager::class.java)
    } else {
        null
    }
    private val imeDismissController: Any? = if (Build.VERSION.SDK_INT >= 30) {
        RuneImeDismissController(this) { hideSoftInputNow() }
    } else {
        null
    }
    private val wakeRunnable = Runnable { if (!detached) nativeWake() }
    private val timerWakeRunnable = Runnable { if (!detached) nativeWake() }
    private val showSoftInputRunnable = Runnable {
        if (!detached && imeEnabled && windowToken != null) {
            val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
                ?: return@Runnable
            if (!hasFocus()) {
                requestFocus()
            }
            imm.restartInput(this)
            imm.showSoftInput(this, 0)
            if (Build.VERSION.SDK_INT >= 26 && autofillVirtualId != 0 && imeAutofillHint != null && !imeAutofillOff) {
                (autofillManager as? AutofillManager)?.notifyViewEntered(
                    this,
                    autofillVirtualId,
                    resolveAutofillScreenBounds(),
                )
            }
        }
    }
    private var a11yWakeRunnable: Runnable? = null
    private val clipboardBridge: RuneClipboard by lazy { RuneClipboard.getOrCreate(context) }
    private val credentialsBridge: RuneCredentials by lazy { RuneCredentials.getOrCreate(context) }
    private val appWidgetBridge: RuneAppWidget by lazy { RuneAppWidget.getOrCreate(context) }
    private val calendarBridge: RuneCalendar by lazy { RuneCalendar.getOrCreate(context) }
    private var spellChecker: RuneSpellChecker? = null
    private var pendingSpellLocale: String = ""
    private var selectionOverlay: RuneSelectionOverlay? = null
    private val accessibilityManager: AccessibilityManager? =
        context.getSystemService(Context.ACCESSIBILITY_SERVICE) as? AccessibilityManager
    @Volatile
    private var destroyed = false
    private var componentCallbacks: ComponentCallbacks2? = null
    private var clockReceiver: BroadcastReceiver? = null
    private var crossWindowBlurListener: Any? = null
    private var accessibilitySettingsObserver: ContentObserver? = null
    private var networkCallback: ConnectivityManager.NetworkCallback? = null
    private var lastNetwork: Network? = null
    private var lastNetworkStatusKey: Int = -1
    private var lastNetworkPathKey: String? = null
    private var contrastChangeListener: Any? = null
    private var touchExplorationStateChangeListener:
        AccessibilityManager.TouchExplorationStateChangeListener? = null
    private val activeImeAnimations: MutableSet<Any> =
        Collections.newSetFromMap(IdentityHashMap())
    private var imeAnimationPrepared = false
    private val reconcilePreparedImeRunnable = Runnable {
        if (detached || !imeAnimationPrepared) return@Runnable
        imeAnimationPrepared = false
        nativeImeAnimationCancelPrepare()
        if (activeImeAnimations.isEmpty()) {
            requestApplyInsets()
        }
    }
    private val armReconcilePreparedImeRunnable = Runnable {
        if (!detached && imeAnimationPrepared) {
            post(reconcilePreparedImeRunnable)
        }
    }
    private var timeFormatReceiver: BroadcastReceiver? = null
    private val tmpRect = Rect()
    private val tmpLocation = IntArray(2)

    private val a11yProvider = object : AccessibilityNodeProvider() {
        override fun createAccessibilityNodeInfo(virtualViewId: Int): AccessibilityNodeInfo? {
            if (detached) return null
            val info = nativeA11yCreateNodeInfo(virtualViewId) ?: return null
            if (virtualViewId == HOST_VIEW_ID) {
                makeRootPassive(info)
            } else {
                applyNodeSemantics(info, virtualViewId, A11Y_FOCUS_NONE)
            }
            return info
        }

        override fun findFocus(focus: Int): AccessibilityNodeInfo? {
            if (detached) return null
            val info = nativeA11yFindFocus(focus) ?: return null
            applyNodeSemantics(info, A11Y_UNKNOWN_VIRTUAL_VIEW_ID, focus)
            return info
        }

        override fun performAction(
            virtualViewId: Int,
            action: Int,
            arguments: Bundle?,
        ): Boolean {
            if (detached) return false
            if (virtualViewId == HOST_VIEW_ID &&
                (action == AccessibilityNodeInfo.ACTION_ACCESSIBILITY_FOCUS ||
                    action == AccessibilityNodeInfo.ACTION_CLEAR_ACCESSIBILITY_FOCUS)
            ) {
                return false
            }
            return nativeA11yPerformAction(virtualViewId, action, arguments)
        }
    }

    /**
     * Whether [RuneView] automatically registers a [ComponentCallbacks2] listener on
     * `context.applicationContext` while attached to a window.
     *
     * Enabled by default so embedded hosts receive OS `onTrimMemory` / `onLowMemory` signals
     * automatically. [RuneActivity] sets this to `false` because it forwards its own
     * [Activity.onTrimMemory] / [Activity.onLowMemory] callbacks directly to [onTrimMemory] /
     * [onLowMemory] without duplicating delivery. Hosts that forward manually from their own
     * [android.app.Application.onTrimMemory] can likewise set this to `false`.
     */
    var autoRegisterMemoryCallbacks: Boolean = true
        set(value) {
            if (field == value) return
            field = value
            if (!value) {
                unregisterComponentCallbacks()
            } else if (isAttachedToWindow && !detached && !destroyed) {
                registerComponentCallbacks()
            }
        }

    /**
     * Optional launcher for Android Storage Access Framework document pickers
     * (`ACTION_OPEN_DOCUMENT` / `ACTION_CREATE_DOCUMENT`).
     *
     * [RuneActivity] wires this automatically. An embedding host with its own [Activity] sets
     * this callback, starts `intent` for a result, and forwards the outcome back via
     * [onDocumentPickActivityResult], [deliverDocumentPick], [deliverDocumentPickCancelled],
     * or [deliverDocumentPickError].
     */
    var onDocumentPick: ((requestId: Long, intent: Intent) -> Unit)? = null

    /**
     * Optional launcher for the Android system photo picker (`Tx::pick_photos`).
     *
     * [RuneActivity] wires this automatically. An embedding host with its own [Activity] sets
     * this callback and forwards the outcome back via [onPhotoPickActivityResult],
     * [deliverPhotoPickResult], [deliverPhotoPickCancelled], or [deliverPhotoPickError].
     * When unset, [startPhotoPick] falls back to [onDocumentPick] with `ACTION_OPEN_DOCUMENT`.
     */
    var onPhotoPick: ((requestId: Long, filter: Int, selectionLimit: Int) -> Unit)? = null

    /**
     * Optional observer notified on the UI thread when a photo pick request reaches terminal
     * delivery. [RuneActivity] uses this to clear `pendingPhotoPickRequestId` once delivery
     * finishes.
     */
    var onPhotoPickFinished: ((requestId: Long) -> Unit)? = null

    /**
     * Optional launcher for the Android system share chooser (`Tx::share`).
     *
     * [RuneActivity] wires this automatically. An embedding host with its own [Activity] sets
     * this callback, starts `intent` for a result, and forwards completion via
     * [onShareActivityResult] (or [deliverShareChosen], [deliverShareDismissed],
     * [deliverShareFailed]). When unset, [startShare] launches a 2-arg chooser directly and
     * reports dismissal (`Ok(None)`).
     */
    var onShare: ((requestId: Long, intent: Intent) -> Unit)? = null

    /**
     * Optional observer notified on the UI thread when a share request reaches terminal delivery
     * (chosen target, settled dismissal, failure, or busy). [RuneActivity] uses this to retain
     * `pendingShareRequestId` across configuration changes during the 120 ms settle window and
     * clear it only once delivery finishes.
     */
    var onShareFinished: ((requestId: Long) -> Unit)? = null

    /**
     * Optional launcher for OS user-presence / biometric verification (`Tx::request_user_presence`).
     *
     * [RuneActivity] wires this automatically. An embedding host with its own [Activity] sets
     * this callback and forwards the outcome back via [deliverUserPresenceSuccess],
     * [deliverUserPresenceCancelled], [deliverUserPresenceUnavailable],
     * [deliverUserPresenceNotEnrolled], [deliverUserPresenceLockedOut],
     * [deliverUserPresenceFailed], or [onUserPresenceActivityResult].
     *
     * Note: `cancelLabel` is always `null` when `allowDeviceCredential` is `true` because Android
     * API 29+ `BiometricPrompt` forbids `setNegativeButton` alongside device-credential fallback.
     */
    var onUserPresence: ((
        requestId: Long,
        reason: String,
        cancelLabel: String?,
        allowDeviceCredential: Boolean,
    ) -> Unit)? = null

    /**
     * Host launcher invoked on the UI thread when the app calls `Tx::open_auth` /
     * `Tx::open_auth_with`. Complete the session with [deliverAuthSessionDone],
     * [deliverAuthSessionCancelled], or [deliverAuthSessionFailed].
     */
    var onAuthSession: ((
        requestId: Long,
        url: String,
        callbackScheme: String,
    ) -> Unit)? = null

    /**
     * Optional host hook invoked on the UI thread when Rust calls `Tx::pay` (with the `pay`
     * feature enabled). [RuneActivity] wires this automatically via [RunePayment] (reflectively
     * calling `play-services-wallet` when bundled). Embedding hosts may override it and reply via
     * [deliverPaymentPaid], [deliverPaymentCancelled], or [deliverPaymentFailed].
     */
    var onPayment: ((
        requestId: Long,
        environment: Int,
        isReadyJson: String,
        paymentDataJson: String,
    ) -> Unit)? = null

    /**
     * Optional observer invoked on the UI thread whenever Rune's back-gesture interception state
     * changes (`true` when an `on_back_gesture` handler, poppable overlay/modal, focused text
     * input, or stacked page is active; `false` when Android should run its native predictive
     * back-to-home animation).
     *
     * [RuneActivity] wires this automatically. Assigning a non-null observer delivers the current
     * [isBackGestureInterceptEnabled] state immediately so startup transitions during `nativeInit`
     * or `nativeReattach` are never missed.
     */
    var onBackGestureInterceptChanged: ((enabled: Boolean) -> Unit)? = null
        set(value) {
            field = value
            if (!detached) {
                value?.invoke(backGestureInterceptEnabled)
            }
        }

    /** Active color scheme raw value (`0 = System`, `1 = Light`, `2 = Dark`). */
    val colorScheme: Int
        get() = currentColorScheme

    /** Whether Rune currently wants Android 13+/14+ to intercept system Back gestures. */
    val isBackGestureInterceptEnabled: Boolean
        get() = backGestureInterceptEnabled

    /** Whether Rune has presented at least one rendered frame to this [RuneView]. */
    val hasPresentedFirstFrame: Boolean
        get() = firstFramePresented

    /**
     * Internal one-shot first-frame hook reserved for [RuneSplash] so application code setting
     * [onFirstFrame] never overwrites splash dismissal.
     */
    internal var onFirstFrameInternal: (() -> Unit)? = null
        set(value) {
            field = value
            if (value != null && firstFramePresented && !detached) {
                if (Looper.myLooper() == Looper.getMainLooper()) {
                    field = null
                    value.invoke()
                } else {
                    mainHandler.post {
                        if (!detached && firstFramePresented && field === value) {
                            field = null
                            value.invoke()
                        }
                    }
                }
            }
        }

    /**
     * Optional one-shot observer invoked on the UI thread once Rune presents its first rendered
     * frame to this [RuneView]. Assigning a non-null observer after [hasPresentedFirstFrame] is
     * already `true` invokes it immediately on the UI thread so late listeners and opt-in splash
     * screens never hang.
     */
    var onFirstFrame: (() -> Unit)? = null
        set(value) {
            field = value
            if (value != null && firstFramePresented && !detached) {
                if (Looper.myLooper() == Looper.getMainLooper()) {
                    field = null
                    value.invoke()
                } else {
                    mainHandler.post {
                        if (!detached && firstFramePresented && field === value) {
                            field = null
                            value.invoke()
                        }
                    }
                }
            }
        }

    /** Last terminal render error reported for this [RuneView], or `null` when none is active. */
    val renderError: String?
        get() = lastRenderError

    /**
     * Internal fallback render-error hook reserved for [RuneActivity] when [onRenderError] is unset.
     */
    internal var onRenderErrorInternal: ((String) -> Unit)? = null
        set(value) {
            field = value
            val err = lastRenderError
            if (value != null && err != null && onRenderError == null && !detached) {
                if (Looper.myLooper() == Looper.getMainLooper()) {
                    value.invoke(err)
                } else {
                    mainHandler.post {
                        if (!detached && lastRenderError == err && onRenderError == null && field === value) {
                            value.invoke(err)
                        }
                    }
                }
            }
        }

    /** Internal hook invoked on the UI thread when [RuneActivity]'s default error view should hide. */
    internal var onRenderErrorClearedInternal: (() -> Unit)? = null

    /**
     * Optional observer invoked on the UI thread when Rune hits a terminal render error (for
     * example, when Vulkan rejects pipeline creation and CPU fallback is unavailable or also
     * fails). Assigning a non-null observer after [renderError] is set invokes it on the UI thread
     * and dismisses any default [RuneActivity] fallback error view.
     */
    var onRenderError: ((String) -> Unit)? = null
        set(value) {
            field = value
            val err = lastRenderError
            if (value != null && err != null && !detached) {
                if (Looper.myLooper() == Looper.getMainLooper()) {
                    onRenderErrorClearedInternal?.invoke()
                    value.invoke(err)
                } else {
                    mainHandler.post {
                        if (!detached && lastRenderError == err && field === value) {
                            onRenderErrorClearedInternal?.invoke()
                            value.invoke(err)
                        }
                    }
                }
            }
        }

    init {
        System.loadLibrary(libName)
        RuneMediaPlayer.init(context)
        holder.addCallback(this)
        isFocusable = true
        isFocusableInTouchMode = true
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_YES
        setOnApplyWindowInsetsListener { _, insets ->
            dispatchInsets(insets)
        }
        installWindowInsetsAnimationCallback()
        syncSystemAccessibility()
        syncHourCycle()
        val initialLocales = localeTags()
        val pendingSavedState = takeStagedSavedState()
        val launchRecreated = takeStagedNotificationLaunch()
        hostActivity()?.let { nativeNotifyAttachActivity(it, launchRecreated) }
        pendingSpellLocale = initialLocales
        if (retainedHostToken != 0L && nativeReattach(retainedHostToken)) {
            cancelParkedHostWatchdog(retainedHostToken)
            nativeSetLocales(initialLocales)
        } else {
            clearParkedHostWatchdog()
            parkedHostToken = 0L
            if (pendingSavedState != null && pendingSavedState.size <= MAX_SAVED_STATE_BYTES) {
                nativeRestoreState(pendingSavedState)
            } else {
                if (pendingSavedState != null) {
                    Log.w(
                        TAG,
                        "Dropping oversized saved state (${pendingSavedState.size} bytes exceeds $MAX_SAVED_STATE_BYTES-byte limit)",
                    )
                }
                nativeRestoreState(null)
            }
            nativeInit(initialLocales)
        }
        syncTouchControls()
        syncLongPressTimeout()
        syncSystemAppearance()
        syncSystemAccessibility()
        syncHourCycle()
        syncTextScale()
        syncDarkMode()
    }

    override fun onAttachedToWindow() {
        super.onAttachedToWindow()
        if (detached) return
        if (excludeFromCaptureRequested) {
            applyExcludeFromCapture()
        }
        colorSchemeApplied = applySystemBarAppearance()
        registerCrossWindowBlurListener()
        registerAccessibilityObservers()
        registerNetworkCallback()
        registerTimeFormatReceiver()
        registerComponentCallbacks()
        registerClockReceiver()
        syncSystemAppearance()
        syncSystemAccessibility()
        syncHourCycle()
        syncTextScale()
        syncDarkMode()
        syncLocales()
        requestApplyInsets()
    }

    override fun onDetachedFromWindow() {
        cancelActiveImeAnimations()
        unregisterClockReceiver()
        unregisterComponentCallbacks()
        unregisterNetworkCallback()
        unregisterTimeFormatReceiver()
        unregisterAccessibilityObservers()
        unregisterCrossWindowBlurListener()
        exitAutofillSession()
        selectionOverlay?.dismissAll()
        spellChecker?.releaseSession()
        super.onDetachedFromWindow()
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        if (detached) return
        syncTouchControls(newConfig)
        colorSchemeApplied = applySystemBarAppearance(isDarkMode(newConfig))
        syncSystemAppearance()
        syncSystemAccessibility()
        syncHourCycle()
        syncTextScale(newConfig)
        syncLocales(newConfig)
    }

    override fun getAccessibilityNodeProvider(): AccessibilityNodeProvider = a11yProvider

    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        makeRootPassive(info)
    }

    override fun dispatchHoverEvent(event: MotionEvent): Boolean {
        if (!detached && accessibilityManager?.isTouchExplorationEnabled == true &&
            nativeA11yHover(event.actionMasked, event.x, event.y)
        ) {
            return true
        }
        return super.dispatchHoverEvent(event)
    }

    private fun makeRootPassive(info: AccessibilityNodeInfo) {
        info.isFocusable = false
        info.isFocused = false
        info.isClickable = false
        info.isLongClickable = false
        info.removeAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_FOCUS)
        info.removeAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_CLICK)
        info.removeAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_ACCESSIBILITY_FOCUS)
        info.removeAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_CLEAR_ACCESSIBILITY_FOCUS)
        if (Build.VERSION.SDK_INT >= 28) {
            info.isScreenReaderFocusable = false
            val title = info.contentDescription
            if (!title.isNullOrEmpty() && info.paneTitle.isNullOrEmpty()) {
                info.paneTitle = title
            }
        }
        info.contentDescription = null
    }

    private fun applyNodeSemantics(
        info: AccessibilityNodeInfo,
        virtualViewId: Int,
        focusType: Int,
    ) {
        val cls = info.className?.toString() ?: return
        tmpRect.setEmpty()
        info.getBoundsInScreen(tmpRect)
        val hasBounds =
            tmpRect.left != 0 || tmpRect.top != 0 || tmpRect.right != 0 || tmpRect.bottom != 0
        getLocationOnScreen(tmpLocation)
        val clickable =
            info.actionList.contains(AccessibilityNodeInfo.AccessibilityAction.ACTION_CLICK)
        val payload = nativeA11yNodeSemantics(
            virtualViewId,
            focusType,
            cls,
            tmpRect.left - tmpLocation[0],
            tmpRect.top - tmpLocation[1],
            tmpRect.right - tmpLocation[0],
            tmpRect.bottom - tmpLocation[1],
            hasBounds,
            info.contentDescription?.toString(),
            info.text?.toString(),
            info.childCount,
            info.isFocusable,
            clickable,
        ) ?: return
        val obj = try {
            JSONObject(payload)
        } catch (_: Exception) {
            return
        }
        if (Build.VERSION.SDK_INT >= 28) {
            val flags = obj.optInt("f", 0)
            if ((flags and FLAG_SCREEN_READER_FOCUSABLE) != 0) {
                info.isScreenReaderFocusable = true
            }
            if ((flags and FLAG_HEADING) != 0) {
                info.isHeading = true
            }
            val paneTitle = obj.optString("p", "")
            if (paneTitle.isNotEmpty()) {
                info.paneTitle = paneTitle
            }
        }
        val collection = obj.optJSONArray("c")
        if (collection != null && collection.length() >= 4) {
            @Suppress("DEPRECATION")
            info.collectionInfo = AccessibilityNodeInfo.CollectionInfo.obtain(
                collection.optInt(0, 0),
                collection.optInt(1, 0),
                collection.optBoolean(2, false),
                collection.optInt(3, AccessibilityNodeInfo.CollectionInfo.SELECTION_MODE_NONE),
            )
        }
        val item = obj.optJSONArray("i")
        if (item != null && item.length() >= 6) {
            @Suppress("DEPRECATION")
            info.collectionItemInfo = AccessibilityNodeInfo.CollectionItemInfo.obtain(
                item.optInt(0, 0),
                item.optInt(1, 1),
                item.optInt(2, 0),
                item.optInt(3, 1),
                item.optBoolean(4, false),
                item.optBoolean(5, false),
            )
        }
        val customActions = obj.optJSONArray("a")
        if (customActions != null) {
            for (idx in 0 until customActions.length()) {
                val pair = customActions.optJSONArray(idx) ?: continue
                if (pair.length() < 2) continue
                val actionId = pair.optInt(0, 0)
                val label = pair.optString(1, "")
                if (actionId != 0 && label.isNotEmpty()) {
                    info.addAction(AccessibilityNodeInfo.AccessibilityAction(actionId, label))
                }
            }
        }
    }

    override fun onCheckIsTextEditor(): Boolean = !detached && imeEnabled

    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection? {
        if (detached || !imeEnabled) {
            return null
        }
        outAttrs.inputType = imeInputType
        outAttrs.imeOptions = imeOptions
        if (Build.VERSION.SDK_INT >= 25) {
            outAttrs.contentMimeTypes = if (imeAcceptsContent && !isSensitiveInputType(imeInputType)) {
                SUPPORTED_CONTENT_MIME_TYPES.copyOf()
            } else {
                emptyArray()
            }
        }
        val sel = nativeGetSelection()
        if (sel != null && sel.size >= 2) {
            outAttrs.initialSelStart = sel[0]
            outAttrs.initialSelEnd = sel[1]
        }
        if (Build.VERSION.SDK_INT >= 30) {
            val text = nativeGetWindowText()
            if (text != null) {
                outAttrs.setInitialSurroundingText(text)
            }
        }
        val connection = RuneInputConnection(this)
        outAttrs.initialCapsMode = connection.getCursorCapsMode(imeInputType)
        return connection
    }

    override fun onProvideAutofillVirtualStructure(structure: ViewStructure, flags: Int) {
        super.onProvideAutofillVirtualStructure(structure, flags)
        val hint = imeAutofillHint ?: return
        val vid = autofillVirtualId
        if (detached || !imeEnabled || imeAutofillOff || vid == 0) return

        // Use ViewStructure.getAutofillId() (API 26) rather than View.getAutofillId() (API 28).
        val hostId = structure.autofillId ?: return
        structure.setChildCount(1)
        val child = structure.newChild(0) ?: return
        child.setAutofillId(hostId, vid)
        child.setAutofillType(AUTOFILL_TYPE_TEXT)
        child.setAutofillHints(arrayOf(hint))
        child.setInputType(imeInputType)
        child.setFocused(true)
        child.setFocusable(true)
        child.setEnabled(true)
        child.setVisibility(VISIBLE)
        child.setClassName("android.widget.EditText")
        val currentText = nativeGetWindowText()
        if (currentText != null) {
            child.setAutofillValue(AutofillValue.forText(currentText))
        }
        val local = resolveAutofillLocalBounds()
        child.setDimens(
            local.left,
            local.top,
            0,
            0,
            local.width().coerceAtLeast(1),
            local.height().coerceAtLeast(1),
        )
        child.setDataIsSensitive(isSensitiveInputType(imeInputType) || hint == "smsOTPCode")
    }

    override fun autofill(values: SparseArray<AutofillValue>) {
        if (detached || !imeEnabled) return
        val vid = autofillVirtualId
        if (vid == 0) return
        val value = values.get(vid) ?: return
        applyAutofillValue(value)
    }

    override fun autofill(value: AutofillValue?) {
        if (detached || !imeEnabled || value == null) return
        applyAutofillValue(value)
    }

    private fun applyAutofillValue(value: AutofillValue) {
        if (!value.isText) return
        val text = value.textValue?.toString() ?: return
        if (text.isEmpty()) return
        val existing = nativeGetWindowText()
        if (!existing.isNullOrEmpty()) {
            nativeSetSelection(0, existing.length)
        } else if (isSensitiveInputType(imeInputType)) {
            nativeKeyDown(KeyEvent.KEYCODE_A, KeyEvent.META_CTRL_ON, 0, 0, false)
        }
        nativeCommitText(text)
    }

    private fun isSensitiveInputType(inputType: Int): Boolean {
        val cls = inputType and InputType.TYPE_MASK_CLASS
        val variation = inputType and InputType.TYPE_MASK_VARIATION
        return (cls == InputType.TYPE_CLASS_TEXT &&
            variation == InputType.TYPE_TEXT_VARIATION_PASSWORD) ||
            (cls == InputType.TYPE_CLASS_NUMBER &&
                variation == InputType.TYPE_NUMBER_VARIATION_PASSWORD)
    }

    private fun resolveAutofillLocalBounds(): Rect {
        if (autofillFieldBounds.right > autofillFieldBounds.left &&
            autofillFieldBounds.bottom > autofillFieldBounds.top
        ) {
            return Rect(autofillFieldBounds)
        }
        return Rect(0, 0, width.coerceAtLeast(1), height.coerceAtLeast(1))
    }

    private fun resolveAutofillScreenBounds(): Rect {
        val rect = resolveAutofillLocalBounds()
        getLocationOnScreen(tmpLocation)
        rect.offset(tmpLocation[0], tmpLocation[1])
        return rect
    }

    private fun exitAutofillSession() {
        val prev = autofillVirtualId
        if (prev != 0) {
            autofillVirtualId = 0
            if (Build.VERSION.SDK_INT >= 26) {
                (autofillManager as? AutofillManager)?.notifyViewExited(this, prev)
            }
        }
    }

    private fun syncAutofillState(
        wasEnabled: Boolean,
        enabled: Boolean,
        restart: Boolean,
        prevHint: String?,
        autofillHint: String?,
        autofillOff: Boolean,
    ) {
        if (Build.VERSION.SDK_INT < 26) return
        if (!enabled || autofillOff || autofillHint == null) {
            exitAutofillSession()
            if (enabled && autofillOff) {
                importantForAutofill = IMPORTANT_FOR_AUTOFILL_NO
            } else {
                importantForAutofill = IMPORTANT_FOR_AUTOFILL_AUTO
            }
            setAutofillHints()
            return
        }

        importantForAutofill = IMPORTANT_FOR_AUTOFILL_YES
        setAutofillHints(autofillHint)

        val needNewSession = !wasEnabled || restart || prevHint != autofillHint || autofillVirtualId == 0
        if (needNewSession) {
            exitAutofillSession()
            val id = nextAutofillVirtualId
            nextAutofillVirtualId = if (id == Int.MAX_VALUE) 1 else id + 1
            autofillVirtualId = id
        }
        if (windowToken != null) {
            (autofillManager as? AutofillManager)?.notifyViewEntered(this, autofillVirtualId, resolveAutofillScreenBounds())
        }
    }

    /**
     * Called by Rust (UI thread) after frames or lifecycle changes when text input enables,
     * disables, switches editor kind or autofill hint, resets composition (including paragraph
     * changes), or re-shows after a tap on a focused field.
     */
    fun setImeState(
        enabled: Boolean,
        restart: Boolean,
        inputType: Int,
        imeOptions: Int,
        autofillHint: String?,
        autofillOff: Boolean,
        fieldLeft: Int,
        fieldTop: Int,
        fieldRight: Int,
        fieldBottom: Int,
        acceptsContent: Boolean,
    ) {
        if (detached) return
        val wasEnabled = imeEnabled
        val prevHint = imeAutofillHint
        imeEnabled = enabled
        if (enabled) {
            imeInputType = inputType
            this.imeOptions = imeOptions
            imeAutofillHint = autofillHint
            imeAutofillOff = autofillOff
            imeAcceptsContent = acceptsContent && !isSensitiveInputType(inputType)
            autofillFieldBounds.set(fieldLeft, fieldTop, fieldRight, fieldBottom)
        } else {
            imeAutofillHint = null
            imeAutofillOff = false
            imeAcceptsContent = false
            autofillFieldBounds.setEmpty()
        }
        syncAutofillState(wasEnabled, enabled, restart, prevHint, imeAutofillHint, imeAutofillOff)
        removeCallbacks(showSoftInputRunnable)
        val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
            ?: return
        if (enabled) {
            if (Build.VERSION.SDK_INT >= 30) {
                (imeDismissController as? RuneImeDismissController)?.cancel()
            }
            if (!hasFocus()) {
                requestFocus()
            }
            if (!wasEnabled || restart) {
                imm.restartInput(this)
            }
            if (!imm.showSoftInput(this, 0)) {
                post(showSoftInputRunnable)
            }
        } else if (wasEnabled) {
            val settlingToHidden = Build.VERSION.SDK_INT >= 30 &&
                (imeDismissController as? RuneImeDismissController)?.isSettlingToHidden() == true
            if (!settlingToHidden) {
                windowToken?.let { token ->
                    imm.hideSoftInputFromWindow(token, 0)
                }
            }
            if (restart) {
                imm.restartInput(this)
            }
        }
    }

    private fun hideSoftInputNow() {
        if (detached) return
        removeCallbacks(showSoftInputRunnable)
        val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
        windowToken?.let { token ->
            imm?.hideSoftInputFromWindow(token, 0)
        }
        if (Build.VERSION.SDK_INT >= 30) {
            windowInsetsController?.hide(WindowInsets.Type.ime())
        }
    }

    /**
     * Called by Rust (UI thread) to drive interactive software-keyboard dismissal on API 30+
     * (`phase` 0 = update bottom px, 1 = finish dismiss ms, 2 = finish restore ms, 3 = cancel)
     * or trigger an immediate hide on any API level (`phase` 4 = dismiss now).
     */
    fun controlImeDismiss(phase: Int, value: Int) {
        if (detached) return
        if (phase == 4) {
            hideSoftInputNow()
            return
        }
        if (Build.VERSION.SDK_INT < 30) return
        (imeDismissController as? RuneImeDismissController)?.dispatch(phase, value)
    }

    /**
     * Called by Rust (UI thread) after frames when the active paragraph window's UTF-16 selection
     * or composing span changes without requiring `restartInput`.
     */
    fun updateImeSelection(selStart: Int, selEnd: Int, composingStart: Int, composingEnd: Int) {
        if (detached || !imeEnabled) return
        val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
            ?: return
        imm.updateSelection(this, selStart, selEnd, composingStart, composingEnd)
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent): Boolean {
        if (dispatchKeyDown(event)) {
            return true
        }
        return super.onKeyDown(keyCode, event)
    }

    override fun onKeyUp(keyCode: Int, event: KeyEvent): Boolean {
        if (dispatchKeyUp(event)) {
            return true
        }
        return super.onKeyUp(keyCode, event)
    }

    @Suppress("DEPRECATION")
    override fun onKeyMultiple(keyCode: Int, repeatCount: Int, event: KeyEvent): Boolean {
        if (!detached && keyCode == KeyEvent.KEYCODE_UNKNOWN) {
            val chars = event.characters
            if (!chars.isNullOrEmpty()) {
                nativeCommitText(chars)
                return true
            }
        }
        return super.onKeyMultiple(keyCode, repeatCount, event)
    }

    internal fun onImeCommitText(text: String) {
        if (!detached) nativeCommitText(text)
    }

    internal fun onImeCommitContent(inputContentInfo: InputContentInfo, flags: Int): Boolean {
        if (Build.VERSION.SDK_INT < 25) return false
        if (detached || !imeEnabled || !imeAcceptsContent || isSensitiveInputType(imeInputType)) {
            return false
        }
        val needPermission = (flags and InputConnection.INPUT_CONTENT_GRANT_READ_URI_PERMISSION) != 0
        var permissionGranted = false
        if (needPermission) {
            try {
                inputContentInfo.requestPermission()
                permissionGranted = true
            } catch (_: Throwable) {
                return false
            }
        }
        return try {
            val uri = inputContentInfo.contentUri
            val mime = resolveCommitContentMime(inputContentInfo.description, uri) ?: return false
            val bytes = try {
                context.applicationContext.contentResolver.openInputStream(uri)?.use { stream ->
                    readBoundedContent(stream, MAX_COMMIT_CONTENT_BYTES)
                }
            } catch (_: Throwable) {
                null
            } ?: return false
            if (bytes.isEmpty()) return false
            val linkUri = inputContentInfo.linkUri?.toString()?.takeIf { it.isNotEmpty() }
            nativeCommitContent(mime, bytes, linkUri)
        } finally {
            if (permissionGranted) {
                try {
                    inputContentInfo.releasePermission()
                } catch (_: Throwable) {
                    // Ignore provider/IPC teardown errors when releasing temporary read grants.
                }
            }
        }
    }

    private fun resolveCommitContentMime(description: ClipDescription?, uri: Uri): String? {
        if (description != null) {
            for (i in 0 until description.mimeTypeCount) {
                canonicalContentMime(description.getMimeType(i))?.let { return it }
            }
        }
        val resolved = try {
            context.applicationContext.contentResolver.getType(uri)
        } catch (_: Throwable) {
            null
        }
        return resolved?.let { canonicalContentMime(it) }
    }

    internal fun onImeSetComposingText(text: String, newCursorPosition: Int) {
        if (!detached) nativeSetComposingText(text, newCursorPosition)
    }

    internal fun onImeSetComposingRegion(start: Int, end: Int) {
        if (!detached) nativeSetComposingRegion(start, end)
    }

    internal fun onImeFinishComposingText() {
        if (!detached) nativeFinishComposingText()
    }

    internal fun onImeSetSelection(start: Int, end: Int) {
        if (!detached) nativeSetSelection(start, end)
    }

    internal fun onImeDeleteSurroundingText(beforeLength: Int, afterLength: Int) {
        if (!detached) nativeDeleteSurroundingText(beforeLength, afterLength)
    }

    internal fun onImeDeleteSurroundingTextInCodePoints(beforeLength: Int, afterLength: Int) {
        if (!detached) nativeDeleteSurroundingTextInCodePoints(beforeLength, afterLength)
    }

    internal fun onImeGetTextBeforeCursor(n: Int): String? {
        return if (detached) null else nativeGetTextBeforeCursor(n)
    }

    internal fun onImeGetTextAfterCursor(n: Int): String? {
        return if (detached) null else nativeGetTextAfterCursor(n)
    }

    internal fun onImeGetSelectedText(): String? {
        return if (detached) null else nativeGetSelectedText()
    }

    internal fun onImeGetWindowText(): String? {
        return if (detached) null else nativeGetWindowText()
    }

    internal fun onImeGetSelection(): IntArray? {
        return if (detached) null else nativeGetSelection()
    }

    internal fun onImeEditorAction(editorAction: Int): Boolean {
        return !detached && nativeEditorAction(editorAction)
    }

    @Suppress("DEPRECATION")
    internal fun onImeKeyEvent(event: KeyEvent): Boolean {
        if (detached) return false
        return when (event.action) {
            KeyEvent.ACTION_DOWN -> dispatchKeyDown(event)
            KeyEvent.ACTION_UP -> dispatchKeyUp(event)
            KeyEvent.ACTION_MULTIPLE -> {
                if (event.keyCode == KeyEvent.KEYCODE_UNKNOWN) {
                    val chars = event.characters
                    if (!chars.isNullOrEmpty()) {
                        nativeCommitText(chars)
                        return true
                    }
                }
                false
            }
            else -> false
        }
    }

    private fun dispatchKeyDown(event: KeyEvent): Boolean {
        if (detached) return false
        return nativeKeyDown(
            event.keyCode,
            event.metaState,
            event.unicodeChar,
            event.getUnicodeChar(0),
            event.repeatCount > 0,
        )
    }

    private fun dispatchKeyUp(event: KeyEvent): Boolean {
        if (detached) return false
        return nativeKeyUp(
            event.keyCode,
            event.metaState,
            event.unicodeChar,
            event.getUnicodeChar(0),
        )
    }

    private fun density(): Float {
        val d = resources.displayMetrics.density
        return if (d.isFinite() && d > 0f) d else 1f
    }

    private fun isDarkMode(config: Configuration = resources.configuration): Boolean {
        val mask = config.uiMode and Configuration.UI_MODE_NIGHT_MASK
        return mask == Configuration.UI_MODE_NIGHT_YES
    }

    private fun hasTouchControls(config: Configuration = resources.configuration): Boolean {
        val isTv = (config.uiMode and Configuration.UI_MODE_TYPE_MASK) == Configuration.UI_MODE_TYPE_TELEVISION
        if (isTv) return false
        return context.packageManager.hasSystemFeature(PackageManager.FEATURE_TOUCHSCREEN)
            || config.touchscreen != Configuration.TOUCHSCREEN_NOTOUCH
    }

    private fun syncTouchControls(config: Configuration = resources.configuration) {
        if (!detached) nativeTouchControls(hasTouchControls(config))
    }

    private fun syncLongPressTimeout() {
        if (!detached) nativeLongPressTimeout(ViewConfiguration.getLongPressTimeout())
    }

    private fun syncTextScale(config: Configuration = resources.configuration) {
        if (!detached) nativeTextScale(config.fontScale)
    }

    private fun syncDarkMode() {
        if (!detached) nativeDarkMode(isDarkMode())
    }

    private fun localeTags(config: Configuration = resources.configuration): String {
        return resolveLocaleTags(context, config)
    }

    private fun syncLocales(config: Configuration = resources.configuration) {
        if (!detached) {
            val tags = localeTags(config)
            pendingSpellLocale = tags
            spellChecker?.updateLocale(tags)
            nativeSetLocales(tags)
        }
    }

    private fun is24HourFormat(): Boolean = try {
        DateFormat.is24HourFormat(context)
    } catch (_: Throwable) {
        true
    }

    private fun syncHourCycle() {
        if (!detached) nativeSetHourCycle(is24HourFormat())
    }

    private fun resolveThemeColor(attr: Int): Int? {
        val ta = context.obtainStyledAttributes(intArrayOf(attr))
        return try {
            if (ta.hasValue(0)) ta.getColor(0, 0) else null
        } finally {
            ta.recycle()
        }
    }

    private fun readCrossWindowBlurEnabled(): Boolean? {
        if (Build.VERSION.SDK_INT < 31) return null
        val wm = context.getSystemService(WindowManager::class.java) ?: return null
        return try {
            wm.isCrossWindowBlurEnabled
        } catch (_: Throwable) {
            null
        }
    }

    private fun syncSystemAppearance(blurEnabledOverride: Boolean? = null) {
        if (detached) return
        val accent = resolveThemeColor(android.R.attr.colorAccent)
        val selection = resolveThemeColor(android.R.attr.textColorHighlight)
        val blur = blurEnabledOverride ?: readCrossWindowBlurEnabled()
        nativeSystemAppearance(
            accent != null,
            accent ?: 0,
            selection != null,
            selection ?: 0,
            blur != null,
            blur ?: true,
        )
    }

    private fun registerCrossWindowBlurListener() {
        if (Build.VERSION.SDK_INT < 31 || crossWindowBlurListener != null) return
        val wm = context.getSystemService(WindowManager::class.java) ?: return
        val listener = Consumer<Boolean> { enabled ->
            syncSystemAppearance(blurEnabledOverride = enabled)
        }
        try {
            wm.addCrossWindowBlurEnabledListener(listener)
            crossWindowBlurListener = listener
        } catch (_: Throwable) {
            // Ignore WindowManager environments that refuse blur listeners.
        }
    }

    private fun unregisterCrossWindowBlurListener() {
        val listener = crossWindowBlurListener ?: return
        crossWindowBlurListener = null
        if (Build.VERSION.SDK_INT < 31) return
        val wm = context.getSystemService(WindowManager::class.java) ?: return
        @Suppress("UNCHECKED_CAST")
        val consumer = listener as? Consumer<Boolean> ?: return
        try {
            wm.removeCrossWindowBlurEnabledListener(consumer)
        } catch (_: Throwable) {
            // Ignore teardown races.
        }
    }

    private fun readAnimatorDurationScale(): Float? {
        val resolver = context.contentResolver ?: return null
        return try {
            Settings.Global.getFloat(
                resolver,
                Settings.Global.ANIMATOR_DURATION_SCALE,
                1.0f,
            )
        } catch (_: Throwable) {
            null
        }
    }

    private fun readAnimatorsEnabled(): Boolean? {
        if (Build.VERSION.SDK_INT < 33) return null
        return try {
            ValueAnimator.areAnimatorsEnabled()
        } catch (_: Throwable) {
            null
        }
    }

    private fun readHighTextContrastEnabled(): Boolean {
        val resolver = context.contentResolver ?: return false
        return try {
            Settings.Secure.getInt(
                resolver,
                SETTING_HIGH_TEXT_CONTRAST_ENABLED,
                0,
            ) != 0
        } catch (_: Throwable) {
            false
        }
    }

    private fun readUiModeContrast(): Float? {
        if (Build.VERSION.SDK_INT < 34) return null
        val um = context.getSystemService(UiModeManager::class.java) ?: return null
        return try {
            um.contrast
        } catch (_: Throwable) {
            null
        }
    }

    private fun readTouchExplorationEnabled(): Boolean {
        return try {
            accessibilityManager?.isTouchExplorationEnabled == true
        } catch (_: Throwable) {
            false
        }
    }

    private fun syncSystemAccessibility(
        uiContrastOverride: Float? = null,
        touchExplorationOverride: Boolean? = null,
    ) {
        if (detached || destroyed) return
        val animatorScale = readAnimatorDurationScale()
        val animatorsEnabled = readAnimatorsEnabled()
        val highTextContrast = readHighTextContrastEnabled()
        val uiContrast = uiContrastOverride ?: readUiModeContrast()
        val touchExploration = touchExplorationOverride ?: readTouchExplorationEnabled()
        nativeSystemAccessibility(
            animatorScale != null,
            animatorScale ?: 1.0f,
            animatorsEnabled != null,
            animatorsEnabled ?: true,
            highTextContrast,
            uiContrast != null,
            uiContrast ?: 0.0f,
            touchExploration,
        )
    }

    private fun registerNetworkCallback() {
        if (detached || destroyed || networkCallback != null) return
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.N) return
        val cm = context.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return
        syncNetworkStatus(cm)
        val callback = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                postNetworkStatus(cm, this, network)
            }

            override fun onLost(network: Network) {
                postNetworkStatus(cm, this, network, isLost = true)
            }

            override fun onCapabilitiesChanged(network: Network, capabilities: NetworkCapabilities) {
                postNetworkStatus(cm, this, network, capabilitiesOverride = capabilities)
            }

            override fun onLinkPropertiesChanged(network: Network, linkProperties: LinkProperties) {
                postNetworkStatus(cm, this, network, linkPropertiesOverride = linkProperties)
            }
        }
        try {
            cm.registerDefaultNetworkCallback(callback)
            networkCallback = callback
        } catch (_: Throwable) {
            // Ignore apps without ACCESS_NETWORK_STATE or restricted environments.
        }
    }

    private fun unregisterNetworkCallback() {
        val callback = networkCallback ?: return
        networkCallback = null
        lastNetwork = null
        lastNetworkStatusKey = -1
        lastNetworkPathKey = null
        val cm = context.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return
        try {
            cm.unregisterNetworkCallback(callback)
        } catch (_: Throwable) {
            // Ignore already-unregistered callbacks during teardown.
        }
    }

    private fun postNetworkStatus(
        cm: ConnectivityManager,
        expectedCallback: ConnectivityManager.NetworkCallback,
        network: Network,
        capabilitiesOverride: NetworkCapabilities? = null,
        linkPropertiesOverride: LinkProperties? = null,
        isLost: Boolean = false,
    ) {
        mainHandler.post {
            if (!detached && !destroyed && networkCallback === expectedCallback) {
                syncNetworkStatus(cm, network, capabilitiesOverride, linkPropertiesOverride, isLost)
            }
        }
    }

    private fun syncNetworkStatus(
        cm: ConnectivityManager,
        sourceNetwork: Network? = null,
        capabilitiesOverride: NetworkCapabilities? = null,
        linkPropertiesOverride: LinkProperties? = null,
        isLost: Boolean = false,
    ) {
        if (detached || destroyed || Build.VERSION.SDK_INT < 23) return
        try {
            val currentNetwork = cm.activeNetwork
            // Drop queued callbacks from superseded networks so stale capabilities/LinkProperties
            // are never mixed with the current default network handle. Allow `onLost` through when
            // `currentNetwork` is null so going offline is still reported.
            if (sourceNetwork != null && (!isLost || currentNetwork != null) && sourceNetwork != currentNetwork) {
                return
            }
            val caps = if (currentNetwork != null) {
                capabilitiesOverride ?: cm.getNetworkCapabilities(currentNetwork)
            } else {
                null
            }
            if (currentNetwork == null ||
                caps == null ||
                !caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
            ) {
                lastNetwork = null
                lastNetworkStatusKey = NETWORK_KIND_OFFLINE shl 3
                lastNetworkPathKey = null
                nativeNetworkStatus(false, false, false, NETWORK_KIND_OFFLINE)
                return
            }
            val active = currentNetwork
            val expensive = !caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED)
            val constrained = Build.VERSION.SDK_INT >= Build.VERSION_CODES.N &&
                cm.restrictBackgroundStatus == ConnectivityManager.RESTRICT_BACKGROUND_STATUS_ENABLED
            val kind = when {
                caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) -> NETWORK_KIND_WIRED
                caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) -> NETWORK_KIND_WIFI
                caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) -> NETWORK_KIND_CELLULAR
                else -> NETWORK_KIND_OTHER
            }
            val statusKey = (kind shl 3) or 4 or (if (expensive) 2 else 0) or (if (constrained) 1 else 0)
            val lp = linkPropertiesOverride ?: cm.getLinkProperties(active)
            val computedPathKey = if (lp != null) {
                val gws = lp.routes.filter { it.isDefaultRoute }
                    .mapNotNull { it.gateway?.hostAddress }.distinct().sorted().joinToString(",")
                val ips = lp.linkAddresses.map { it.address }
                    .filter { !it.isLoopbackAddress && !it.isLinkLocalAddress && !it.isAnyLocalAddress && !it.isMulticastAddress }
                    .mapNotNull { it.hostAddress }.distinct().sorted().joinToString(",")
                "${active.networkHandle}|${lp.interfaceName ?: ""}|$gws|$ips"
            } else {
                null
            }
            val prevNetwork = lastNetwork
            val prevStatus = lastNetworkStatusKey
            val prevPath = lastNetworkPathKey
            val networkChanged = prevNetwork != active
            // Preserve the previous fingerprint when `getLinkProperties(active)` is transiently
            // null on the same network; only clear or replace it once valid properties arrive or
            // `currentNetwork` changes.
            val nextPath = when {
                computedPathKey != null -> computedPathKey
                networkChanged -> null
                else -> prevPath
            }
            lastNetwork = active
            lastNetworkStatusKey = statusKey
            lastNetworkPathKey = nextPath
            val pathChanged = (computedPathKey != null && prevPath != null && prevPath != computedPathKey) ||
                (networkChanged && prevNetwork != null)
            if (prevStatus == statusKey && pathChanged) {
                nativeNetworkPathChanged()
            } else {
                nativeNetworkStatus(true, expensive, constrained, kind)
            }
        } catch (_: Throwable) {
            // Ignore missing ACCESS_NETWORK_STATE permission.
        }
    }

    private fun registerAccessibilityObservers() {
        if (detached || destroyed) return
        if (accessibilitySettingsObserver == null) {
            val resolver = context.contentResolver
            if (resolver != null) {
                val observer = object : ContentObserver(mainHandler) {
                    override fun onChange(selfChange: Boolean) {
                        syncSystemAccessibility()
                        syncHourCycle()
                    }
                }
                var registered = false
                for (uri in listOfNotNull(
                    Settings.Global.getUriFor(Settings.Global.ANIMATOR_DURATION_SCALE),
                    Settings.Secure.getUriFor(SETTING_HIGH_TEXT_CONTRAST_ENABLED),
                    Settings.System.getUriFor(Settings.System.TIME_12_24),
                )) {
                    try {
                        resolver.registerContentObserver(uri, false, observer)
                        registered = true
                    } catch (_: Throwable) {
                        // Ignore restricted environments that refuse settings observers.
                    }
                }
                if (registered) {
                    accessibilitySettingsObserver = observer
                }
            }
        }
        if (Build.VERSION.SDK_INT >= 34 && contrastChangeListener == null) {
            val um = context.getSystemService(UiModeManager::class.java)
            if (um != null) {
                val listener = UiModeManager.ContrastChangeListener { contrast ->
                    syncSystemAccessibility(uiContrastOverride = contrast)
                }
                try {
                    um.addContrastChangeListener(context.mainExecutor, listener)
                    contrastChangeListener = listener
                } catch (_: Throwable) {
                    // Ignore UiModeManager environments that refuse contrast listeners.
                }
            }
        }
        if (touchExplorationStateChangeListener == null) {
            val am = accessibilityManager
            if (am != null) {
                val listener = AccessibilityManager.TouchExplorationStateChangeListener { enabled ->
                    if (Looper.myLooper() == Looper.getMainLooper()) {
                        syncSystemAccessibility(touchExplorationOverride = enabled)
                    } else {
                        mainHandler.post {
                            if (!detached && !destroyed) {
                                syncSystemAccessibility()
                            }
                        }
                    }
                }
                try {
                    am.addTouchExplorationStateChangeListener(listener)
                    touchExplorationStateChangeListener = listener
                } catch (_: Throwable) {
                    // Ignore AccessibilityManager environments that refuse listeners.
                }
            }
        }
    }

    private fun unregisterAccessibilityObservers() {
        val observer = accessibilitySettingsObserver
        accessibilitySettingsObserver = null
        if (observer != null) {
            try {
                context.contentResolver?.unregisterContentObserver(observer)
            } catch (_: Throwable) {
                // Ignore teardown races.
            }
        }
        val contrastListener = contrastChangeListener
        contrastChangeListener = null
        if (contrastListener != null && Build.VERSION.SDK_INT >= 34) {
            val um = context.getSystemService(UiModeManager::class.java)
            if (um != null) {
                (contrastListener as? UiModeManager.ContrastChangeListener)?.let { listener ->
                    try {
                        um.removeContrastChangeListener(listener)
                    } catch (_: Throwable) {
                        // Ignore teardown races.
                    }
                }
            }
        }
        val touchExplorationListener = touchExplorationStateChangeListener
        touchExplorationStateChangeListener = null
        if (touchExplorationListener != null) {
            try {
                accessibilityManager?.removeTouchExplorationStateChangeListener(touchExplorationListener)
            } catch (_: Throwable) {
                // Ignore teardown races.
            }
        }
    }

    private fun registerTimeFormatReceiver() {
        if (detached || destroyed || timeFormatReceiver != null) return
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(ctx: Context?, intent: Intent?) {
                syncHourCycle()
            }
        }
        val filter = IntentFilter().apply {
            addAction(Intent.ACTION_TIME_CHANGED)
            addAction(Intent.ACTION_LOCALE_CHANGED)
        }
        try {
            if (Build.VERSION.SDK_INT >= 33) {
                context.registerReceiver(receiver, filter, Context.RECEIVER_NOT_EXPORTED)
            } else {
                @Suppress("UnspecifiedRegisterReceiverFlag")
                context.registerReceiver(receiver, filter)
            }
            timeFormatReceiver = receiver
        } catch (_: Throwable) {
            // Ignore restricted environments that refuse broadcast receivers.
        }
    }

    private fun unregisterTimeFormatReceiver() {
        val receiver = timeFormatReceiver ?: return
        timeFormatReceiver = null
        try {
            context.unregisterReceiver(receiver)
        } catch (_: Throwable) {
            // Ignore teardown races.
        }
    }

    private fun registerComponentCallbacks() {
        if (!autoRegisterMemoryCallbacks || detached || destroyed || componentCallbacks != null) return
        val appCtx = context.applicationContext ?: return
        val cb = object : ComponentCallbacks2 {
            override fun onTrimMemory(level: Int) {
                this@RuneView.onTrimMemory(level)
            }

            override fun onConfigurationChanged(newConfig: Configuration) = Unit

            @Suppress("DEPRECATION")
            @Deprecated("Deprecated in Android 14; kept as fallback for older APIs.")
            override fun onLowMemory() {
                this@RuneView.onLowMemory()
            }
        }
        try {
            appCtx.registerComponentCallbacks(cb)
            componentCallbacks = cb
        } catch (_: Throwable) {
            // Ignore host environments whose application context rejects component callbacks.
        }
    }

    private fun unregisterComponentCallbacks() {
        val cb = componentCallbacks ?: return
        componentCallbacks = null
        val appCtx = context.applicationContext ?: return
        try {
            appCtx.unregisterComponentCallbacks(cb)
        } catch (_: Throwable) {
            // Ignore teardown races.
        }
    }

    private fun clearPreparedImeAnimation() {
        imeAnimationPrepared = false
        removeCallbacks(armReconcilePreparedImeRunnable)
        removeCallbacks(reconcilePreparedImeRunnable)
    }

    private fun installWindowInsetsAnimationCallback() {
        if (Build.VERSION.SDK_INT < 30) return
        setWindowInsetsAnimationCallback(
            object : WindowInsetsAnimation.Callback(DISPATCH_MODE_CONTINUE_ON_SUBTREE) {
                override fun onPrepare(animation: WindowInsetsAnimation) {
                    if (detached) return
                    if ((animation.typeMask and WindowInsets.Type.ime()) != 0) {
                        imeAnimationPrepared = true
                        removeCallbacks(armReconcilePreparedImeRunnable)
                        removeCallbacks(reconcilePreparedImeRunnable)
                        nativeImeAnimationPrepare()
                        postOnAnimation(armReconcilePreparedImeRunnable)
                    }
                }

                override fun onStart(
                    animation: WindowInsetsAnimation,
                    bounds: WindowInsetsAnimation.Bounds,
                ): WindowInsetsAnimation.Bounds {
                    if (!detached && (animation.typeMask and WindowInsets.Type.ime()) != 0) {
                        clearPreparedImeAnimation()
                        if (activeImeAnimations.add(animation)) {
                            nativeImeAnimationStart()
                        }
                    }
                    return bounds
                }

                override fun onProgress(
                    insets: WindowInsets,
                    runningAnimations: List<WindowInsetsAnimation>,
                ): WindowInsets {
                    if (detached) return insets
                    var imeRunning = false
                    for (anim in runningAnimations) {
                        if ((anim.typeMask and WindowInsets.Type.ime()) != 0) {
                            imeRunning = true
                            break
                        }
                    }
                    if (!imeRunning) return insets
                    val imeBottom = insets.getInsets(WindowInsets.Type.ime()).bottom.coerceAtLeast(0)
                    nativeImeAnimationProgress(imeBottom, density())
                    return insets
                }

                override fun onEnd(animation: WindowInsetsAnimation) {
                    if (activeImeAnimations.remove(animation)) {
                        if (detached) return
                        nativeImeAnimationEnd(-1, density())
                        if (activeImeAnimations.isEmpty() && !imeAnimationPrepared) {
                            requestApplyInsets()
                        }
                        return
                    }
                    if (!detached &&
                        imeAnimationPrepared &&
                        (animation.typeMask and WindowInsets.Type.ime()) != 0
                    ) {
                        clearPreparedImeAnimation()
                        nativeImeAnimationCancelPrepare()
                        if (activeImeAnimations.isEmpty()) {
                            requestApplyInsets()
                        }
                    }
                }
            },
        )
    }

    private fun cancelActiveImeAnimations() {
        if (Build.VERSION.SDK_INT >= 30) {
            (imeDismissController as? RuneImeDismissController)?.cancel()
        }
        val hadPrepared = imeAnimationPrepared
        clearPreparedImeAnimation()
        val count = activeImeAnimations.size
        activeImeAnimations.clear()
        if (detached) return
        if (hadPrepared) {
            nativeImeAnimationCancelPrepare()
        }
        if (count == 0) return
        val scale = density()
        repeat(count) {
            nativeImeAnimationEnd(-1, scale)
        }
    }

    private fun registerClockReceiver() {
        if (detached || destroyed || clockReceiver != null) return
        val appCtx = context.applicationContext ?: return
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(ctx: Context?, intent: Intent?) {
                val action = intent?.action ?: return
                val code = when (action) {
                    Intent.ACTION_TIMEZONE_CHANGED -> CLOCK_CHANGE_TIME_ZONE
                    Intent.ACTION_TIME_CHANGED -> CLOCK_CHANGE_SYSTEM_CLOCK
                    Intent.ACTION_DATE_CHANGED -> CLOCK_CHANGE_SIGNIFICANT_TIME
                    else -> return
                }
                if (Looper.myLooper() == Looper.getMainLooper()) {
                    if (!detached && !destroyed && isAttachedToWindow) {
                        nativeClockChanged(code)
                    }
                } else {
                    mainHandler.post {
                        if (!detached && !destroyed && isAttachedToWindow) {
                            nativeClockChanged(code)
                        }
                    }
                }
            }
        }
        val filter = IntentFilter().apply {
            addAction(Intent.ACTION_TIMEZONE_CHANGED)
            addAction(Intent.ACTION_TIME_CHANGED)
            addAction(Intent.ACTION_DATE_CHANGED)
        }
        try {
            if (Build.VERSION.SDK_INT >= 33) {
                appCtx.registerReceiver(receiver, filter, Context.RECEIVER_NOT_EXPORTED)
            } else {
                @Suppress("UnspecifiedRegisterReceiverFlag")
                appCtx.registerReceiver(receiver, filter)
            }
            clockReceiver = receiver
        } catch (_: Throwable) {
            // Ignore host environments whose application context rejects dynamic broadcast receivers.
        }
    }

    private fun unregisterClockReceiver() {
        val receiver = clockReceiver ?: return
        clockReceiver = null
        val appCtx = context.applicationContext ?: return
        try {
            appCtx.unregisterReceiver(receiver)
        } catch (_: Throwable) {
            // Ignore teardown races.
        }
    }

    private fun dispatchInsets(insets: WindowInsets): WindowInsets {
        if (detached) return insets
        val scale = density()
        if (Build.VERSION.SDK_INT >= 30) {
            val bars = insets.getInsets(
                WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout(),
            )
            val ime = insets.getInsets(WindowInsets.Type.ime())
            nativeInsets(bars.top, bars.right, bars.bottom, bars.left, ime.bottom, scale)
            return WindowInsets.CONSUMED
        }
        @Suppress("DEPRECATION")
        nativeInsets(
            insets.systemWindowInsetTop,
            insets.systemWindowInsetRight,
            insets.systemWindowInsetBottom,
            insets.systemWindowInsetLeft,
            0,
            scale,
        )
        @Suppress("DEPRECATION")
        return insets.consumeSystemWindowInsets()
    }

    override fun performClick(): Boolean {
        super.performClick()
        return true
    }

    private fun emitPointerSample(
        action: Int,
        flags: Int,
        event: MotionEvent,
        pointerIndex: Int,
        x: Float,
        y: Float,
        timeMs: Long,
        historyIndex: Int = -1,
    ) {
        val pressure = if (historyIndex >= 0) {
            event.getHistoricalPressure(pointerIndex, historyIndex)
        } else {
            event.getPressure(pointerIndex)
        }
        val tilt = if (historyIndex >= 0) {
            event.getHistoricalAxisValue(MotionEvent.AXIS_TILT, pointerIndex, historyIndex)
        } else {
            event.getAxisValue(MotionEvent.AXIS_TILT, pointerIndex)
        }
        val orientation = if (historyIndex >= 0) {
            event.getHistoricalOrientation(pointerIndex, historyIndex)
        } else {
            event.getOrientation(pointerIndex)
        }
        val major = if (historyIndex >= 0) {
            event.getHistoricalTouchMajor(pointerIndex, historyIndex)
        } else {
            event.getTouchMajor(pointerIndex)
        }
        val minor = if (historyIndex >= 0) {
            event.getHistoricalTouchMinor(pointerIndex, historyIndex)
        } else {
            event.getTouchMinor(pointerIndex)
        }
        val timeNs = if (Build.VERSION.SDK_INT >= 34) {
            Api34MotionEvent.eventTimeNanos(event, historyIndex)
        } else if (timeMs in 1L..(Long.MAX_VALUE / 1_000_000L)) {
            timeMs * 1_000_000L
        } else {
            -1L
        }
        nativeTouch(
            action,
            flags,
            event.getPointerId(pointerIndex),
            event.getToolType(pointerIndex),
            event.buttonState,
            x,
            y,
            pressure,
            tilt,
            orientation,
            major,
            minor,
            timeMs,
            timeNs,
        )
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        if (detached) return super.onTouchEvent(event)
        val action = event.actionMasked
        val flags = event.flags
        val count = event.pointerCount
        when (action) {
            MotionEvent.ACTION_DOWN -> {
                if (count <= 0) return false
                mousePrimaryPressed = event.getToolType(0) == MotionEvent.TOOL_TYPE_MOUSE &&
                    (event.buttonState and MotionEvent.BUTTON_PRIMARY) != 0
                emitPointerSample(action, flags, event, 0, event.getX(0), event.getY(0), event.eventTime)
                return true
            }
            MotionEvent.ACTION_POINTER_DOWN -> {
                val idx = event.actionIndex
                if (idx !in 0 until count) return false
                emitPointerSample(action, flags, event, idx, event.getX(idx), event.getY(idx), event.eventTime)
                return true
            }
            MotionEvent.ACTION_MOVE -> {
                val history = event.historySize
                for (h in 0 until history) {
                    val t = event.getHistoricalEventTime(h)
                    for (p in 0 until count) {
                        emitPointerSample(
                            MotionEvent.ACTION_MOVE,
                            flags,
                            event,
                            p,
                            event.getHistoricalX(p, h),
                            event.getHistoricalY(p, h),
                            t,
                            h,
                        )
                    }
                }
                val t = event.eventTime
                for (p in 0 until count) {
                    emitPointerSample(MotionEvent.ACTION_MOVE, flags, event, p, event.getX(p), event.getY(p), t)
                }
                return true
            }
            MotionEvent.ACTION_POINTER_UP -> {
                val idx = event.actionIndex
                if (idx !in 0 until count) return false
                emitPointerSample(action, flags, event, idx, event.getX(idx), event.getY(idx), event.eventTime)
                return true
            }
            MotionEvent.ACTION_UP -> {
                if (count <= 0) return false
                val isPrimaryMouseRelease = mousePrimaryPressed
                mousePrimaryPressed = false
                emitPointerSample(action, flags, event, 0, event.getX(0), event.getY(0), event.eventTime)
                if ((flags and FLAG_CANCELED) == 0 &&
                    (event.getToolType(0) != MotionEvent.TOOL_TYPE_MOUSE || isPrimaryMouseRelease)
                ) {
                    performClick()
                }
                return true
            }
            MotionEvent.ACTION_CANCEL -> {
                mousePrimaryPressed = false
                val t = event.eventTime
                for (p in 0 until count) {
                    emitPointerSample(MotionEvent.ACTION_CANCEL, flags, event, p, event.getX(p), event.getY(p), t)
                }
                return true
            }
            else -> return super.onTouchEvent(event)
        }
    }

    override fun onHoverEvent(event: MotionEvent): Boolean {
        if (detached) return super.onHoverEvent(event)
        val action = event.actionMasked
        if (event.pointerCount <= 0) return super.onHoverEvent(event)
        val tool = event.getToolType(0)
        if (tool != MotionEvent.TOOL_TYPE_STYLUS &&
            tool != MotionEvent.TOOL_TYPE_ERASER &&
            tool != MotionEvent.TOOL_TYPE_MOUSE
        ) {
            return super.onHoverEvent(event)
        }
        return when (action) {
            MotionEvent.ACTION_HOVER_ENTER,
            MotionEvent.ACTION_HOVER_MOVE,
            MotionEvent.ACTION_HOVER_EXIT -> {
                emitPointerSample(action, event.flags, event, 0, event.getX(0), event.getY(0), event.eventTime)
                true
            }
            else -> super.onHoverEvent(event)
        }
    }

    override fun onGenericMotionEvent(event: MotionEvent): Boolean {
        if (detached) return super.onGenericMotionEvent(event)
        if (!event.isFromSource(InputDevice.SOURCE_CLASS_POINTER)) {
            return super.onGenericMotionEvent(event)
        }
        if (event.pointerCount <= 0) return super.onGenericMotionEvent(event)
        return when (event.actionMasked) {
            MotionEvent.ACTION_SCROLL -> {
                val hScroll = event.getAxisValue(MotionEvent.AXIS_HSCROLL)
                val vScroll = event.getAxisValue(MotionEvent.AXIS_VSCROLL)
                if (hScroll == 0f && vScroll == 0f) {
                    return super.onGenericMotionEvent(event)
                }
                val vc = ViewConfiguration.get(context)
                val hFactorPx = if (Build.VERSION.SDK_INT >= 26) vc.scaledHorizontalScrollFactor else 0f
                val vFactorPx = if (Build.VERSION.SDK_INT >= 26) vc.scaledVerticalScrollFactor else 0f
                nativeScroll(
                    event.getX(0),
                    event.getY(0),
                    hScroll,
                    vScroll,
                    hFactorPx,
                    vFactorPx,
                    event.metaState,
                )
                true
            }
            MotionEvent.ACTION_BUTTON_PRESS,
            MotionEvent.ACTION_BUTTON_RELEASE -> {
                if (Build.VERSION.SDK_INT < 23 || event.getToolType(0) != MotionEvent.TOOL_TYPE_MOUSE) {
                    return super.onGenericMotionEvent(event)
                }
                val button = event.actionButton
                if (button == 0) return super.onGenericMotionEvent(event)
                val pressed = event.actionMasked == MotionEvent.ACTION_BUTTON_PRESS
                if (pressed) {
                    if (button == MotionEvent.BUTTON_PRIMARY) {
                        mousePrimaryPressed = true
                    }
                } else if (button == MotionEvent.BUTTON_PRIMARY) {
                    mousePrimaryPressed = event.buttonState == 0
                } else if (event.buttonState == 0) {
                    mousePrimaryPressed = false
                }
                nativeMouseButton(
                    pressed,
                    event.getPointerId(0),
                    button,
                    event.getX(0),
                    event.getY(0),
                )
                true
            }
            MotionEvent.ACTION_HOVER_ENTER,
            MotionEvent.ACTION_HOVER_MOVE,
            MotionEvent.ACTION_HOVER_EXIT -> onHoverEvent(event)
            else -> super.onGenericMotionEvent(event)
        }
    }

    override fun onPointerCaptureChange(hasCapture: Boolean) {
        if (Build.VERSION.SDK_INT >= 26) {
            super.onPointerCaptureChange(hasCapture)
        }
        pointerCaptureRequested = false
        pointerCaptured = hasCapture
        if (!detached) {
            nativePointerCaptureChanged(hasCapture)
        }
    }

    override fun onWindowFocusChanged(hasWindowFocus: Boolean) {
        super.onWindowFocusChanged(hasWindowFocus)
        if (!hasWindowFocus && !detached && Build.VERSION.SDK_INT >= 26) {
            if (pointerCaptureRequested || pointerCaptured) {
                releasePointerCaptureIfNeeded()
                nativePointerCaptureChanged(false)
            }
        }
    }

    override fun onFocusChanged(gainFocus: Boolean, direction: Int, previouslyFocusedRect: Rect?) {
        super.onFocusChanged(gainFocus, direction, previouslyFocusedRect)
        if (!gainFocus && !detached && Build.VERSION.SDK_INT >= 26 && pointerCaptureRequested && !pointerCaptured) {
            pointerCaptureRequested = false
            nativePointerCaptureChanged(false)
        }
    }

    private fun releasePointerCaptureIfNeeded() {
        pointerCaptureRequested = false
        pointerCaptured = false
        if (Build.VERSION.SDK_INT >= 26 && hasPointerCapture()) {
            releasePointerCapture()
        }
    }

    private fun emitCapturedRelativeMotion(event: MotionEvent, isMouseRelative: Boolean) {
        var dx = 0f
        var dy = 0f
        val history = event.historySize
        if (isMouseRelative) {
            for (h in 0 until history) {
                val hx = event.getHistoricalX(0, h)
                val hy = event.getHistoricalY(0, h)
                if (hx.isFinite() && hy.isFinite()) {
                    dx += hx
                    dy += hy
                }
            }
            val cx = event.getX(0)
            val cy = event.getY(0)
            if (cx.isFinite() && cy.isFinite()) {
                dx += cx
                dy += cy
            }
        } else {
            for (h in 0 until history) {
                val hx = event.getHistoricalAxisValue(MotionEvent.AXIS_RELATIVE_X, 0, h)
                val hy = event.getHistoricalAxisValue(MotionEvent.AXIS_RELATIVE_Y, 0, h)
                if (hx.isFinite() && hy.isFinite()) {
                    dx += hx
                    dy += hy
                }
            }
            val cx = event.getAxisValue(MotionEvent.AXIS_RELATIVE_X, 0)
            val cy = event.getAxisValue(MotionEvent.AXIS_RELATIVE_Y, 0)
            if (cx.isFinite() && cy.isFinite()) {
                dx += cx
                dy += cy
            }
        }
        if (dx != 0f || dy != 0f) {
            nativePointerMotion(dx, dy)
        }
    }

    override fun onCapturedPointerEvent(event: MotionEvent): Boolean {
        if (Build.VERSION.SDK_INT < 26) return false
        if (detached) return super.onCapturedPointerEvent(event)
        if (event.pointerCount <= 0) return super.onCapturedPointerEvent(event)
        val isMouseRelative = event.isFromSource(InputDevice.SOURCE_MOUSE_RELATIVE)
        val isTouchpad = !isMouseRelative && event.isFromSource(InputDevice.SOURCE_TOUCHPAD)
        if (!isMouseRelative && !isTouchpad) {
            return super.onCapturedPointerEvent(event)
        }
        return when (val action = event.actionMasked) {
            MotionEvent.ACTION_MOVE,
            MotionEvent.ACTION_HOVER_MOVE -> {
                emitCapturedRelativeMotion(event, isMouseRelative)
                true
            }
            MotionEvent.ACTION_SCROLL -> {
                val hScroll = event.getAxisValue(MotionEvent.AXIS_HSCROLL)
                val vScroll = event.getAxisValue(MotionEvent.AXIS_VSCROLL)
                if (hScroll != 0f || vScroll != 0f) {
                    val vc = ViewConfiguration.get(context)
                    nativeScroll(
                        0f,
                        0f,
                        hScroll,
                        vScroll,
                        vc.scaledHorizontalScrollFactor,
                        vc.scaledVerticalScrollFactor,
                        event.metaState,
                    )
                }
                true
            }
            MotionEvent.ACTION_BUTTON_PRESS,
            MotionEvent.ACTION_BUTTON_RELEASE -> {
                val button = event.actionButton
                if (button != 0) {
                    val pressed = action == MotionEvent.ACTION_BUTTON_PRESS
                    nativeMouseButton(pressed, event.getPointerId(0), button, 0f, 0f)
                }
                true
            }
            MotionEvent.ACTION_DOWN,
            MotionEvent.ACTION_UP -> {
                nativeTouch(
                    action,
                    event.flags,
                    event.getPointerId(0),
                    MotionEvent.TOOL_TYPE_MOUSE,
                    event.buttonState,
                    0f,
                    0f,
                    -1f,
                    0f,
                    0f,
                    0f,
                    0f,
                    event.eventTime,
                    -1L,
                )
                true
            }
            MotionEvent.ACTION_CANCEL -> {
                mousePrimaryPressed = false
                nativeTouch(
                    MotionEvent.ACTION_CANCEL,
                    event.flags,
                    event.getPointerId(0),
                    MotionEvent.TOOL_TYPE_MOUSE,
                    0,
                    0f,
                    0f,
                    -1f,
                    0f,
                    0f,
                    0f,
                    0f,
                    event.eventTime,
                    -1L,
                )
                true
            }
            else -> super.onCapturedPointerEvent(event)
        }
    }

    private fun activeDisplay(): Display? {
        val viewDisplay = display
        if (viewDisplay != null) return viewDisplay
        if (Build.VERSION.SDK_INT >= 30) {
            return try {
                context.display
            } catch (_: Throwable) {
                null
            }
        }
        return null
    }

    /** Called by Rust (UI thread) to align ADPF target work duration with the active display refresh rate. */
    fun targetRefreshHz(): Float = maxDisplayRefreshHz()

    private fun maxDisplayRefreshHz(): Float {
        val d = activeDisplay() ?: return 0f
        val fallback = d.refreshRate
        var best = if (fallback.isFinite() && fallback > 0f) fallback else 0f
        if (Build.VERSION.SDK_INT < 23) return best
        try {
            val current = d.mode
            val w = current.physicalWidth
            val h = current.physicalHeight
            for (mode in d.supportedModes) {
                if (mode.physicalWidth == w && mode.physicalHeight == h) {
                    val hz = mode.refreshRate
                    if (hz.isFinite() && hz > best) {
                        best = hz
                    }
                }
            }
        } catch (_: Throwable) {
            // Fall back to Display.getRefreshRate() when a virtual display omits mode lists.
        }
        return best
    }

    private fun applySurfaceFrameRate(surface: Surface?, hz: Float) {
        if (Build.VERSION.SDK_INT < 30) return
        if (surface == null || !surface.isValid) {
            if (hz == 0f) votedRefreshHz = 0f
            return
        }
        if (votedRefreshHz == hz) return
        try {
            if (Build.VERSION.SDK_INT >= 31) {
                surface.setFrameRate(
                    hz,
                    Surface.FRAME_RATE_COMPATIBILITY_DEFAULT,
                    Surface.CHANGE_FRAME_RATE_ONLY_IF_SEAMLESS,
                )
            } else {
                surface.setFrameRate(hz, Surface.FRAME_RATE_COMPATIBILITY_DEFAULT)
            }
            votedRefreshHz = hz
        } catch (_: Throwable) {
            // Ignore environments or mock surfaces that refuse frame-rate votes.
        }
    }

    private fun voteHighRefreshRate(surface: Surface?) {
        if (Build.VERSION.SDK_INT < 30) return
        val targetHz = maxDisplayRefreshHz()
        if (targetHz > BASE_REFRESH_HZ) {
            applySurfaceFrameRate(surface, targetHz)
        } else {
            clearRefreshRateVote(surface)
        }
    }

    private fun clearRefreshRateVote(surface: Surface?) {
        if (votedRefreshHz <= 0f) return
        applySurfaceFrameRate(surface, 0f)
    }

    private fun attachSurface(holder: SurfaceHolder, widthPx: Int, heightPx: Int): Boolean {
        if (detached) return false
        votedRefreshHz = 0f
        voteHighRefreshRate(holder.surface)
        val attached = nativeSurfaceCreated(holder.surface, widthPx, heightPx, density(), isDarkMode())
        surfaceAttached = attached
        if (attached && lastRenderError != null) {
            lastRenderError = null
            onRenderErrorClearedInternal?.invoke()
        }
        return attached
    }

    override fun surfaceCreated(holder: SurfaceHolder) {
        if (detached) return
        val frame = holder.surfaceFrame
        val w = if (frame.width() > 0) frame.width() else width
        val h = if (frame.height() > 0) frame.height() else height
        attachSurface(holder, w, h)
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
        if (detached) return
        if (!surfaceAttached && holder.surface.isValid) {
            attachSurface(holder, width, height)
            return
        }
        voteHighRefreshRate(holder.surface)
        nativeSurfaceChanged(width, height, density())
    }

    override fun surfaceRedrawNeeded(holder: SurfaceHolder) {
        if (detached) return
        if (!surfaceAttached && holder.surface.isValid) {
            surfaceCreated(holder)
        } else {
            nativeWake()
        }
    }

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        surfaceAttached = false
        mousePrimaryPressed = false
        releasePointerCaptureIfNeeded()
        votedRefreshHz = 0f
        selectionOverlay?.dismissAll()
        cancelFrame()
        if (!detached) {
            nativeSurfaceDestroyed()
        }
    }

    override fun doFrame(frameTimeNanos: Long) {
        postedVsyncCallback = false
        handleChoreographerFrame(frameTimeNanos, 0L)
    }

    private fun handleChoreographerFrame(frameTimeNanos: Long, expectedPresentNanos: Long) {
        frameScheduled = false
        if (detached) return
        nativeFrame(frameTimeNanos, expectedPresentNanos)
    }

    private fun postChoreographerFrame() {
        val choreographer = Choreographer.getInstance()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            val posted = try {
                val callback = vsyncCallback ?: Api33Choreographer.create { frameTimeNanos, expectedPresentNanos ->
                    postedVsyncCallback = false
                    handleChoreographerFrame(frameTimeNanos, expectedPresentNanos)
                }.also { vsyncCallback = it }
                postedVsyncCallback = true
                Api33Choreographer.post(choreographer, callback)
                true
            } catch (_: Throwable) {
                postedVsyncCallback = false
                false
            }
            if (posted) return
        }
        postedVsyncCallback = false
        choreographer.postFrameCallback(this)
    }

    private fun removeChoreographerFrame() {
        val choreographer = Choreographer.getInstance()
        if (postedVsyncCallback) {
            postedVsyncCallback = false
            val callback = vsyncCallback
            if (callback != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                try {
                    Api33Choreographer.remove(choreographer, callback)
                } catch (_: Throwable) {
                }
            }
        }
        choreographer.removeFrameCallback(this)
    }

    /** Called by Rust (UI thread) when a redraw is needed on the next vsync. */
    fun scheduleFrame() {
        if (detached || frameScheduled) return
        mainHandler.removeCallbacks(timerWakeRunnable)
        frameScheduled = true
        postChoreographerFrame()
    }

    /**
     * Called by Rust (UI thread) on pause, surface loss, or destroy to stop Choreographer vsync
     * delivery. Leaves `wakeRunnable` and `timerWakeRunnable` intact so cross-thread wakes and
     * background `AppSpec::poll` timers survive `onPause` / `surfaceDestroyed` while the process
     * stays alive (for example under a foreground service); teardown removes all callbacks in
     * [teardownViewCallbacks], and idle/resume paths disarm timers via [cancelWakeTimer].
     */
    fun cancelFrame() {
        if (frameScheduled) {
            frameScheduled = false
            removeChoreographerFrame()
        }
        cancelA11yWake()
    }

    /** Called by Rust (UI thread) to cancel any pending delayed runtime wake timer. */
    fun cancelWakeTimer() {
        mainHandler.removeCallbacks(timerWakeRunnable)
    }

    /** Called by Rust (UI thread) when a runtime timer needs a wake after [delayMs] ms. */
    fun scheduleWakeAfter(delayMs: Long) {
        if (detached) return
        mainHandler.removeCallbacks(timerWakeRunnable)
        mainHandler.postDelayed(timerWakeRunnable, delayMs.coerceAtLeast(1L))
    }

    /** Called by Rust (UI thread) when scroll-paced accessibility sync needs a delayed wake. */
    fun scheduleA11yWakeAfter(attempt: Long, delayMs: Long) {
        if (detached) return
        cancelA11yWake()
        val runnable = Runnable {
            a11yWakeRunnable = null
            if (!detached) nativeA11yWake(attempt)
        }
        a11yWakeRunnable = runnable
        mainHandler.postDelayed(runnable, delayMs.coerceAtLeast(1L))
    }

    /** Called by Rust (UI thread) to cancel any pending scroll-paced accessibility wake. */
    fun cancelA11yWake() {
        a11yWakeRunnable?.let { mainHandler.removeCallbacks(it) }
        a11yWakeRunnable = null
    }

    /** Called by Rust (UI thread) when a titled pane (dialog, sheet, or page) changes on API 28+. */
    fun sendA11yPaneEvent(
        virtualViewId: Int,
        changeType: Int,
        title: String?,
        className: String?,
    ) {
        if (detached || Build.VERSION.SDK_INT < 28) return
        if (accessibilityManager?.isEnabled != true) return
        val viewParent = parent ?: return
        @Suppress("DEPRECATION")
        val event = AccessibilityEvent.obtain(AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED)
        event.packageName = context.packageName
        if (!className.isNullOrEmpty()) {
            event.className = className
        }
        event.setSource(this, virtualViewId)
        event.contentChangeTypes = changeType
        if (!title.isNullOrEmpty()) {
            event.text.add(title)
        }
        viewParent.requestSendAccessibilityEvent(this, event)
    }

    /** Called by Rust from any thread (via JNI) when a [Waker] or [AppHandle] wakes the app. */
    fun postWake() {
        if (!detached) {
            mainHandler.post(wakeRunnable)
        }
    }

    /**
     * Called by Rust (UI thread) after a drawn frame to play one
     * [android.view.HapticFeedbackConstants] effect on this view without override flags, requiring
     * no `VIBRATE` permission and following the system Touch Feedback setting.
     */
    fun performHaptic(feedbackConstant: Int) {
        performHapticFeedback(feedbackConstant)
    }

    private fun getOrCreateSpellChecker(): RuneSpellChecker {
        spellChecker?.let { return it }
        val created = RuneSpellChecker(
            context = context,
            onResult = { requestId, offsetsUtf16, lengthsUtf16, suggestionCounts, flatSuggestions ->
                if (!detached) {
                    nativeSpellCheckResult(
                        requestId,
                        offsetsUtf16,
                        lengthsUtf16,
                        suggestionCounts,
                        flatSuggestions,
                    )
                }
            },
        )
        if (pendingSpellLocale.isNotEmpty()) {
            created.updateLocale(pendingSpellLocale)
        }
        spellChecker = created
        return created
    }

    private fun getOrCreateSelectionOverlay(): RuneSelectionOverlay {
        selectionOverlay?.let { return it }
        val created = RuneSelectionOverlay(
            hostView = this,
            onHandleGrab = { kind, xPx, yPx -> if (!detached) nativeSelectionHandleGrab(kind, xPx, yPx) },
            onHandleMove = { xPx, yPx -> if (!detached) nativeSelectionHandleMove(xPx, yPx) },
            onHandleRelease = { if (!detached) nativeSelectionHandleRelease() },
            onCaretTap = { if (!detached) nativeSelectionCaretTap() },
            onToolbarAction = { action -> if (!detached) nativeSelectionToolbarAction(action) },
        )
        selectionOverlay = created
        return created
    }

    /** Called by Rust during [nativeInit] to bind the process-wide clipboard wrapper. */
    fun getClipboard(): RuneClipboard = clipboardBridge

    /** Called by Rust during [nativeInit] to bind the process-wide Keystore credential store. */
    fun getCredentials(): RuneCredentials = credentialsBridge

    /** Called by Rust during [nativeInit] to bind the process-wide AppWidget refresh bridge. */
    fun getAppWidget(): RuneAppWidget = appWidgetBridge

    /** Called by Rust during [nativeInit] (only with `feature = "calendar"`) to bind [RuneCalendar]. */
    fun getCalendar(): RuneCalendar = calendarBridge

    /**
     * Called by Rust (`rune-spell` Android backend) to dispatch an asynchronous
     * `SpellCheckerSession.getSentenceSuggestions` check. Returns `false` when detached or when
     * no system spell checker is installed or enabled.
     */
    fun requestSpellCheck(requestId: Long, text: String, maxSuggestions: Int): Boolean {
        if (detached) return false
        return getOrCreateSpellChecker().check(requestId, text, maxSuggestions)
    }

    /**
     * Called by Rust (UI thread) when the active window requests a translucent surface
     * (`WindowOptions::default().transparent(true)`) or returns to an opaque one.
     *
     * Sets the [SurfaceHolder] buffer format to [PixelFormat.TRANSLUCENT] (or back to
     * [PixelFormat.OPAQUE]) so SurfaceFlinger composites per-pixel alpha from the GPU swapchain.
     */
    fun setSurfaceTranslucent(translucent: Boolean) {
        if (surfaceTranslucent == translucent) return
        surfaceTranslucent = translucent
        holder.setFormat(if (translucent) PixelFormat.TRANSLUCENT else PixelFormat.OPAQUE)
    }

    /**
     * Called by Rust (UI thread) when the visible page stack's capture-exclusion state changes
     * (`App::exclude_from_capture`, `WindowSpec::exclude_from_capture`, or
     * `WindowHandle::set_exclude_from_capture`).
     *
     * Updates both the hosting [Activity] window's [WindowManager.LayoutParams.FLAG_SECURE] and
     * this [SurfaceView]'s [setSecure] flag so screenshots, screen recordings, casting, and the
     * Recents thumbnail stay aligned with Rune's state without recreating the Activity.
     */
    fun setExcludeFromCapture(exclude: Boolean) {
        if (Looper.myLooper() != Looper.getMainLooper()) {
            mainHandler.post { setExcludeFromCapture(exclude) }
            return
        }
        if (detached) return
        if (excludeFromCapture == exclude) {
            applyWindowSecureFlag(exclude)
            excludeFromCaptureRequested = true
            return
        }
        applyExcludeFromCapture(exclude)
        excludeFromCapture = exclude
        excludeFromCaptureRequested = true
    }

    private fun hostActivity(): Activity? =
        findActivity(context) ?: rootView?.context?.let { findActivity(it) }

    private fun applyWindowSecureFlag(exclude: Boolean) {
        val window = hostActivity()?.window ?: return
        if (exclude) {
            if ((window.attributes.flags and WindowManager.LayoutParams.FLAG_SECURE) == 0) {
                window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
                runeAppliedFlagSecure = true
            }
        } else if (runeAppliedFlagSecure) {
            window.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
            runeAppliedFlagSecure = false
        }
    }

    private fun applyExcludeFromCapture(exclude: Boolean = excludeFromCapture) {
        applyWindowSecureFlag(exclude)
        if (surfaceSecure != exclude) {
            setSecure(exclude)
            surfaceSecure = exclude
            if (surfaceAttached && isAttachedToWindow && visibility == VISIBLE) {
                val hadFocus = hasFocus()
                visibility = INVISIBLE
                visibility = VISIBLE
                if (hadFocus && !hasFocus()) {
                    requestFocus()
                }
            }
        }
    }

    /**
     * Called by Rust (UI thread) when Rune's active hover/drag cursor changes, updating the
     * system mouse [PointerIcon] on Android API 24+ (tablets, ChromeOS, Samsung DeX).
     */
    fun setPointerIconType(iconType: Int) {
        if (detached || Build.VERSION.SDK_INT < 24 || currentPointerIconType == iconType) return
        currentPointerIconType = iconType
        setPointerIcon(PointerIcon.getSystemIcon(context, iconType))
    }

    /**
     * Called by Rust (UI thread) to request or release Android API 26+ pointer capture for
     * `El::pointer_lock`. Reports refusal immediately via [nativePointerCaptureChanged] when the
     * API level is below 26 or the window/view cannot hold focus, because
     * [View.requestPointerCapture] is otherwise a silent no-op.
     */
    fun setPointerCapture(capture: Boolean) {
        if (detached) return
        if (!capture) {
            releasePointerCaptureIfNeeded()
            return
        }
        if (Build.VERSION.SDK_INT < 26 || !hasWindowFocus() || (!hasFocus() && !requestFocus())) {
            pointerCaptureRequested = false
            pointerCaptured = false
            nativePointerCaptureChanged(false)
            return
        }
        if (hasPointerCapture()) {
            pointerCaptureRequested = false
            pointerCaptured = true
            nativePointerCaptureChanged(true)
            return
        }
        pointerCaptureRequested = true
        requestPointerCapture()
    }

    /**
     * Called by Rust (via JNI) to open an `http:`, `https:`, `mailto:`, `tel:`, or `sms:` link
     * using `Intent.ACTION_DIAL` (`tel:`), `Intent.ACTION_SENDTO` (`sms:`), or
     * `Intent.ACTION_VIEW`. Returns `null` on success, or an error string when no app handles
     * the link or the launch fails.
     */
    fun openUrl(url: String): String? {
        val uri = Uri.parse(url)
        val action = when (uri.scheme?.lowercase(java.util.Locale.ROOT)) {
            "tel" -> Intent.ACTION_DIAL
            "sms" -> Intent.ACTION_SENDTO
            else -> Intent.ACTION_VIEW
        }
        val intent = Intent(action, uri)
        val target = findActivity(context)
        if (target == null) {
            intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        return try {
            (target ?: context).startActivity(intent)
            null
        } catch (_: ActivityNotFoundException) {
            "no app opens this link"
        } catch (e: RuntimeException) {
            e.message ?: e.javaClass.simpleName
        }
    }

    /**
     * Called by Rust (via JNI) to open an `http:` or `https:` link in a Chrome Custom Tab
     * (falling back to the default browser when no Custom Tabs provider is installed). Returns
     * `null` on success, or an error string on failure.
     */
    fun openInAppBrowser(url: String): String? {
        return RuneBrowser.openCustomTab(context, url)
    }

    /**
     * Called by Rust (via JNI) to open this app's own page in Android system Settings using
     * `Settings.ACTION_APPLICATION_DETAILS_SETTINGS` and `package:<packageName>`. Returns `null`
     * on success, or an error string when no activity handles the intent or the launch fails.
     */
    fun openAppSettings(): String? {
        val pkg = context.packageName
        if (pkg.isNullOrEmpty()) {
            return "Android package name is unavailable"
        }
        val intent = Intent(
            Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
            Uri.fromParts("package", pkg, null),
        ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        val target = findActivity(context)
        return try {
            (target ?: context).startActivity(intent)
            null
        } catch (_: ActivityNotFoundException) {
            "no app settings activity found"
        } catch (e: RuntimeException) {
            e.message ?: e.javaClass.simpleName
        }
    }

    /**
     * Forwards an incoming URL (custom scheme or Android App Link) to `App::on_open_url`.
     *
     * Returns `true` when the URL was valid and either delivered to a listening app or buffered
     * before startup settled.
     */
    fun handleOpenUrl(url: String?): Boolean {
        if (detached || url.isNullOrBlank()) return false
        return nativeOpenUrl(url)
    }

    /**
     * Extracts the data URI of an [Intent.ACTION_VIEW] intent and forwards it to [handleOpenUrl].
     *
     * Returns `false` for non-`ACTION_VIEW` intents, intents replayed from Android Recents
     * ([Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY]), and intents with null or blank data URIs.
     */
    fun handleViewIntent(intent: Intent?): Boolean {
        if (intent == null) return false
        if (intent.action != Intent.ACTION_VIEW) return false
        if ((intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0) return false
        return handleOpenUrl(intent.dataString)
    }

    /**
     * Extracts shared plain text, subject, HTML, MIME type, and `content://` stream URIs from an
     * [Intent.ACTION_SEND] or [Intent.ACTION_SEND_MULTIPLE] intent and forwards them to
     * `App::on_share`.
     *
     * Returns `false` for non-share intents, intents replayed from Android Recents
     * ([Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY]), detached views, and empty shares.
     */
    fun handleShareIntent(intent: Intent?): Boolean {
        if (detached || intent == null) return false
        val action = intent.action
        if (action != Intent.ACTION_SEND && action != Intent.ACTION_SEND_MULTIPLE) return false
        if ((intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0) return false

        val text = extractSharedText(intent, action)
        val subject = try {
            intent.getCharSequenceExtra(Intent.EXTRA_SUBJECT)?.toString()?.ifEmpty { null }
        } catch (_: Throwable) {
            null
        }
        val html = try {
            intent.getStringExtra(Intent.EXTRA_HTML_TEXT)?.ifEmpty { null }
        } catch (_: Throwable) {
            null
        }
        val mime = intent.type?.ifEmpty { null }
        val uris = extractSharedContentUris(intent, action)

        if (text == null && subject == null && html == null && uris.isEmpty()) {
            return false
        }

        val uriStrings = Array(uris.size) { i -> uris[i].toString() }
        val names = Array(uris.size) { "" }
        val mimes = Array(uris.size) { "" }
        val sizes = LongArray(uris.size) { -1L }
        for (i in uris.indices) {
            val meta = querySharedDocumentMeta(uris[i])
            names[i] = meta.name
            mimes[i] = meta.mime
            sizes[i] = meta.size
        }
        return nativeReceiveShare(text, subject, html, mime, uriStrings, names, mimes, sizes)
    }

    /**
     * Extracts a Rune notification tap payload from [intent] (from `Activity.onCreate` when
     * `savedInstanceState == null`, or `Activity.onNewIntent`), strips the consumed notification
     * extras so the same intent is not replayed, and forwards it to `rune-notify` (or buffers it
     * until `rune-notify` installs its handler).
     *
     * Returns `false` when [intent] is null, this view is detached or destroyed, [intent] was
     * replayed from Android Recents ([Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY]), or [intent]
     * carries neither `dev.rune.notify.NOTIFICATION_PAYLOAD` nor
     * `dev.rune.notify.NOTIFICATION_ID`.
     */
    fun handleNotificationIntent(intent: Intent?): Boolean {
        if (detached || destroyed || intent == null) return false
        val flags = intent.flags
        if ((flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0) return false
        val payload = readNotificationStringExtra(intent, RuneNotificationPayload.EXTRA_NOTIFICATION_PAYLOAD)
        val fallbackId = readNotificationStringExtra(intent, RuneNotificationPayload.EXTRA_NOTIFICATION_ID)
        if (payload == null && fallbackId == null) return false
        val action = readNotificationStringExtra(intent, RuneNotificationPayload.EXTRA_NOTIFICATION_ACTION)
        val nonce = readNotificationStringExtra(intent, RuneNotificationPayload.EXTRA_NOTIFICATION_NONCE)
        removeNotificationExtras(intent)
        return nativeNotifyTap(payload, fallbackId, action, nonce, flags)
    }

    /**
     * Forwards `Activity.onRequestPermissionsResult` for `POST_NOTIFICATIONS`
     * ([REQUEST_CODE_POST_NOTIFICATIONS]) to `rune-notify` and `READ_CALENDAR`
     * ([REQUEST_CODE_READ_CALENDAR]) to `rune::calendar`. Unrelated request codes are ignored
     * and return `false`.
     */
    fun handleRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray,
    ): Boolean {
        if (requestCode == REQUEST_CODE_POST_NOTIFICATIONS) {
            return nativeNotifyPermissionsResult(requestCode, permissions, grantResults)
        }
        if (requestCode == REQUEST_CODE_READ_CALENDAR) {
            val granted = RuneCalendar.isReadCalendarGranted(permissions, grantResults)
            return nativeCalendarPermissionsResult(requestCode, granted)
        }
        return false
    }

    /**
     * Clears [activity] as the active notification host when it matches the currently attached
     * [Activity] (leaving a newer replacement [Activity] untouched after configuration changes).
     */
    fun detachNotificationActivity(activity: Activity) {
        nativeNotifyDetachActivity(activity)
    }

    private fun readNotificationStringExtra(intent: Intent, key: String): String? = try {
        intent.getStringExtra(key)
    } catch (_: Throwable) {
        null
    }

    private fun removeNotificationExtras(intent: Intent) {
        try {
            intent.removeExtra(RuneNotificationPayload.EXTRA_NOTIFICATION_PAYLOAD)
            intent.removeExtra(RuneNotificationPayload.EXTRA_NOTIFICATION_ID)
            intent.removeExtra(RuneNotificationPayload.EXTRA_NOTIFICATION_ACTION)
            intent.removeExtra(RuneNotificationPayload.EXTRA_NOTIFICATION_NONCE)
        } catch (_: Throwable) {
            // Ignore malformed or unparcelable third-party extras bundles.
        }
    }

    private fun extractSharedText(intent: Intent, action: String): String? {
        val single = try {
            intent.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString()?.ifEmpty { null }
        } catch (_: Throwable) {
            null
        }
        if (single != null) return single
        if (action == Intent.ACTION_SEND_MULTIPLE) {
            val list = try {
                intent.getCharSequenceArrayListExtra(Intent.EXTRA_TEXT)
            } catch (_: Throwable) {
                null
            }
            if (list != null && list.isNotEmpty()) {
                val joined = list.mapNotNull { it?.toString()?.ifEmpty { null } }.joinToString("\n")
                if (joined.isNotEmpty()) return joined
            }
        }
        return null
    }

    private fun extractSharedContentUris(intent: Intent, action: String): List<Uri> {
        val seen = LinkedHashSet<String>()
        val result = ArrayList<Uri>()
        fun addUri(uri: Uri?): Boolean {
            if (result.size >= MAX_SHARED_FILES) return false
            if (uri == null) return true
            val scheme = uri.scheme ?: return true
            if (!scheme.equals("content", ignoreCase = true)) return true
            val key = uri.toString()
            if (key.isNotEmpty() && seen.add(key)) {
                result.add(uri)
            }
            return result.size < MAX_SHARED_FILES
        }

        if (action == Intent.ACTION_SEND) {
            val single = try {
                if (Build.VERSION.SDK_INT >= 33) {
                    intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)
                } else {
                    @Suppress("DEPRECATION")
                    intent.getParcelableExtra(Intent.EXTRA_STREAM) as? Uri
                }
            } catch (_: Throwable) {
                null
            }
            addUri(single)
        } else {
            val multiple = try {
                if (Build.VERSION.SDK_INT >= 33) {
                    intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri::class.java)
                } else {
                    @Suppress("DEPRECATION")
                    intent.getParcelableArrayListExtra<Uri>(Intent.EXTRA_STREAM)
                }
            } catch (_: Throwable) {
                null
            }
            if (multiple != null && multiple.isNotEmpty()) {
                for (uri in multiple) {
                    if (!addUri(uri)) break
                }
            } else {
                val fallbackSingle = try {
                    if (Build.VERSION.SDK_INT >= 33) {
                        intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)
                    } else {
                        @Suppress("DEPRECATION")
                        intent.getParcelableExtra(Intent.EXTRA_STREAM) as? Uri
                    }
                } catch (_: Throwable) {
                    null
                }
                addUri(fallbackSingle)
            }
        }

        if (result.size < MAX_SHARED_FILES) {
            val clip = intent.clipData
            if (clip != null) {
                for (i in 0 until clip.itemCount) {
                    if (!addUri(clip.getItemAt(i)?.uri)) break
                }
            }
        }
        return result
    }

    private class SharedDocumentMeta(
        val name: String,
        val mime: String,
        val size: Long,
    )

    private fun querySharedDocumentMeta(uri: Uri): SharedDocumentMeta {
        var displayName: String? = null
        var size = -1L
        val resolver = context.applicationContext.contentResolver
        try {
            resolver.query(
                uri,
                arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE),
                null,
                null,
                null,
            )?.use { cursor ->
                if (cursor.moveToFirst()) {
                    val nameIdx = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                    if (nameIdx >= 0 && !cursor.isNull(nameIdx)) {
                        val candidate = cursor.getString(nameIdx)
                        if (!candidate.isNullOrEmpty()) {
                            displayName = candidate
                        }
                    }
                    val sizeIdx = cursor.getColumnIndex(OpenableColumns.SIZE)
                    if (sizeIdx >= 0 && !cursor.isNull(sizeIdx)) {
                        val candidate = cursor.getLong(sizeIdx)
                        if (candidate >= 0L) {
                            size = candidate
                        }
                    }
                }
            }
        } catch (_: Throwable) {
            // Fall back to URI segment / unknown size when a provider refuses metadata queries.
        }
        val mime = try {
            resolver.getType(uri).orEmpty()
        } catch (_: Throwable) {
            ""
        }
        val finalName = displayName
            ?: uri.lastPathSegment
                ?.substringAfterLast('/')
                ?.substringAfterLast(':')
                ?.ifEmpty { null }
            ?: "document"
        return SharedDocumentMeta(name = finalName, mime = mime, size = size)
    }

    private fun findActivity(ctx: Context): Activity? {
        var cur: Context? = ctx
        while (cur is ContextWrapper) {
            if (cur is Activity) return cur
            cur = cur.baseContext
        }
        return null
    }

    /**
     * Called by Rust (UI thread) when the app invokes `Tx::pick_file`, `Tx::pick_files`, or
     * `Tx::pick_save_file`.
     */
    fun startDocumentPick(
        requestId: Long,
        isSave: Boolean,
        multiple: Boolean,
        fileName: String,
        mimeType: String,
        extraMimeTypes: Array<String>,
    ) {
        val intent = if (isSave) {
            Intent(Intent.ACTION_CREATE_DOCUMENT).apply {
                addCategory(Intent.CATEGORY_OPENABLE)
                type = mimeType.ifEmpty { "application/octet-stream" }
                if (fileName.isNotEmpty()) {
                    putExtra(Intent.EXTRA_TITLE, fileName)
                }
            }
        } else {
            Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
                addCategory(Intent.CATEGORY_OPENABLE)
                type = mimeType.ifEmpty { "*/*" }
                if (extraMimeTypes.isNotEmpty()) {
                    putExtra(Intent.EXTRA_MIME_TYPES, extraMimeTypes)
                }
                if (multiple) {
                    putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true)
                }
            }
        }
        val launcher = onDocumentPick
        if (launcher == null) {
            nativeFilePickError(requestId, "no Android document picker launcher is registered on RuneView")
            return
        }
        try {
            launcher(requestId, intent)
        } catch (t: Throwable) {
            nativeFilePickError(requestId, t.message ?: t.javaClass.simpleName)
        }
    }

    /**
     * Opens a SAF `content://` URI with [mode] (`"r"` or `"wt"`) and returns a live
     * [ParcelFileDescriptor] owned by the caller.
     *
     * Keeping the [ParcelFileDescriptor] open until after the caller closes its file stream and
     * then calling [ParcelFileDescriptor.close] preserves Android's provider close-notification
     * channel (so MediaStore rescans written files after the last byte and cloud providers commit
     * completed uploads), unlike [ParcelFileDescriptor.detachFd] which signals detachment
     * immediately. Called by Rust from worker threads via JNI.
     */
    fun openDocument(uriString: String, mode: String): ParcelFileDescriptor {
        val uri = Uri.parse(uriString)
        val scheme = uri.scheme
        if (scheme == null || !scheme.equals("content", ignoreCase = true) || uri.authority.isNullOrEmpty()) {
            throw SecurityException("only content:// URIs are supported")
        }
        return context.applicationContext.contentResolver.openFileDescriptor(uri, mode)
            ?: throw IOException("ContentResolver returned null descriptor for $uriString")
    }

    /** Forwards a raw [Activity.onActivityResult] from a document picker back to Rust. */
    fun onDocumentPickActivityResult(requestId: Long, resultCode: Int, data: Intent?) {
        if (resultCode != Activity.RESULT_OK || data == null) {
            nativeFilePickCancelled(requestId)
            return
        }
        val uris = ArrayList<Uri>()
        val clip = data.clipData
        if (clip != null && clip.itemCount > 0) {
            for (i in 0 until clip.itemCount) {
                clip.getItemAt(i)?.uri?.let { uris.add(it) }
            }
        } else {
            data.data?.let { uris.add(it) }
        }
        if (uris.isEmpty()) {
            nativeFilePickCancelled(requestId)
            return
        }
        deliverDocumentPick(requestId, uris)
    }

    /** Delivers one or more picked document [Uri]s back to Rust. */
    fun deliverDocumentPick(requestId: Long, uris: List<Uri>) {
        if (uris.isEmpty()) {
            nativeFilePickCancelled(requestId)
            return
        }
        val uriStrings = Array(uris.size) { i -> uris[i].toString() }
        val names = Array(uris.size) { "" }
        val mimes = Array(uris.size) { "" }
        val sizes = LongArray(uris.size) { -1L }
        for (i in uris.indices) {
            val meta = querySharedDocumentMeta(uris[i])
            names[i] = meta.name
            mimes[i] = meta.mime
            sizes[i] = meta.size
        }
        nativeFilePickResult(requestId, uriStrings, names, mimes, sizes)
    }

    /** Delivers a user cancellation for [requestId] back to Rust. */
    fun deliverDocumentPickCancelled(requestId: Long) {
        nativeFilePickCancelled(requestId)
    }

    /** Delivers a launcher or picker error for [requestId] back to Rust. */
    fun deliverDocumentPickError(requestId: Long, message: String) {
        nativeFilePickError(requestId, message)
    }

    /** Called by Rust (UI thread) when the app invokes `Tx::pick_photos`. */
    fun startPhotoPick(requestId: Long, filter: Int, selectionLimit: Int) {
        val photoLauncher = onPhotoPick
        if (photoLauncher != null) {
            RunePhotoPicker.start(this, requestId, filter, selectionLimit, photoLauncher)
            return
        }
        val docLauncher = onDocumentPick
        if (docLauncher != null) {
            val fallbackIntent = RunePhotoPicker.buildIntent(
                RunePhotoPicker.planFallbackSpec(filter, selectionLimit),
            )
            try {
                docLauncher(requestId, fallbackIntent)
            } catch (t: Throwable) {
                nativeFilePickError(requestId, t.message ?: t.javaClass.simpleName)
            }
            return
        }
        nativeFilePickError(requestId, "no Android photo picker launcher is registered on RuneView")
    }

    /** Forwards a raw [Activity.onActivityResult] from a photo picker back to Rust. */
    fun onPhotoPickActivityResult(requestId: Long, resultCode: Int, data: Intent?): Boolean {
        return RunePhotoPicker.onActivityResult(requestId, resultCode, data)
    }

    /**
     * Rebinds a surviving photo pick session to this recreated view after a configuration change.
     * Returns `true` if a session existed for [requestId] (flushing any buffered outcome).
     */
    fun rebindPendingPhotoPick(requestId: Long): Boolean {
        return RunePhotoPicker.rebind(requestId, this)
    }

    /** Delivers one or more picked photo [Uri]s back to Rust. */
    fun deliverPhotoPickResult(requestId: Long, uris: List<Uri>) {
        val raw = ArrayList<String>(uris.size)
        for (uri in uris) {
            raw.add(uri.toString())
        }
        RunePhotoPicker.complete(this, requestId, PhotoPickOutcome.Picked(raw))
    }

    /** Delivers a user cancellation for photo pick [requestId] back to Rust. */
    fun deliverPhotoPickCancelled(requestId: Long) {
        RunePhotoPicker.complete(this, requestId, PhotoPickOutcome.Cancelled)
    }

    /** Delivers a launcher or picker error for photo pick [requestId] back to Rust. */
    fun deliverPhotoPickError(requestId: Long, message: String) {
        RunePhotoPicker.complete(this, requestId, PhotoPickOutcome.Error(message))
    }

    internal fun dispatchPhotoPickResult(requestId: Long, outcome: PhotoPickOutcome) {
        if (detached) return
        onPhotoPickFinished?.invoke(requestId)
        when (outcome) {
            is PhotoPickOutcome.Picked -> {
                val parsed = ArrayList<Uri>(outcome.uris.size)
                for (uriStr in outcome.uris) {
                    parsed.add(Uri.parse(uriStr))
                }
                deliverDocumentPick(requestId, parsed)
            }
            is PhotoPickOutcome.Cancelled -> nativeFilePickCancelled(requestId)
            is PhotoPickOutcome.Error -> nativeFilePickError(requestId, outcome.message)
        }
    }

    /** Called by Rust (UI thread) when the app invokes `Tx::share`. */
    fun startShare(
        requestId: Long,
        title: String?,
        text: String?,
        filePaths: Array<String>,
        fileNames: Array<String>,
        fileMimes: Array<String>,
    ) {
        RuneShare.start(
            view = this,
            context = context,
            requestId = requestId,
            title = title,
            text = text,
            filePaths = filePaths,
            fileNames = fileNames,
            fileMimes = fileMimes,
            launcher = onShare,
            hostActivity = findActivity(context),
        )
    }

    /**
     * Notifies a pending share session that [Activity.onActivityResult] returned for [requestId].
     * Returns `true` if [requestId] matched an active session (still settling or just finished).
     */
    fun onShareActivityResult(requestId: Long): Boolean {
        return RuneShare.onActivityResult(requestId)
    }

    /**
     * Rebinds a surviving share session to this recreated view after a configuration change.
     * Returns `true` if a session existed for [requestId] (flushing any buffered outcome).
     */
    fun rebindPendingShare(requestId: Long): Boolean {
        return RuneShare.rebind(requestId, this)
    }

    /** Delivers a chosen share target component string for [requestId] back to Rust. */
    fun deliverShareChosen(requestId: Long, component: String) {
        RuneShare.complete(this, requestId, RuneShare.STATUS_CHOSEN, component)
    }

    /** Delivers share-sheet dismissal (`Ok(None)`) for [requestId] back to Rust. */
    fun deliverShareDismissed(requestId: Long) {
        RuneShare.complete(this, requestId, RuneShare.STATUS_DISMISSED, null)
    }

    /** Delivers a share failure for [requestId] back to Rust. */
    fun deliverShareFailed(requestId: Long, message: String) {
        RuneShare.complete(this, requestId, RuneShare.STATUS_FAILED, message)
    }

    /** Delivers `ShareError::Busy` for [requestId] when another share sheet is already open. */
    fun deliverShareBusy(requestId: Long) {
        RuneShare.complete(this, requestId, RuneShare.STATUS_BUSY, null)
    }

    internal fun dispatchShareResult(requestId: Long, status: Int, value: String?) {
        if (detached) return
        onShareFinished?.invoke(requestId)
        nativeShareResult(requestId, status, value)
    }

    /** Called by Rust (UI thread) when the app invokes `Tx::request_user_presence`. */
    fun startUserPresence(
        requestId: Long,
        reason: String,
        cancelLabel: String?,
        allowDeviceCredential: Boolean,
    ) {
        val launcher = onUserPresence
        if (launcher == null) {
            nativeUserPresenceResult(requestId, USER_PRESENCE_UNAVAILABLE, null)
            return
        }
        try {
            launcher(requestId, reason, cancelLabel, allowDeviceCredential)
        } catch (t: Throwable) {
            nativeUserPresenceResult(
                requestId,
                USER_PRESENCE_FAILED,
                t.message ?: t.javaClass.simpleName,
            )
        }
    }

    /** Forwards a `KeyguardManager.createConfirmDeviceCredentialIntent` activity result. */
    fun onUserPresenceActivityResult(requestId: Long, resultCode: Int) {
        if (resultCode == Activity.RESULT_OK) {
            deliverUserPresenceSuccess(requestId)
        } else {
            deliverUserPresenceCancelled(requestId)
        }
    }

    /** Delivers successful user-presence verification for [requestId] back to Rust. */
    fun deliverUserPresenceSuccess(requestId: Long) {
        nativeUserPresenceResult(requestId, USER_PRESENCE_OK, null)
    }

    /** Delivers `UserPresenceError::Unavailable` for [requestId] back to Rust. */
    fun deliverUserPresenceUnavailable(requestId: Long) {
        nativeUserPresenceResult(requestId, USER_PRESENCE_UNAVAILABLE, null)
    }

    /** Delivers `UserPresenceError::NotEnrolled` for [requestId] back to Rust. */
    fun deliverUserPresenceNotEnrolled(requestId: Long) {
        nativeUserPresenceResult(requestId, USER_PRESENCE_NOT_ENROLLED, null)
    }

    /** Delivers `UserPresenceError::Cancelled` for [requestId] back to Rust. */
    fun deliverUserPresenceCancelled(requestId: Long) {
        nativeUserPresenceResult(requestId, USER_PRESENCE_CANCELLED, null)
    }

    /** Delivers `UserPresenceError::LockedOut` for [requestId] back to Rust. */
    fun deliverUserPresenceLockedOut(requestId: Long) {
        nativeUserPresenceResult(requestId, USER_PRESENCE_LOCKED_OUT, null)
    }

    /** Delivers `UserPresenceError::Failed` with [message] for [requestId] back to Rust. */
    fun deliverUserPresenceFailed(requestId: Long, message: String) {
        nativeUserPresenceResult(requestId, USER_PRESENCE_FAILED, message)
    }

    /** Called by Rust (UI thread) when the app invokes `Tx::open_auth` / `Tx::open_auth_with`. */
    fun startAuthSession(requestId: Long, url: String, callbackScheme: String) {
        val launcher = onAuthSession
        if (launcher == null) {
            nativeAuthSessionResult(
                requestId,
                AUTH_SESSION_FAILED,
                "no Android auth-session launcher is attached to RuneView",
            )
            return
        }
        try {
            launcher(requestId, url, callbackScheme)
        } catch (t: Throwable) {
            nativeAuthSessionResult(
                requestId,
                AUTH_SESSION_FAILED,
                t.message ?: t.javaClass.simpleName,
            )
        }
    }

    /**
     * Called from Rust (via JNI on the UI thread) to present a Google Pay sheet for `Tx::pay`.
     *
     * Delegates to [onPayment] (wired automatically by [RuneActivity] via [RunePayment]).
     */
    fun startPayment(
        requestId: Long,
        environment: Int,
        isReadyJson: String,
        paymentDataJson: String,
    ) {
        val launcher = onPayment
        if (launcher == null) {
            nativePaymentResult(requestId, PAYMENT_FAILED, "no Android payment host is attached")
            return
        }
        try {
            launcher(requestId, environment, isReadyJson, paymentDataJson)
        } catch (t: Throwable) {
            nativePaymentResult(
                requestId,
                PAYMENT_FAILED,
                t.message ?: t.javaClass.simpleName,
            )
        }
    }

    /** Delivers `AuthResult::Done(callbackUrl)` for [requestId] back to Rust. */
    fun deliverAuthSessionDone(requestId: Long, callbackUrl: String) {
        if (detached) return
        nativeAuthSessionResult(requestId, AUTH_SESSION_DONE, callbackUrl)
    }

    /** Delivers `AuthResult::Cancelled` for [requestId] back to Rust. */
    fun deliverAuthSessionCancelled(requestId: Long) {
        if (detached) return
        nativeAuthSessionResult(requestId, AUTH_SESSION_CANCELLED, null)
    }

    /** Delivers `AuthResult::Failed(message)` for [requestId] back to Rust. */
    fun deliverAuthSessionFailed(requestId: Long, message: String) {
        if (detached) return
        nativeAuthSessionResult(requestId, AUTH_SESSION_FAILED, message)
    }

    /** Delivers `PaymentResult::Paid { token }` for [requestId] back to Rust. */
    fun deliverPaymentPaid(requestId: Long, token: String) {
        nativePaymentResult(requestId, PAYMENT_PAID, token)
    }

    /** Delivers `PaymentResult::Cancelled` for [requestId] back to Rust. */
    fun deliverPaymentCancelled(requestId: Long) {
        nativePaymentResult(requestId, PAYMENT_CANCELLED, null)
    }

    /** Delivers `PaymentResult::Failed` with [message] for [requestId] back to Rust. */
    fun deliverPaymentFailed(requestId: Long, message: String) {
        nativePaymentResult(requestId, PAYMENT_FAILED, message)
    }

    fun onStart() {
        if (detached) return
        deviceSignals.onStart()
        nativeStart()
    }

    fun onResume() {
        if (detached) return
        deviceSignals.onResume()
        spellChecker?.onResume()
        voteHighRefreshRate(holder.surface)
        registerAccessibilityObservers()
        registerTimeFormatReceiver()
        syncLongPressTimeout()
        syncSystemAppearance()
        syncSystemAccessibility()
        syncHourCycle()
        syncTextScale()
        syncLocales()
        if (!surfaceAttached && holder.surface.isValid) {
            surfaceCreated(holder)
        }
        nativeResume()
    }

    fun onPause() {
        deviceSignals.onPause()
        mousePrimaryPressed = false
        releasePointerCaptureIfNeeded()
        clearRefreshRateVote(holder.surface)
        selectionOverlay?.dismissAll()
        cancelFrame()
        if (!detached) nativePause()
    }

    fun onStop() {
        deviceSignals.onStop()
        if (!detached) nativeStop()
    }

    /**
     * Forwards an Android [ComponentCallbacks2.onTrimMemory] level into Rune so it trims unused
     * or unseen image, glyph/text, and GPU caches and invokes `App::on_rest` /
     * `App::on_memory_warning` as appropriate.
     *
     * Safe to call from an embedding [Activity], a custom [android.app.Application.onTrimMemory],
     * or while stopped; ignored while detached from a window or once [detachForConfigChange] /
     * [onDestroy] has run.
     */
    fun onTrimMemory(level: Int) {
        if (detached || destroyed || !isAttachedToWindow) return
        if (Looper.myLooper() == Looper.getMainLooper()) {
            nativeTrimMemory(level)
        } else {
            mainHandler.post {
                if (detached || destroyed || !isAttachedToWindow) return@post
                nativeTrimMemory(level)
            }
        }
    }

    /**
     * Legacy [ComponentCallbacks2.onLowMemory] fallback for pre-Android 14 devices; forwards as
     * `TRIM_MEMORY_COMPLETE` (80).
     */
    fun onLowMemory() {
        onTrimMemory(TRIM_MEMORY_COMPLETE_LEVEL)
    }

    fun onDarkModeChanged(dark: Boolean) {
        if (detached) return
        nativeDarkMode(dark)
        if (currentColorScheme == COLOR_SCHEME_SYSTEM) {
            colorSchemeApplied = applySystemBarAppearance(dark)
        }
        syncSystemAppearance()
        syncSystemAccessibility()
    }

    /**
     * Forwards the Android system font scale (`Configuration.fontScale`) into
     * `Cx::system_text_scale()`. Non-finite or non-positive values fall back to `1.0`.
     */
    fun onTextScaleChanged(fontScale: Float) {
        if (!detached) nativeTextScale(fontScale)
    }

    /**
     * Forwards the ordered BCP-47 locale tags (API 33+ `LocaleManager.getApplicationLocales()`
     * merged ahead of `Configuration.locales`) into `rune::system_languages()`,
     * `rune_i18n::system_languages()`, and `Cx::system_languages()`.
     */
    fun onLocalesChanged(languageTags: String) {
        if (!detached) {
            val merged = mergeLocaleTags(applicationLocaleTags(context), languageTags)
            pendingSpellLocale = merged
            spellChecker?.updateLocale(merged)
            nativeSetLocales(merged)
            syncHourCycle()
        }
    }

    /**
     * Forwards Android's 12/24-hour preference (`DateFormat.is24HourFormat(context)`) into
     * `rune::system_hour_cycle()` and `Cx::system_hour_cycle()`.
     */
    fun onHourCycleChanged(is24Hour: Boolean) {
        if (!detached) nativeSetHourCycle(is24Hour)
    }

    /**
     * Forwards packed foldable display features (`[left, top, right, bottom, type, state, ...]`)
     * in window physical pixels into `Cx::display_features()`.
     */
    fun onDisplayFeaturesChanged(packed: IntArray, density: Float = density()) {
        if (!detached) nativeDisplayFeatures(packed, density)
    }

    /**
     * Called by Rust (UI thread) whenever Rune's back-gesture interception state transitions
     * between `false` (no active `on_back_gesture` handler, poppable overlay, or stacked page —
     * letting Android play its native predictive back-to-home animation) and `true`.
     */
    fun setBackGestureInterceptEnabled(enabled: Boolean) {
        if (Looper.myLooper() != Looper.getMainLooper()) {
            mainHandler.post { setBackGestureInterceptEnabled(enabled) }
            return
        }
        if (detached || backGestureInterceptEnabled == enabled) return
        backGestureInterceptEnabled = enabled
        onBackGestureInterceptChanged?.invoke(enabled)
    }

    /**
     * Called by Rust (UI thread) whenever the opt-in device-signal subscription mask changes
     * (`1 = App::on_shake`, `2 = App::on_screenshot`).
     */
    fun setDeviceSignalMask(mask: Int) {
        if (Looper.myLooper() != Looper.getMainLooper()) {
            mainHandler.post { setDeviceSignalMask(mask) }
            return
        }
        if (detached || destroyed) return
        deviceSignals.setMask(mask)
    }

    /**
     * Called by Rust (UI thread) when the top page's color scheme (`App::color_scheme`,
     * `WindowSpec::color_scheme`, `Tx::set_color_scheme`, `WindowHandle::set_color_scheme`, or
     * `AppHandle::set_color_scheme`) changes, updating status and navigation bar icon appearance.
     */
    fun setColorScheme(scheme: Int) {
        if (Looper.myLooper() != Looper.getMainLooper()) {
            mainHandler.post { setColorScheme(scheme) }
            return
        }
        val normalized = when (scheme) {
            COLOR_SCHEME_LIGHT, COLOR_SCHEME_DARK -> scheme
            else -> COLOR_SCHEME_SYSTEM
        }
        if (detached || (colorSchemeApplied && currentColorScheme == normalized)) return
        currentColorScheme = normalized
        colorSchemeApplied = applySystemBarAppearance()
    }

    private fun applySystemBarAppearance(systemDark: Boolean = isDarkMode()): Boolean {
        val window = hostActivity()?.window ?: return false
        return Companion.applySystemBarAppearance(window, currentColorScheme, systemDark)
    }

    /**
     * Called by Rust (UI thread) once Rune presents its first rendered frame to this [RuneView].
     */
    fun onFirstFramePresented() {
        if (Looper.myLooper() != Looper.getMainLooper()) {
            mainHandler.post { onFirstFramePresented() }
            return
        }
        if (detached || firstFramePresented) return
        firstFramePresented = true
        if (lastRenderError != null) {
            lastRenderError = null
            onRenderErrorClearedInternal?.invoke()
        }
        val internalCb = onFirstFrameInternal
        onFirstFrameInternal = null
        val userCb = onFirstFrame
        onFirstFrame = null
        internalCb?.invoke()
        userCb?.invoke()
    }

    /**
     * Called by Rust (UI thread) when rendering fails terminally on the current surface and cannot
     * recover or fall back to CPU rendering.
     */
    fun onRenderErrorReported(message: String) {
        if (Looper.myLooper() != Looper.getMainLooper()) {
            mainHandler.post { onRenderErrorReported(message) }
            return
        }
        if (detached || lastRenderError == message) return
        lastRenderError = message
        // Dismiss any opt-in splash overlay so it cannot obscure the error diagnostic.
        val splashCb = onFirstFrameInternal
        onFirstFrameInternal = null
        splashCb?.invoke()
        val userCb = onRenderError
        if (userCb != null) {
            onRenderErrorClearedInternal?.invoke()
            userCb.invoke(message)
        } else {
            onRenderErrorInternal?.invoke(message)
        }
    }

    /** Returns true if Rune consumed Back (routed via back gesture / Escape); false lets the Activity go back. */
    fun handleBack(): Boolean = !detached && nativeBack()

    /** Forwards Android 14+ predictive back `onBackStarted` to Rune. */
    fun handleBackStarted(touchYPx: Float, swipeEdge: Int) {
        if (!detached) nativeBackStarted(touchYPx, swipeEdge)
    }

    /** Forwards Android 14+ predictive back `onBackProgressed` to Rune. */
    fun handleBackProgressed(progress: Float, touchYPx: Float, swipeEdge: Int) {
        if (!detached) nativeBackProgressed(progress, touchYPx, swipeEdge)
    }

    /** Forwards Android 14+ predictive back `onBackCancelled` to Rune. */
    fun handleBackCancelled() {
        if (!detached) nativeBackCancelled()
    }

    /**
     * Forwards Android 14+ predictive back `onBackInvoked` (commit) to Rune.
     *
     * Returns `true` if Rune consumed the commit; `false` lets the Activity run its unhandled-back
     * fallback.
     */
    fun handleBackCommitted(): Boolean = !detached && nativeBackCommitted()

    /**
     * Serializes Rune app state (`App::on_save_state`) and the in-activity page stack for
     * [Activity.onSaveInstanceState].
     *
     * Returns `null` when detached/destroyed, when no app state or stacked pages need saving, or
     * when the payload exceeds [MAX_SAVED_STATE_BYTES] (`256 KiB`), preventing Android Binder
     * `TransactionTooLargeException`.
     */
    fun saveInstanceState(): ByteArray? {
        if (detached || destroyed) return null
        val bytes = nativeSaveState() ?: return null
        if (bytes.isEmpty()) return null
        if (bytes.size > MAX_SAVED_STATE_BYTES) {
            Log.w(
                TAG,
                "Dropping saved state (${bytes.size} bytes exceeds $MAX_SAVED_STATE_BYTES-byte limit)",
            )
            return null
        }
        return bytes
    }

    /**
     * Delivers saved state bytes into Rune (for custom hosts embedding [RuneView] directly).
     *
     * Payloads larger than [MAX_SAVED_STATE_BYTES] are rejected with a warning without throwing.
     */
    fun restoreSavedState(bytes: ByteArray?) {
        if (detached || destroyed) return
        if (bytes == null || bytes.isEmpty()) return
        if (bytes.size > MAX_SAVED_STATE_BYTES) {
            Log.w(
                TAG,
                "Dropping oversized saved state (${bytes.size} bytes exceeds $MAX_SAVED_STATE_BYTES-byte limit)",
            )
            return
        }
        nativeRestoreState(bytes)
    }

    /**
     * Called by Rust (UI thread) to position or hide native selection handles, the drag magnifier,
     * and the floating `ActionMode` toolbar in view-local pixels.
     */
    @Suppress("LongParameterList")
    fun updateSelectionUi(
        hasStart: Boolean, startX: Float, startTop: Float, startBottom: Float,
        hasEnd: Boolean, endX: Float, endTop: Float, endBottom: Float,
        hasCaret: Boolean, caretX: Float, caretTop: Float, caretBottom: Float,
        hasMagnifier: Boolean, magX: Float, magY: Float,
        toolbarActions: Int,
        spellSuggestions: Array<String>,
        learnSpellingLabel: String?,
        rectLeft: Float, rectTop: Float, rectRight: Float, rectBottom: Float,
    ) {
        val hasAny = hasStart || hasEnd || hasCaret || hasMagnifier ||
            toolbarActions != 0 || spellSuggestions.isNotEmpty() || learnSpellingLabel != null
        val overlay = if (hasAny) getOrCreateSelectionOverlay() else selectionOverlay ?: return
        overlay.update(
            hasStart, startX, startTop, startBottom,
            hasEnd, endX, endTop, endBottom,
            hasCaret, caretX, caretTop, caretBottom,
            hasMagnifier, magX, magY,
            toolbarActions,
            spellSuggestions,
            learnSpellingLabel,
            rectLeft, rectTop, rectRight, rectBottom,
        )
    }

    private fun teardownViewCallbacks() {
        detached = true
        deviceSignals.teardown()
        unregisterClockReceiver()
        unregisterComponentCallbacks()
        mousePrimaryPressed = false
        releasePointerCaptureIfNeeded()
        imeEnabled = false
        imeAutofillHint = null
        imeAutofillOff = false
        imeAcceptsContent = false
        autofillFieldBounds.setEmpty()
        onDocumentPick = null
        onPhotoPick = null
        onPhotoPickFinished = null
        onShare = null
        onShareFinished = null
        onUserPresence = null
        onAuthSession = null
        onPayment = null
        onBackGestureInterceptChanged = null
        onRenderError = null
        onRenderErrorInternal = null
        onRenderErrorClearedInternal = null
        backGestureInterceptEnabled = false
        currentColorScheme = COLOR_SCHEME_SYSTEM
        colorSchemeApplied = false
        holder.removeCallback(this)
        setOnApplyWindowInsetsListener(null)
        clearPreparedImeAnimation()
        activeImeAnimations.clear()
        if (Build.VERSION.SDK_INT >= 30) {
            (imeDismissController as? RuneImeDismissController)?.cancel()
            setWindowInsetsAnimationCallback(null)
        }
        unregisterNetworkCallback()
        unregisterTimeFormatReceiver()
        unregisterAccessibilityObservers()
        unregisterCrossWindowBlurListener()
        exitAutofillSession()
        selectionOverlay?.dismissAll()
        spellChecker?.close()
        clearRefreshRateVote(holder.surface)
        votedRefreshHz = 0f
        cancelFrame()
        removeCallbacks(showSoftInputRunnable)
        mainHandler.removeCallbacksAndMessages(null)
    }

    /**
     * Detaches this view from the live Rust runtime without shutting it down so a recreated
     * [Activity] can reclaim preserved pages, scroll offsets, focus, and text input by passing
     * the returned token to `RuneView(context, libName, retainedHostToken)`.
     *
     * Releases all surface, window-inset, blur, autofill, overlay, IME, and Choreographer
     * callbacks so the destroyed [Activity] and [RuneView] can be garbage-collected cleanly, and
     * arms a bounded main-thread watchdog that calls `nativeDestroyParked(token)` if recreation
     * is abandoned before a replacement [RuneView] claims the token. Safe to call more than once;
     * subsequent calls return `0L`.
     */
    fun detachForConfigChange(): Long {
        if (detached) return 0L
        RunePhotoPicker.detachForView(this)
        RuneShare.detachForView(this)
        hostActivity()?.let { nativeNotifyDetachActivity(it) }
        teardownViewCallbacks()
        val token = nativeDetachForConfigChange()
        parkedHostToken = token
        if (token != 0L) {
            scheduleParkedHostWatchdog(token)
        }
        return token
    }

    /**
     * Opts into Rune's loopback-only live inspector socket (`127.0.0.1:<port>`, `[::1]:<port>`,
     * or `localabstract:<name>`) in debuggable builds. Ignored in non-debuggable release APKs.
     */
    fun configureInspectSocket(endpoint: String?) {
        if (detached || destroyed) return
        val isDebuggable = (context.applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE) != 0
        if (!isDebuggable) return
        nativeConfigureInspectSocket(endpoint)
    }

    fun onDestroy() {
        destroyed = true
        hostActivity()?.let { nativeNotifyDetachActivity(it) }
        if (detached) return
        RunePhotoPicker.cancelForView(this)
        RuneShare.cancelForView(this)
        teardownViewCallbacks()
        val token = parkedHostToken
        parkedHostToken = 0L
        cancelParkedHostWatchdog(token)
        nativeDestroy()
    }

    private external fun nativeInit(languageTags: String)
    private external fun nativeSurfaceCreated(
        surface: Surface,
        width: Int,
        height: Int,
        density: Float,
        dark: Boolean,
    ): Boolean
    private external fun nativeSurfaceChanged(width: Int, height: Int, density: Float)
    private external fun nativeSurfaceDestroyed()
    private external fun nativeFrame(frameTimeNanos: Long, expectedPresentNanos: Long)
    private external fun nativeInsets(
        top: Int,
        right: Int,
        bottom: Int,
        left: Int,
        imeBottom: Int,
        density: Float,
    )
    private external fun nativeImeAnimationPrepare()
    private external fun nativeImeAnimationCancelPrepare()
    private external fun nativeImeAnimationStart()
    private external fun nativeImeAnimationProgress(imeBottom: Int, density: Float)
    private external fun nativeImeAnimationEnd(settledImeBottom: Int, density: Float)
    private external fun nativeDisplayFeatures(packed: IntArray, density: Float)
    private external fun nativeDarkMode(dark: Boolean)
    private external fun nativeSystemAppearance(
        hasAccent: Boolean,
        accentArgb: Int,
        hasSelection: Boolean,
        selectionArgb: Int,
        hasBlurState: Boolean,
        blurEnabled: Boolean,
    )
    private external fun nativeSystemAccessibility(
        hasAnimatorScale: Boolean,
        animatorScale: Float,
        hasAnimatorsEnabled: Boolean,
        animatorsEnabled: Boolean,
        highTextContrast: Boolean,
        hasUiContrast: Boolean,
        uiContrast: Float,
        touchExplorationEnabled: Boolean,
    )
    private external fun nativeTextScale(fontScale: Float)
    private external fun nativeSetLocales(languageTags: String)
    private external fun nativeSetHourCycle(is24Hour: Boolean)
    private external fun nativeStart()
    private external fun nativeResume()
    private external fun nativePause()
    private external fun nativeStop()
    private external fun nativeBack(): Boolean
    private external fun nativeBackStarted(touchYPx: Float, swipeEdge: Int)
    private external fun nativeBackProgressed(progress: Float, touchYPx: Float, swipeEdge: Int)
    private external fun nativeBackCancelled()
    private external fun nativeBackCommitted(): Boolean
    private external fun nativeTouch(
        action: Int,
        flags: Int,
        pointerId: Int,
        toolType: Int,
        buttonState: Int,
        xPx: Float,
        yPx: Float,
        pressure: Float,
        tiltRad: Float,
        orientationRad: Float,
        touchMajorPx: Float,
        touchMinorPx: Float,
        timeMs: Long,
        timeNs: Long,
    )
    private external fun nativeScroll(
        xPx: Float,
        yPx: Float,
        hScroll: Float,
        vScroll: Float,
        hFactorPx: Float,
        vFactorPx: Float,
        metaState: Int,
    )
    private external fun nativeMouseButton(
        pressed: Boolean,
        pointerId: Int,
        buttonBit: Int,
        xPx: Float,
        yPx: Float,
    )
    private external fun nativePointerMotion(dxPx: Float, dyPx: Float)
    private external fun nativePointerCaptureChanged(captured: Boolean)
    private external fun nativeTouchControls(touch: Boolean)
    private external fun nativeLongPressTimeout(timeoutMs: Int)
    private external fun nativeWake()
    private external fun nativeDetachForConfigChange(): Long
    private external fun nativeReattach(token: Long): Boolean
    private external fun nativeTrimMemory(level: Int)
    private external fun nativeClockChanged(kind: Int)
    private external fun nativeShake()
    private external fun nativeScreenshot()
    private external fun nativeDestroy()
    private external fun nativeConfigureInspectSocket(endpoint: String?)
    private external fun nativeFilePickResult(
        requestId: Long,
        uris: Array<String>,
        names: Array<String>,
        mimes: Array<String>,
        sizes: LongArray,
    )
    private external fun nativeFilePickCancelled(requestId: Long)
    private external fun nativeFilePickError(requestId: Long, message: String)
    private external fun nativeShareResult(requestId: Long, status: Int, value: String?)
    private external fun nativeUserPresenceResult(requestId: Long, status: Int, message: String?)
    private external fun nativeAuthSessionResult(requestId: Long, status: Int, value: String?)
    private external fun nativePaymentResult(requestId: Long, status: Int, value: String?)
    private external fun nativeCalendarPermissionsResult(requestCode: Int, granted: Boolean): Boolean
    private external fun nativeOpenUrl(url: String): Boolean
    private external fun nativeReceiveShare(
        text: String?,
        subject: String?,
        html: String?,
        mime: String?,
        fileUris: Array<String>,
        fileNames: Array<String>,
        fileMimes: Array<String>,
        fileSizes: LongArray,
    ): Boolean
    private external fun nativeNotifyAttachActivity(activity: Activity, launchRecreated: Boolean)
    private external fun nativeNotifyDetachActivity(activity: Activity)
    private external fun nativeNotifyPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray,
    ): Boolean
    private external fun nativeNotifyTap(
        payload: String?,
        fallbackId: String?,
        action: String?,
        nonce: String?,
        flags: Int,
    ): Boolean
    private external fun nativeSaveState(): ByteArray?
    private external fun nativeRestoreState(bytes: ByteArray?)
    private external fun nativeCommitText(text: String)
    private external fun nativeCommitContent(
        mimeType: String,
        bytes: ByteArray,
        linkUri: String?,
    ): Boolean
    private external fun nativeSetComposingText(text: String, newCursorPosition: Int)
    private external fun nativeSetComposingRegion(start: Int, end: Int)
    private external fun nativeFinishComposingText()
    private external fun nativeSetSelection(start: Int, end: Int)
    private external fun nativeDeleteSurroundingText(beforeLength: Int, afterLength: Int)
    private external fun nativeDeleteSurroundingTextInCodePoints(beforeLength: Int, afterLength: Int)
    private external fun nativeGetTextBeforeCursor(n: Int): String?
    private external fun nativeGetTextAfterCursor(n: Int): String?
    private external fun nativeGetSelectedText(): String?
    private external fun nativeGetWindowText(): String?
    private external fun nativeGetSelection(): IntArray?
    private external fun nativeEditorAction(actionCode: Int): Boolean
    private external fun nativeKeyDown(
        keyCode: Int,
        metaState: Int,
        unicodeChar: Int,
        unmodifiedChar: Int,
        repeat: Boolean,
    ): Boolean
    private external fun nativeKeyUp(
        keyCode: Int,
        metaState: Int,
        unicodeChar: Int,
        unmodifiedChar: Int,
    ): Boolean
    private external fun nativeA11yCreateNodeInfo(virtualViewId: Int): AccessibilityNodeInfo?
    private external fun nativeA11yFindFocus(focusType: Int): AccessibilityNodeInfo?
    private external fun nativeA11yPerformAction(
        virtualViewId: Int,
        action: Int,
        arguments: Bundle?,
    ): Boolean
    private external fun nativeA11yHover(action: Int, x: Float, y: Float): Boolean
    private external fun nativeA11yWake(attempt: Long)
    private external fun nativeA11yNodeSemantics(
        virtualViewId: Int,
        focusType: Int,
        className: String,
        left: Int,
        top: Int,
        right: Int,
        bottom: Int,
        hasBounds: Boolean,
        contentDescription: String?,
        text: String?,
        childCount: Int,
        focusable: Boolean,
        clickable: Boolean,
    ): String?
    private external fun nativeSelectionHandleGrab(kind: Int, xPx: Float, yPx: Float)
    private external fun nativeSelectionHandleMove(xPx: Float, yPx: Float)
    private external fun nativeSelectionHandleRelease()
    private external fun nativeSelectionCaretTap()
    private external fun nativeSelectionToolbarAction(action: Int)
    private external fun nativeNetworkStatus(online: Boolean, expensive: Boolean, constrained: Boolean, kind: Int)
    private external fun nativeNetworkPathChanged()
    private external fun nativeSpellCheckResult(
        requestId: Long,
        offsetsUtf16: IntArray,
        lengthsUtf16: IntArray,
        suggestionCounts: IntArray,
        flatSuggestions: Array<String>,
    )

    /** Isolated API 33+ helper so ART on API 26–32 never verifies `Choreographer.VsyncCallback`. */
    private object Api33Choreographer {
        fun create(onVsync: (Long, Long) -> Unit): Any = Choreographer.VsyncCallback { data ->
            onVsync(
                data.frameTimeNanos,
                data.preferredFrameTimeline.expectedPresentationTimeNanos,
            )
        }

        fun post(choreographer: Choreographer, callback: Any) {
            choreographer.postVsyncCallback(callback as Choreographer.VsyncCallback)
        }

        fun remove(choreographer: Choreographer, callback: Any) {
            choreographer.removeVsyncCallback(callback as Choreographer.VsyncCallback)
        }
    }

    /** Isolated API 34+ helper so ART on API 26–33 never verifies `MotionEvent.getEventTimeNanos`. */
    private object Api34MotionEvent {
        fun eventTimeNanos(event: MotionEvent, historyIndex: Int): Long = if (historyIndex >= 0) {
            event.getHistoricalEventTimeNanos(historyIndex)
        } else {
            event.eventTimeNanos
        }
    }

    /** Isolated API 30+ helper so ART on API 26–29 never verifies `WindowInsetsController`. */
    private object Api30SystemBars {
        fun apply(window: Window, lightBars: Boolean): Boolean {
            // Ensure PhoneWindow.mDecor is installed before calling getInsetsController(); on
            // API 30+ it dereferences mDecor directly and throws NPE before setContentView(),
            // including when setColorScheme fires synchronously during nativeInit/nativeReattach.
            val decor = window.decorView
            val controller = window.insetsController ?: decor.windowInsetsController ?: return false
            val mask = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS or
                WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS
            val appearance = if (lightBars) mask else 0
            controller.setSystemBarsAppearance(appearance, mask)
            return true
        }
    }

    companion object {
        const val COLOR_SCHEME_SYSTEM: Int = 0
        const val COLOR_SCHEME_LIGHT: Int = 1
        const val COLOR_SCHEME_DARK: Int = 2

        /**
         * Applies status and navigation bar icon contrast on [window] for [scheme] (`0 = System`,
         * `1 = Light` -> dark icons, `2 = Dark` -> light icons). Uses [WindowInsetsController] on
         * API 30+ and preserves existing layout flags while toggling `SYSTEM_UI_FLAG_LIGHT_*` on
         * API 26–29. Returns `true` when applied to a controller or decor view.
         */
        @Suppress("DEPRECATION")
        internal fun applySystemBarAppearance(
            window: Window,
            scheme: Int,
            systemDark: Boolean,
        ): Boolean {
            val lightBars = when (scheme) {
                COLOR_SCHEME_LIGHT -> true
                COLOR_SCHEME_DARK -> false
                else -> !systemDark
            }
            if (Build.VERSION.SDK_INT >= 30) {
                return Api30SystemBars.apply(window, lightBars)
            }
            window.addFlags(WindowManager.LayoutParams.FLAG_DRAWS_SYSTEM_BAR_BACKGROUNDS)
            val decor = window.decorView
            val flags = View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR or
                View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR
            val current = decor.systemUiVisibility
            val updated = if (lightBars) current or flags else current and flags.inv()
            if (updated != current) {
                decor.systemUiVisibility = updated
            }
            return true
        }
        /** Maximum saved-state payload written to an Android [Bundle] (`256 KiB`). */
        const val MAX_SAVED_STATE_BYTES: Int = 256 * 1024
        private const val TAG: String = "RuneView"
        @Volatile
        private var stagedSavedState: ByteArray? = null

        /**
         * Stages saved-state bytes read from `Activity.onCreate(savedInstanceState)` so
         * [RuneView]'s `init` block attempts `nativeReattach` first, discards the staged bytes
         * only when reattach succeeds, and otherwise forwards them to `nativeRestoreState` right
         * before `nativeInit` (covering both cold restarts and failed reattach).
         */
        @JvmStatic
        fun stageSavedState(bytes: ByteArray?) {
            if (bytes == null || bytes.isEmpty()) {
                stagedSavedState = null
                return
            }
            if (bytes.size > MAX_SAVED_STATE_BYTES) {
                Log.w(
                    TAG,
                    "Dropping oversized saved state (${bytes.size} bytes exceeds $MAX_SAVED_STATE_BYTES-byte limit)",
                )
                stagedSavedState = null
                return
            }
            stagedSavedState = bytes
        }

        private fun takeStagedSavedState(): ByteArray? {
            val bytes = stagedSavedState
            stagedSavedState = null
            return bytes
        }

        /** `Activity.requestPermissions` code matching `rune-notify`'s `REQUEST_CODE_POST_NOTIFICATIONS`. */
        const val REQUEST_CODE_POST_NOTIFICATIONS: Int = 0x5257

        /** `Activity.requestPermissions` code matching `rune::calendar`'s `REQUEST_CODE_READ_CALENDAR`. */
        const val REQUEST_CODE_READ_CALENDAR: Int = 0x5269

        @Volatile
        private var stagedNotificationLaunchRecreated: Boolean = false

        /**
         * Records whether the upcoming [RuneView] construction belongs to an [Activity] recreated
         * from a non-null `savedInstanceState` so `rune-notify` does not replay a stale launch tap
         * intent during `nativeInit`.
         */
        @JvmStatic
        fun stageNotificationLaunch(recreated: Boolean) {
            stagedNotificationLaunchRecreated = recreated
        }

        private fun takeStagedNotificationLaunch(): Boolean {
            val recreated = stagedNotificationLaunchRecreated
            stagedNotificationLaunchRecreated = false
            return recreated
        }

        private const val CLOCK_CHANGE_TIME_ZONE = 0
        private const val CLOCK_CHANGE_SYSTEM_CLOCK = 1
        private const val CLOCK_CHANGE_SIGNIFICANT_TIME = 2
        /** Refresh-rate floor above standard 60 Hz panels (accounts for 60.02 Hz reports). */
        private const val BASE_REFRESH_HZ: Float = 60.5f
        /** Bounded timeout before an unclaimed config-change parked host is torn down. */
        private const val PARKED_HOST_TIMEOUT_MS: Long = 15_000L
        private val parkedWatchdogHandler = Handler(Looper.getMainLooper())
        private var parkedWatchdogToken: Long = 0L
        private var parkedWatchdogRunnable: Runnable? = null

        private fun clearParkedHostWatchdog() {
            parkedWatchdogRunnable?.let { parkedWatchdogHandler.removeCallbacks(it) }
            parkedWatchdogRunnable = null
            parkedWatchdogToken = 0L
        }

        private fun scheduleParkedHostWatchdog(token: Long) {
            if (token == 0L) return
            clearParkedHostWatchdog()
            val runnable = Runnable {
                if (parkedWatchdogToken == token) {
                    parkedWatchdogToken = 0L
                    parkedWatchdogRunnable = null
                    RunePhotoPicker.cancelAllDetached()
                    RuneShare.cancelAllDetached()
                    nativeDestroyParked(token)
                }
            }
            parkedWatchdogToken = token
            parkedWatchdogRunnable = runnable
            parkedWatchdogHandler.postDelayed(runnable, PARKED_HOST_TIMEOUT_MS)
        }

        private fun cancelParkedHostWatchdog(token: Long) {
            if (token == 0L || parkedWatchdogToken != token) return
            clearParkedHostWatchdog()
        }

        /**
         * Destroys a parked native host if its [token] has not yet been reclaimed by a recreated
         * [RuneView]. Safe no-op when [token] is `0L` or was already claimed.
         */
        @JvmStatic
        fun destroyParkedHost(token: Long) {
            if (token == 0L) return
            cancelParkedHostWatchdog(token)
            RunePhotoPicker.cancelAllDetached()
            RuneShare.cancelAllDetached()
            nativeDestroyParked(token)
        }

        internal fun mergeLocaleTags(appTags: String?, systemTags: String?): String {
            val seenKeys = HashSet<String>()
            val ordered = ArrayList<String>()
            for (raw in arrayOf(appTags, systemTags)) {
                if (raw.isNullOrEmpty()) continue
                for (part in raw.split(',')) {
                    val tag = part.trim()
                    if (tag.isNotEmpty() && seenKeys.add(tag.lowercase(Locale.ROOT))) {
                        ordered.add(tag)
                    }
                }
            }
            return ordered.joinToString(",")
        }

        private fun applicationLocaleTags(context: Context): String {
            if (Build.VERSION.SDK_INT < 33) return ""
            return try {
                val lm = context.getSystemService(LocaleManager::class.java) ?: return ""
                lm.applicationLocales.toLanguageTags()
            } catch (_: Throwable) {
                ""
            }
        }

        internal fun resolveLocaleTags(context: Context, config: Configuration): String {
            val systemTags = if (Build.VERSION.SDK_INT >= 24) {
                config.locales.toLanguageTags()
            } else {
                @Suppress("DEPRECATION")
                config.locale?.toLanguageTag() ?: ""
            }
            return mergeLocaleTags(applicationLocaleTags(context), systemTags)
        }

        @JvmStatic
        private external fun nativeDestroyParked(token: Long): Boolean
        private const val MAX_COMMIT_CONTENT_BYTES: Int = 25 * 1024 * 1024
        private val SUPPORTED_CONTENT_MIME_TYPES: Array<String> = arrayOf(
            "image/png",
            "image/jpeg",
            "image/gif",
            "image/webp",
        )

        internal fun canonicalContentMime(raw: String?): String? {
            val base = raw?.substringBefore(';')?.trim()?.lowercase(Locale.ROOT) ?: return null
            return when (base) {
                "image/png" -> "image/png"
                "image/jpeg", "image/jpg" -> "image/jpeg"
                "image/gif" -> "image/gif"
                "image/webp" -> "image/webp"
                else -> null
            }
        }

        private fun readBoundedContent(stream: InputStream, maxBytes: Int): ByteArray? {
            val out = ByteArrayOutputStream()
            val buf = ByteArray(16 * 1024)
            var total = 0
            while (true) {
                val n = stream.read(buf)
                if (n <= 0) break
                total += n
                if (total > maxBytes) return null
                out.write(buf, 0, n)
            }
            return out.toByteArray()
        }

        private const val SETTING_HIGH_TEXT_CONTRAST_ENABLED = "high_text_contrast_enabled"
        /** `ComponentCallbacks2.TRIM_MEMORY_COMPLETE`, kept literal for API 34+ warning cleanliness. */
        private const val TRIM_MEMORY_COMPLETE_LEVEL: Int = 80
        /** API 33+ MotionEvent.FLAG_CANCELED, safe to mask on API 26+. */
        private const val FLAG_CANCELED: Int = 0x20
        /** API 24+ PointerIcon.TYPE_ARROW constant (avoids loading PointerIcon below API 24). */
        private const val POINTER_ICON_ARROW: Int = 1000
        private const val FLAG_SCREEN_READER_FOCUSABLE = 1 shl 0
        private const val FLAG_HEADING = 1 shl 1
        private const val A11Y_UNKNOWN_VIRTUAL_VIEW_ID = -2
        private const val A11Y_FOCUS_NONE = 0
        private const val USER_PRESENCE_OK = 0
        private const val USER_PRESENCE_UNAVAILABLE = 1
        private const val USER_PRESENCE_NOT_ENROLLED = 2
        private const val USER_PRESENCE_CANCELLED = 3
        private const val USER_PRESENCE_LOCKED_OUT = 4
        private const val USER_PRESENCE_FAILED = 5
        private const val AUTH_SESSION_DONE = 0
        private const val AUTH_SESSION_CANCELLED = 1
        private const val AUTH_SESSION_FAILED = 2
        private const val PAYMENT_PAID = 0
        private const val PAYMENT_CANCELLED = 1
        private const val PAYMENT_FAILED = 2
        /** Upper bound on stream URIs accepted from a single share intent (matches Rust `MAX_SHARED_FILES`). */
        private const val MAX_SHARED_FILES: Int = 256
        private const val NETWORK_KIND_OFFLINE = 1
        private const val NETWORK_KIND_WIFI = 2
        private const val NETWORK_KIND_CELLULAR = 3
        private const val NETWORK_KIND_WIRED = 4
        private const val NETWORK_KIND_OTHER = 5
    }
}
