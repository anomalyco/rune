package dev.rune

import android.app.Activity
import android.content.Context
import android.graphics.Rect
import android.os.Looper
import java.lang.reflect.Method
import java.lang.reflect.Proxy
import java.util.function.Consumer

/**
 * AndroidX-free reflection observer for `androidx.window.extensions.layout.WindowLayoutComponent`.
 *
 * When the application manifest declares
 * `<uses-library android:name="androidx.window.extensions" android:required="false" />` and the
 * device exposes window extensions (for example Pixel Fold or Galaxy Z Fold), forwards every
 * `FoldingFeature` change as a flat `IntArray` with stride 6
 * (`[left, top, right, bottom, type, state, ...]`) in window physical pixels into [RuneView].
 *
 * On devices without window extensions or without the manifest `<uses-library>` entry, probing
 * disables itself cleanly on the first call and leaves `Cx::display_features()` empty.
 */
internal class RuneDisplayFeatures(
    private val activity: Activity,
    private val runeView: RuneView,
) {
    private class Binding(
        val component: Any,
        val consumerClass: Class<*>,
        val addMethod: Method,
        val removeMethod: Method,
        val getDisplayFeaturesMethod: Method,
        val foldingFeatureClass: Class<*>,
        val getBoundsMethod: Method,
        val getTypeMethod: Method,
        val getStateMethod: Method,
    )

    private var available: Boolean = true
    private var binding: Binding? = null
    private var started: Boolean = false
    private var activeListener: Any? = null
    private var generation: Long = 0L

    /** Starts listening for `WindowLayoutInfo` updates (typically called from `Activity.onStart`). */
    fun start() {
        if (started || !available) {
            return
        }
        val resolved = binding ?: resolveBinding().also { binding = it }
        if (resolved == null) {
            available = false
            return
        }
        val myGen = generation + 1L
        generation = myGen
        val loader = activity.classLoader ?: resolved.consumerClass.classLoader
        val listener = try {
            Proxy.newProxyInstance(loader, arrayOf(resolved.consumerClass)) { proxy, method, args ->
                when (method.name) {
                    "accept" -> {
                        if (args != null && args.size == 1) {
                            handleLayoutInfo(resolved, args[0], myGen)
                        }
                        null
                    }
                    "equals" -> args != null && args.size == 1 && args[0] === proxy
                    "hashCode" -> System.identityHashCode(proxy)
                    "toString" -> "dev.rune.RuneDisplayFeatures@Listener"
                    else -> null
                }
            }
        } catch (_: Throwable) {
            available = false
            return
        }
        activeListener = listener
        started = true
        try {
            resolved.addMethod.invoke(resolved.component, activity, listener)
        } catch (_: Throwable) {
            activeListener = null
            started = false
            available = false
        }
    }

    /** Stops listening for `WindowLayoutInfo` updates (safe to call from `onStop` and `onDestroy`). */
    fun stop() {
        if (!started) {
            return
        }
        started = false
        generation += 1L
        val listener = activeListener
        activeListener = null
        val resolved = binding
        if (listener != null && resolved != null) {
            try {
                resolved.removeMethod.invoke(resolved.component, listener)
            } catch (_: Throwable) {
                // Ignore vendor teardown exceptions when the activity is finishing.
            }
        }
    }

    private fun handleLayoutInfo(resolved: Binding, info: Any?, expectedGen: Long) {
        if (info == null) {
            return
        }
        val packed = try {
            packFeatures(resolved, info)
        } catch (_: Throwable) {
            return
        }
        if (Looper.myLooper() == Looper.getMainLooper()) {
            if (started && generation == expectedGen) {
                runeView.onDisplayFeaturesChanged(packed)
            }
        } else {
            runeView.post {
                if (started && generation == expectedGen) {
                    runeView.onDisplayFeaturesChanged(packed)
                }
            }
        }
    }

    private fun packFeatures(resolved: Binding, info: Any): IntArray {
        val features = resolved.getDisplayFeaturesMethod.invoke(info) as? List<*> ?: return IntArray(0)
        if (features.isEmpty()) {
            return IntArray(0)
        }
        val out = IntArray(features.size * STRIDE)
        var cursor = 0
        for (item in features) {
            if (item == null || !resolved.foldingFeatureClass.isInstance(item)) {
                continue
            }
            val rect = resolved.getBoundsMethod.invoke(item) as? Rect ?: continue
            val kind = resolved.getTypeMethod.invoke(item) as? Int ?: continue
            val state = resolved.getStateMethod.invoke(item) as? Int ?: continue
            out[cursor] = rect.left
            out[cursor + 1] = rect.top
            out[cursor + 2] = rect.right
            out[cursor + 3] = rect.bottom
            out[cursor + 4] = kind
            out[cursor + 5] = state
            cursor += STRIDE
        }
        return if (cursor == out.size) out else out.copyOf(cursor)
    }

    private fun resolveBinding(): Binding? {
        val loader = activity.classLoader ?: return null
        return try {
            val providerClass = Class.forName(
                "androidx.window.extensions.WindowExtensionsProvider",
                false,
                loader,
            )
            val extensions = providerClass.getMethod("getWindowExtensions").invoke(null) ?: return null
            val component = extensions.javaClass.getMethod("getWindowLayoutComponent").invoke(extensions)
                ?: return null
            val layoutInfoClass = Class.forName(
                "androidx.window.extensions.layout.WindowLayoutInfo",
                false,
                loader,
            )
            val foldingFeatureClass = Class.forName(
                "androidx.window.extensions.layout.FoldingFeature",
                false,
                loader,
            )
            val listenerApi = resolveListenerMethods(component.javaClass, loader) ?: return null
            Binding(
                component = component,
                consumerClass = listenerApi.first,
                addMethod = listenerApi.second,
                removeMethod = listenerApi.third,
                getDisplayFeaturesMethod = layoutInfoClass.getMethod("getDisplayFeatures"),
                foldingFeatureClass = foldingFeatureClass,
                getBoundsMethod = foldingFeatureClass.getMethod("getBounds"),
                getTypeMethod = foldingFeatureClass.getMethod("getType"),
                getStateMethod = foldingFeatureClass.getMethod("getState"),
            )
        } catch (_: Throwable) {
            null
        }
    }

    private fun resolveListenerMethods(
        componentClass: Class<*>,
        loader: ClassLoader,
    ): Triple<Class<*>, Method, Method>? {
        // Vendor API >= 2 (Android 13–16): androidx.window.extensions.core.util.function.Consumer.
        try {
            val extConsumer = Class.forName(
                "androidx.window.extensions.core.util.function.Consumer",
                false,
                loader,
            )
            val remove = componentClass.getMethod("removeWindowLayoutInfoListener", extConsumer)
            try {
                val add = componentClass.getMethod(
                    "addWindowLayoutInfoListener",
                    Context::class.java,
                    extConsumer,
                )
                return Triple(extConsumer, add, remove)
            } catch (_: NoSuchMethodException) {
                val add = componentClass.getMethod(
                    "addWindowLayoutInfoListener",
                    Activity::class.java,
                    extConsumer,
                )
                return Triple(extConsumer, add, remove)
            }
        } catch (_: Throwable) {
            // Fall back to Vendor API 1 below.
        }

        // Vendor API 1 (Android 11 / 12 / 12L): java.util.function.Consumer + Activity.
        return try {
            val javaConsumer = Consumer::class.java
            val add = componentClass.getMethod(
                "addWindowLayoutInfoListener",
                Activity::class.java,
                javaConsumer,
            )
            val remove = componentClass.getMethod("removeWindowLayoutInfoListener", javaConsumer)
            Triple(javaConsumer, add, remove)
        } catch (_: Throwable) {
            null
        }
    }

    companion object {
        private const val STRIDE: Int = 6
    }
}