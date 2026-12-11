package dev.rune

import android.app.Activity
import android.app.KeyguardManager
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.DialogInterface
import android.hardware.biometrics.BiometricManager
import android.hardware.biometrics.BiometricPrompt
import android.os.Build
import android.os.CancellationSignal
import android.os.Handler
import android.os.Looper
import java.util.concurrent.Executor

/**
 * AndroidX-free host implementation of `Tx::request_user_presence` attached to a [RuneActivity].
 *
 * - **API 30+**: `BiometricPrompt` with `setAllowedAuthenticators(BIOMETRIC_STRONG | DEVICE_CREDENTIAL)`
 *   when [allowDeviceCredential] is `true` (no negative button), or `BIOMETRIC_STRONG` plus
 *   `setNegativeButton` otherwise.
 * - **API 29**: `BiometricPrompt` with `setDeviceCredentialAllowed(true)` (no negative button)
 *   when [allowDeviceCredential] is `true`, or biometric plus `setNegativeButton` otherwise.
 * - **API 28**: `BiometricPrompt` with `setNegativeButton` for biometric-only requests, and
 *   `KeyguardManager.createConfirmDeviceCredentialIntent` when [allowDeviceCredential] is `true`.
 * - **API 26–27**: `KeyguardManager.createConfirmDeviceCredentialIntent` when
 *   [allowDeviceCredential] is `true`, and `Unavailable` for biometric-only requests (never
 *   silently downgrades to PIN/pattern/password).
 *
 * API-gated platform classes live inside nested objects so ART verification on API 26–27 never
 * touches `BiometricPrompt` (API 28) or `BiometricManager` (API 29).
 */
