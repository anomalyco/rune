package dev.rune

import android.app.Activity
import android.content.Context
import android.content.pm.PackageManager
import android.hardware.Sensor
import android.hardware.SensorEvent
import android.hardware.SensorEventListener
import android.hardware.SensorManager
import android.os.Build
import android.os.SystemClock
import android.util.Log
import java.lang.ref.WeakReference
import kotlin.math.sqrt

/**
 * Opt-in, AndroidX-free listener coordinator for `App::on_shake` and `App::on_screenshot`.
 *
 * - **Shake (`SIGNAL_SHAKE`):** registers a `Sensor.TYPE_ACCELEROMETER` listener at
 *   `SENSOR_DELAY_UI` only while subscribed and resumed; unregisters on pause, stop, unsubscribe,
 *   and teardown to avoid background battery drain.
 * - **Screenshot (`SIGNAL_SCREENSHOT`):** on Android 14+ (API 34+), registers
 *   `Activity.registerScreenCaptureCallback` only while subscribed, started, and
 *   `android.permission.DETECT_SCREEN_CAPTURE` is granted; unregisters on stop, unsubscribe, and
 *   teardown. No-op on API < 34 or when the permission is not declared.
 *
 * All methods must be called on the Android main thread.
 */
internal class RuneDeviceSignals(
    context: Context,
    private val findActivity: () -> Activity?,
    private val onShake: () -> Unit,
    private val onScreenshot: () -> Unit,
) {
    private val appContext: Context = context.applicationContext ?: context
    private var wantShake = false
    private var wantScreenshot = false
    private var started = false
    private var resumed = false
    private var destroyed = false
    private var warnedMissingPermission = false

    private var sensorManager: SensorManager? = null
    private var shakeListener: SensorEventListener? = null
    private var peakCount = 0
    private var firstPeakMs = 0L
    private var lastPeakMs = 0L
    private var lastShakeMs = 0L

    private var captureActivityRef: WeakReference<Activity>? = null
    private var captureCallback: Any? = null

    fun setMask(mask: Int) {
        if (destroyed) return
        val nextShake = (mask and SIGNAL_SHAKE) != 0
        val nextScreenshot = (mask and SIGNAL_SCREENSHOT) != 0
        if (nextShake == wantShake && nextScreenshot == wantScreenshot) return
        wantShake = nextShake
        wantScreenshot = nextScreenshot
        sync()
    }

    fun onStart() {
        if (destroyed) return
        started = true
        syncScreenshot()
    }

    fun onResume() {
        if (destroyed) return
        started = true
        resumed = true
        sync()
    }

    fun onPause() {
        resumed = false
        syncShake()
    }

    fun onStop() {
        resumed = false
        started = false
        sync()
    }

    fun teardown() {
        destroyed = true
        wantShake = false
        wantScreenshot = false
        resumed = false
        started = false
        unregisterShake()
        unregisterScreenshot()
    }

    private fun sync() {
        syncShake()
        syncScreenshot()
    }

    private fun syncShake() {
        val active = !destroyed && wantShake && resumed
        if (!active) {
            unregisterShake()
            return
        }
        if (shakeListener != null) return
        val manager = sensorManager
            ?: (appContext.getSystemService(Context.SENSOR_SERVICE) as? SensorManager)
                ?.also { sensorManager = it }
            ?: return
        val accelerometer = manager.getDefaultSensor(Sensor.TYPE_ACCELEROMETER) ?: return
        resetShakeDetector()
        val listener = object : SensorEventListener {
            override fun onSensorChanged(event: SensorEvent?) {
                if (destroyed || !wantShake || !resumed || event == null) return
                val values = event.values
                if (values.size < 3) return
                if (recordSample(values[0], values[1], values[2], SystemClock.elapsedRealtime())) {
                    onShake()
                }
            }

            override fun onAccuracyChanged(sensor: Sensor?, accuracy: Int) = Unit
        }
        try {
            if (manager.registerListener(listener, accelerometer, SensorManager.SENSOR_DELAY_UI)) {
                shakeListener = listener
            }
        } catch (_: Throwable) {
            shakeListener = null
        }
    }

    private fun unregisterShake() {
        val listener = shakeListener
        shakeListener = null
        resetShakeDetector()
        if (listener != null) {
            try {
                sensorManager?.unregisterListener(listener)
            } catch (_: Throwable) {
                // Ignore teardown races with SensorService.
            }
        }
    }

    private fun resetShakeDetector() {
        peakCount = 0
        firstPeakMs = 0L
        lastPeakMs = 0L
    }

    private fun recordSample(x: Float, y: Float, z: Float, nowMs: Long): Boolean {
        if (!x.isFinite() || !y.isFinite() || !z.isFinite()) return false
        val gx = x / SensorManager.GRAVITY_EARTH
        val gy = y / SensorManager.GRAVITY_EARTH
        val gz = z / SensorManager.GRAVITY_EARTH
        val gForce = sqrt(gx * gx + gy * gy + gz * gz)
        if (!gForce.isFinite() || gForce < SHAKE_THRESHOLD_G) return false
        if (lastShakeMs != 0L && (nowMs - lastShakeMs) < SHAKE_COOLDOWN_MS) return false
        if (peakCount == 0 || (nowMs - firstPeakMs) > SHAKE_WINDOW_MS) {
            peakCount = 1
            firstPeakMs = nowMs
            lastPeakMs = nowMs
            return false
        }
        if ((nowMs - lastPeakMs) < SHAKE_MIN_PEAK_GAP_MS) return false
        peakCount += 1
        lastPeakMs = nowMs
        if (peakCount >= SHAKE_REQUIRED_PEAKS) {
            resetShakeDetector()
            lastShakeMs = nowMs
            return true
        }
        return false
    }

    private fun syncScreenshot() {
        if (Build.VERSION.SDK_INT < 34) return
        val active = !destroyed && wantScreenshot && started
        if (!active) {
            unregisterScreenshot()
            return
        }
        if (captureCallback != null) return
        val activity = findActivity() ?: return
        if (activity.isDestroyed) return
        if (!Api34ScreenCapture.hasPermission(activity)) {
            if (!warnedMissingPermission) {
                warnedMissingPermission = true
                Log.w(
                    TAG,
                    "App::on_screenshot registered, but android.permission.DETECT_SCREEN_CAPTURE is not granted; skipping screenshot listener",
                )
            }
            return
        }
        try {
            val cb = Api34ScreenCapture.register(activity) {
                if (!destroyed && wantScreenshot && started) {
                    onScreenshot()
                }
            }
            captureActivityRef = WeakReference(activity)
            captureCallback = cb
        } catch (_: SecurityException) {
            captureActivityRef = null
            captureCallback = null
        } catch (_: Throwable) {
            captureActivityRef = null
            captureCallback = null
        }
    }

    private fun unregisterScreenshot() {
        val cb = captureCallback
        val activity = captureActivityRef?.get()
        captureCallback = null
        captureActivityRef = null
        if (Build.VERSION.SDK_INT < 34 || cb == null || activity == null) return
        try {
            Api34ScreenCapture.unregister(activity, cb)
        } catch (_: Throwable) {
            // Ignore teardown races if the Activity is already finishing or unregistered.
        }
    }

    private object Api34ScreenCapture {
        private const val PERMISSION_DETECT_SCREEN_CAPTURE =
            "android.permission.DETECT_SCREEN_CAPTURE"

        fun hasPermission(activity: Activity): Boolean =
            activity.checkSelfPermission(PERMISSION_DETECT_SCREEN_CAPTURE) ==
                PackageManager.PERMISSION_GRANTED

        fun register(activity: Activity, onCaptured: () -> Unit): Any {
            val callback = object : Activity.ScreenCaptureCallback {
                override fun onScreenCaptured() {
                    onCaptured()
                }
            }
            activity.registerScreenCaptureCallback(activity.mainExecutor, callback)
            return callback
        }

        fun unregister(activity: Activity, callback: Any) {
            val typed = callback as? Activity.ScreenCaptureCallback ?: return
            activity.unregisterScreenCaptureCallback(typed)
        }
    }

    companion object {
        private const val TAG = "Rune"
        const val SIGNAL_SHAKE = 1
        const val SIGNAL_SCREENSHOT = 2
        private const val SHAKE_THRESHOLD_G = 2.7f
        private const val SHAKE_REQUIRED_PEAKS = 2
        private const val SHAKE_MIN_PEAK_GAP_MS = 100L
        private const val SHAKE_WINDOW_MS = 1_000L
        private const val SHAKE_COOLDOWN_MS = 600L
    }
}
