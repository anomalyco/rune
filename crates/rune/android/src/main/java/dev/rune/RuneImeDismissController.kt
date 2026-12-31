package dev.rune

import android.animation.Animator
import android.animation.AnimatorListenerAdapter
import android.animation.ValueAnimator
import android.graphics.Insets
import android.os.CancellationSignal
import android.view.View
import android.view.WindowInsets
import android.view.WindowInsetsAnimationControlListener
import android.view.WindowInsetsAnimationController
import android.view.animation.DecelerateInterpolator
import android.view.animation.LinearInterpolator

/**
 * Drives the system software keyboard interactively on Android 11+ (API 30+) using
 * [android.view.WindowInsetsController.controlWindowInsetsAnimation] for
 * `KeyboardDismissMode::Interactive`.
 *
 * Callers must only instantiate or reference this class when `Build.VERSION.SDK_INT >= 30`.
 */
internal class RuneImeDismissController(
    private val view: View,
    private val onFallbackHide: () -> Unit,
) {
    private var controller: WindowInsetsAnimationController? = null
    private var pendingCancel: CancellationSignal? = null
    private var settleAnimator: ValueAnimator? = null
    private var pendingBottomPx: Int = -1
    private var requestToken: Int = 0
    private var settlingToHidden: Boolean = false
    private var failedForGesture: Boolean = false

    fun isSettlingToHidden(): Boolean = settlingToHidden

    fun dispatch(phase: Int, value: Int) {
        when (phase) {
            PHASE_UPDATE -> update(value)
            PHASE_FINISH_DISMISS -> finish(show = false, durationMs = value)
            PHASE_FINISH_RESTORE -> finish(show = true, durationMs = value)
            PHASE_CANCEL -> cancel()
        }
    }

    private fun update(targetBottomPx: Int) {
        if (failedForGesture) return
        stopSettleAnimator()
        settlingToHidden = false
        pendingBottomPx = targetBottomPx.coerceAtLeast(0)

        val active = controller
        if (active != null) {
            if (!active.isFinished && !active.isCancelled) {
                applyBottom(active, pendingBottomPx)
                return
            }
            controller = null
        }
        if (pendingCancel != null) {
            return
        }
        val wic = view.windowInsetsController ?: run {
            failedForGesture = true
            return
        }
        val token = ++requestToken
        val signal = CancellationSignal()
        pendingCancel = signal
        wic.controlWindowInsetsAnimation(
            WindowInsets.Type.ime(),
            -1L,
            LINEAR_INTERPOLATOR,
            signal,
            object : WindowInsetsAnimationControlListener {
                override fun onReady(c: WindowInsetsAnimationController, types: Int) {
                    if (token != requestToken) {
                        if (!c.isFinished && !c.isCancelled) {
                            c.finish(true)
                        }
                        return
                    }
                    pendingCancel = null
                    controller = c
                    val target = pendingBottomPx
                    if (target >= 0) {
                        applyBottom(c, target)
                    }
                }

                override fun onFinished(c: WindowInsetsAnimationController) {
                    if (token != requestToken) return
                    clearState()
                }

                override fun onCancelled(c: WindowInsetsAnimationController?) {
                    if (token != requestToken) return
                    val wasSettlingToHidden = settlingToHidden
                    val wasDragging = pendingBottomPx >= 0 && settleAnimator == null
                    clearState()
                    if (wasDragging) {
                        failedForGesture = true
                    }
                    if (wasSettlingToHidden) {
                        onFallbackHide()
                    }
                }
            },
        )
    }

    private fun finish(show: Boolean, durationMs: Int) {
        failedForGesture = false
        stopSettleAnimator()
        val active = controller
        if (active == null || active.isFinished || active.isCancelled) {
            val signal = pendingCancel
            requestToken++
            clearState()
            signal?.cancel()
            if (!show) {
                onFallbackHide()
            }
            return
        }
        settlingToHidden = !show
        pendingBottomPx = -1
        val start = active.currentInsets.bottom
        val end = if (show) active.shownStateInsets.bottom else active.hiddenStateInsets.bottom
        val dur = durationMs.coerceIn(0, MAX_SETTLE_MS).toLong()
        if (dur <= 0L || start == end) {
            finishController(active, show)
            return
        }
        val token = requestToken
        val animator = ValueAnimator.ofInt(start, end).apply {
            duration = dur
            interpolator = DECELERATE_INTERPOLATOR
            var aborted = false
            addUpdateListener { anim ->
                if (!aborted && token == requestToken && controller === active &&
                    !active.isFinished && !active.isCancelled
                ) {
                    applyBottom(active, anim.animatedValue as Int)
                }
            }
            addListener(object : AnimatorListenerAdapter() {
                override fun onAnimationCancel(animation: Animator) {
                    aborted = true
                }

                override fun onAnimationEnd(animation: Animator) {
                    if (!aborted && token == requestToken && controller === active) {
                        settleAnimator = null
                        finishController(active, show)
                    }
                }
            })
        }
        settleAnimator = animator
        animator.start()
    }

    fun cancel() {
        failedForGesture = false
        requestToken++
        stopSettleAnimator()
        val signal = pendingCancel
        val active = controller
        clearState()
        signal?.cancel()
        if (active != null && !active.isFinished && !active.isCancelled) {
            active.finish(true)
        }
    }

    private fun finishController(c: WindowInsetsAnimationController, show: Boolean) {
        requestToken++
        clearState()
        if (!c.isFinished && !c.isCancelled) {
            c.finish(show)
        } else if (!show) {
            onFallbackHide()
        }
    }

    private fun applyBottom(c: WindowInsetsAnimationController, targetBottomPx: Int) {
        val hidden = c.hiddenStateInsets.bottom
        val shown = c.shownStateInsets.bottom
        val lo = minOf(hidden, shown)
        val hi = maxOf(hidden, shown)
        val clamped = targetBottomPx.coerceIn(lo, hi)
        val span = (shown - hidden).coerceAtLeast(1)
        val fraction = ((shown - clamped).toFloat() / span.toFloat()).coerceIn(0f, 1f)
        c.setInsetsAndAlpha(Insets.of(0, 0, 0, clamped), 1f, fraction)
    }

    private fun stopSettleAnimator() {
        val anim = settleAnimator ?: return
        settleAnimator = null
        anim.cancel()
    }

    private fun clearState() {
        stopSettleAnimator()
        controller = null
        pendingCancel = null
        pendingBottomPx = -1
        settlingToHidden = false
    }

    companion object {
        const val PHASE_UPDATE = 0
        const val PHASE_FINISH_DISMISS = 1
        const val PHASE_FINISH_RESTORE = 2
        const val PHASE_CANCEL = 3
        private const val MAX_SETTLE_MS = 500
        private val LINEAR_INTERPOLATOR = LinearInterpolator()
        private val DECELERATE_INTERPOLATOR = DecelerateInterpolator()
    }
}