internal class RuneUserPresence(
    private val activity: Activity,
    private val view: RuneView,
    private val requestCode: Int,
) {
    private val mainHandler = Handler(Looper.getMainLooper())
    private val mainExecutor = Executor { command ->
        if (Looper.myLooper() == Looper.getMainLooper()) {
            command.run()
        } else {
            mainHandler.post(command)
        }
    }

    private var pendingBiometricId: Long? = null
    private var pendingBiometricSignal: CancellationSignal? = null
    private var pendingCredentialId: Long? = null

    fun launch(
        requestId: Long,
        reason: String,
        cancelLabel: String?,
        allowDeviceCredential: Boolean,
    ) {
        cancelBiometricOnly()
        val sdk = Build.VERSION.SDK_INT
        try {
            when {
                sdk >= 30 -> Api30.launch(this, requestId, reason, cancelLabel, allowDeviceCredential)
                sdk == 29 -> Api29.launch(this, requestId, reason, cancelLabel, allowDeviceCredential)
                sdk == 28 && !allowDeviceCredential ->
                    Api28.launchBiometricOnly(this, requestId, reason, cancelLabel)
                sdk >= 26 && allowDeviceCredential ->
                    launchKeyguardCredential(requestId, reason)
                else -> view.deliverUserPresenceUnavailable(requestId)
            }
        } catch (e: SecurityException) {
            clearBiometric(requestId)
            view.deliverUserPresenceFailed(
                requestId,
                e.message ?: "permission denied (declare android.permission.USE_BIOMETRIC)",
            )
        } catch (e: IllegalArgumentException) {
            clearBiometric(requestId)
            view.deliverUserPresenceFailed(
                requestId,
                e.message ?: "invalid Android biometric prompt configuration",
            )
        } catch (t: Throwable) {
            clearBiometric(requestId)
            view.deliverUserPresenceFailed(requestId, t.message ?: t.javaClass.simpleName)
        }
    }

    /**
     * Cancels any active in-window `BiometricPrompt` when the hosting [Activity] pauses.
     *
     * Leaves an in-flight API 26–28 `KeyguardManager` `startActivityForResult` intent alive across
     * `onPause()` because starting the system credential activity itself pauses [activity]; that
     * path finishes via [onActivityResult] or [onDestroy].
     */
    fun onPause() {
        cancelBiometricOnly()
    }

    /**
     * Transfers ownership of any in-flight API 26–28 `KeyguardManager` credential request ID so
     * a recreated [Activity] can deliver its `onActivityResult` without cancelling the prompt.
     */
    fun takePendingCredentialId(): Long? {
        val id = pendingCredentialId
        pendingCredentialId = null
        return id
    }

    /** Restores a transferred API 26–28 `KeyguardManager` credential request ID after recreation. */
    fun restorePendingCredentialId(requestId: Long?) {
        pendingCredentialId = requestId
    }

    /**
     * Detaches for a configuration-change recreation: cancels any in-window `BiometricPrompt`
     * (tied to the dying window) while leaving any transferred credential request ID untouched.
     */
    fun detachForConfigChange() {
        cancelBiometricOnly()
        pendingCredentialId = null
        mainHandler.removeCallbacksAndMessages(null)
    }

    /** Cancels every pending biometric prompt or credential activity request on destroy. */
    fun onDestroy() {
        cancelBiometricOnly()
        val credId = pendingCredentialId
        pendingCredentialId = null
        mainHandler.removeCallbacksAndMessages(null)
        if (credId != null) {
            view.deliverUserPresenceCancelled(credId)
        }
    }

    /** Handles `Activity.onActivityResult` for the API 26–28 `KeyguardManager` path. */
    fun onActivityResult(code: Int, resultCode: Int): Boolean {
        if (code != requestCode) {
            return false
        }
        val id = pendingCredentialId
        pendingCredentialId = null
        if (id != null) {
            view.onUserPresenceActivityResult(id, resultCode)
            return true
        }
        return false
    }

    private fun cancelBiometricOnly() {
        val id = pendingBiometricId
        val signal = pendingBiometricSignal
        pendingBiometricId = null
        pendingBiometricSignal = null
        signal?.cancel()
        if (id != null) {
            view.deliverUserPresenceCancelled(id)
        }
    }

    private fun claimBiometric(requestId: Long): Boolean {
        if (pendingBiometricId != requestId) {
            return false
        }
        pendingBiometricId = null
        pendingBiometricSignal = null
        return true
    }

    private fun clearBiometric(requestId: Long) {
        if (pendingBiometricId == requestId) {
            pendingBiometricId = null
            pendingBiometricSignal = null
        }
    }

    private fun resolvedCancelLabel(cancelLabel: String?): String {
        val trimmed = cancelLabel?.trim()
        return if (!trimmed.isNullOrEmpty()) {
            trimmed
        } else {
            activity.getString(android.R.string.cancel)
        }
    }

    private fun deliverBiometricError(requestId: Long, errorCode: Int, errString: CharSequence) {
        if (!claimBiometric(requestId)) {
            return
        }
        val message = errString.toString().trim()
        when (errorCode) {
            ERROR_CANCELED, ERROR_USER_CANCELED -> view.deliverUserPresenceCancelled(requestId)
            ERROR_NO_BIOMETRICS, ERROR_NO_DEVICE_CREDENTIAL ->
                view.deliverUserPresenceNotEnrolled(requestId)
            ERROR_HW_UNAVAILABLE, ERROR_HW_NOT_PRESENT, ERROR_SECURITY_UPDATE_REQUIRED ->
                view.deliverUserPresenceUnavailable(requestId)
            ERROR_LOCKOUT, ERROR_LOCKOUT_PERMANENT -> view.deliverUserPresenceLockedOut(requestId)
            ERROR_TIMEOUT -> view.deliverUserPresenceFailed(
                requestId,
                message.ifEmpty { "authentication timed out" },
            )
            else -> view.deliverUserPresenceFailed(
                requestId,
                message.ifEmpty { "authentication failed ($errorCode)" },
            )
        }
    }

    @Suppress("DEPRECATION")
    private fun launchKeyguardCredential(requestId: Long, reason: String) {
        val km = activity.getSystemService(Context.KEYGUARD_SERVICE) as? KeyguardManager
        if (km == null) {
            view.deliverUserPresenceUnavailable(requestId)
            return
        }
        if (!km.isDeviceSecure) {
            view.deliverUserPresenceNotEnrolled(requestId)
            return
        }
        val intent = km.createConfirmDeviceCredentialIntent(reason, null)
        if (intent == null) {
            view.deliverUserPresenceNotEnrolled(requestId)
            return
        }
        pendingCredentialId = requestId
        try {
            activity.startActivityForResult(intent, requestCode)
        } catch (_: ActivityNotFoundException) {
            pendingCredentialId = null
            view.deliverUserPresenceUnavailable(requestId)
        } catch (e: SecurityException) {
            pendingCredentialId = null
            view.deliverUserPresenceFailed(
                requestId,
                e.message ?: "permission denied launching device credential prompt",
            )
        }
    }

    private object Api30 {
        fun launch(
            owner: RuneUserPresence,
            requestId: Long,
            reason: String,
            cancelLabel: String?,
            allowDeviceCredential: Boolean,
        ) {
            val authenticators = if (allowDeviceCredential) {
                BiometricManager.Authenticators.BIOMETRIC_STRONG or
                    BiometricManager.Authenticators.DEVICE_CREDENTIAL
            } else {
                BiometricManager.Authenticators.BIOMETRIC_STRONG
            }
            val bm = owner.activity.getSystemService(BiometricManager::class.java)
            if (bm == null) {
                owner.view.deliverUserPresenceUnavailable(requestId)
                return
            }
            when (bm.canAuthenticate(authenticators)) {
                BiometricManager.BIOMETRIC_SUCCESS -> {}
                BiometricManager.BIOMETRIC_ERROR_NONE_ENROLLED -> {
                    owner.view.deliverUserPresenceNotEnrolled(requestId)
                    return
                }
                else -> {
                    owner.view.deliverUserPresenceUnavailable(requestId)
                    return
                }
            }
            val builder = BiometricPrompt.Builder(owner.activity)
                .setTitle(reason)
                .setAllowedAuthenticators(authenticators)
            // Android forbids setNegativeButton when DEVICE_CREDENTIAL is allowed.
            if (!allowDeviceCredential) {
                builder.setNegativeButton(
                    owner.resolvedCancelLabel(cancelLabel),
                    owner.mainExecutor,
                    DialogInterface.OnClickListener { _, _ ->
                        if (owner.claimBiometric(requestId)) {
                            owner.view.deliverUserPresenceCancelled(requestId)
                        }
                    },
                )
            }
            Api28.authenticate(owner, requestId, builder.build())
        }
    }

    private object Api29 {
        @Suppress("DEPRECATION")
        fun launch(
            owner: RuneUserPresence,
            requestId: Long,
            reason: String,
            cancelLabel: String?,
            allowDeviceCredential: Boolean,
        ) {
            val bm = owner.activity.getSystemService(BiometricManager::class.java)
            if (allowDeviceCredential) {
                val km = owner.activity.getSystemService(Context.KEYGUARD_SERVICE) as? KeyguardManager
                val deviceSecure = km?.isDeviceSecure == true
                val bioStatus = bm?.canAuthenticate() ?: BiometricManager.BIOMETRIC_ERROR_NO_HARDWARE
                if (!deviceSecure && bioStatus != BiometricManager.BIOMETRIC_SUCCESS) {
                    if (km != null || bioStatus == BiometricManager.BIOMETRIC_ERROR_NONE_ENROLLED) {
                        owner.view.deliverUserPresenceNotEnrolled(requestId)
                    } else {
                        owner.view.deliverUserPresenceUnavailable(requestId)
                    }
                    return
                }
                // Android API 29 forbids setNegativeButton when setDeviceCredentialAllowed(true).
                val prompt = BiometricPrompt.Builder(owner.activity)
                    .setTitle(reason)
                    .setDeviceCredentialAllowed(true)
                    .build()
                Api28.authenticate(owner, requestId, prompt)
            } else {
                if (bm == null) {
                    owner.view.deliverUserPresenceUnavailable(requestId)
                    return
                }
                when (bm.canAuthenticate()) {
                    BiometricManager.BIOMETRIC_SUCCESS -> {}
                    BiometricManager.BIOMETRIC_ERROR_NONE_ENROLLED -> {
                        owner.view.deliverUserPresenceNotEnrolled(requestId)
                        return
                    }
                    else -> {
                        owner.view.deliverUserPresenceUnavailable(requestId)
                        return
                    }
                }
                Api28.launchBiometricOnly(owner, requestId, reason, cancelLabel)
            }
        }
    }

    private object Api28 {
        fun launchBiometricOnly(
            owner: RuneUserPresence,
            requestId: Long,
            reason: String,
            cancelLabel: String?,
        ) {
            val prompt = BiometricPrompt.Builder(owner.activity)
                .setTitle(reason)
                .setNegativeButton(
                    owner.resolvedCancelLabel(cancelLabel),
                    owner.mainExecutor,
                    DialogInterface.OnClickListener { _, _ ->
                        if (owner.claimBiometric(requestId)) {
                            owner.view.deliverUserPresenceCancelled(requestId)
                        }
                    },
                )
                .build()
            authenticate(owner, requestId, prompt)
        }

        fun authenticate(
            owner: RuneUserPresence,
            requestId: Long,
            prompt: BiometricPrompt,
        ) {
            val signal = CancellationSignal()
            owner.pendingBiometricId = requestId
            owner.pendingBiometricSignal = signal
            prompt.authenticate(
                signal,
                owner.mainExecutor,
                object : BiometricPrompt.AuthenticationCallback() {
                    override fun onAuthenticationSucceeded(
                        result: BiometricPrompt.AuthenticationResult,
                    ) {
                        if (owner.claimBiometric(requestId)) {
                            owner.view.deliverUserPresenceSuccess(requestId)
                        }
                    }

                    override fun onAuthenticationError(
                        errorCode: Int,
                        errString: CharSequence,
                    ) {
                        owner.deliverBiometricError(requestId, errorCode, errString)
                    }

                    override fun onAuthenticationFailed() {
                        // Recoverable mismatch (e.g. unrecognized fingerprint); prompt stays open.
                    }
                },
            )
        }
    }

    private companion object {
        // Numeric BiometricPrompt.BIOMETRIC_ERROR_* constants (API 28–30) so API 26–27 class
        // loading never resolves BiometricPrompt fields.
        private const val ERROR_HW_UNAVAILABLE = 1
        private const val ERROR_TIMEOUT = 3
        private const val ERROR_CANCELED = 5
        private const val ERROR_LOCKOUT = 7
        private const val ERROR_LOCKOUT_PERMANENT = 9
        private const val ERROR_USER_CANCELED = 10
        private const val ERROR_NO_BIOMETRICS = 11
        private const val ERROR_HW_NOT_PRESENT = 12
        private const val ERROR_NO_DEVICE_CREDENTIAL = 14
        private const val ERROR_SECURITY_UPDATE_REQUIRED = 15
    }
}
