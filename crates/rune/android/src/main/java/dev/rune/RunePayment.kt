package dev.rune

import android.app.Activity
import android.content.Intent
import org.json.JSONObject
import java.lang.reflect.InvocationTargetException
import java.lang.reflect.Method
import java.lang.reflect.Proxy

/**
 * AndroidX-free, AAR-free Google Pay host helper for `Tx::pay` attached to a [RuneActivity].
 *
 * Resolves `com.google.android.gms:play-services-wallet` and `play-services-tasks` via reflection
 * only when a payment is requested, so default Rune Android builds compile against bare
 * `android.jar` without bundling proprietary Google Play Services libraries. Host apps that want
 * Google Pay add `play-services-wallet` and the `com.google.android.gms.wallet.api.enabled`
 * manifest metadata themselves, or override [RuneView.onPayment] to drive their own launcher.
 *
 * Only `paymentMethodData.tokenizationData.token` is extracted and forwarded to Rust; card numbers
 * and card-detail fields are never passed across JNI.
 */
internal class RunePayment(
    private val activity: Activity,
    private val view: RuneView,
    private val requestCode: Int,
) {
    private var pendingRequestId: Long? = null
    private var sheetLaunched: Boolean = false

    fun launch(
        requestId: Long,
        environment: Int,
        isReadyJson: String,
        paymentDataJson: String,
    ) {
        if (pendingRequestId != null) {
            view.deliverPaymentFailed(requestId, "a payment sheet is already open")
            return
        }
        val api = WalletApi.load()
        if (api == null) {
            view.deliverPaymentFailed(
                requestId,
                "Google Pay SDK (com.google.android.gms:play-services-wallet) is not bundled in this app",
            )
            return
        }
        pendingRequestId = requestId
        sheetLaunched = false
        try {
            val builder = api.optionsBuilderCtor.newInstance()
            api.setEnvironment.invoke(builder, environment)
            val options = api.buildOptions.invoke(builder)
            val client = api.getPaymentsClient.invoke(null, activity, options)
                ?: throw IllegalStateException("Wallet.getPaymentsClient returned null")
            val readyReq = api.isReadyFromJson.invoke(null, isReadyJson)
                ?: throw IllegalStateException("IsReadyToPayRequest.fromJson returned null")
            val readyTask = api.isReadyToPay.invoke(client, readyReq)
                ?: throw IllegalStateException("PaymentsClient.isReadyToPay returned null")

            val listener = Proxy.newProxyInstance(
                api.onCompleteListenerClass.classLoader,
                arrayOf(api.onCompleteListenerClass),
            ) { _, method, args ->
                if (method.name == "onComplete" && args != null && args.isNotEmpty()) {
                    onReadyComplete(api, client, requestId, paymentDataJson, args[0])
                }
                null
            }
            api.addOnCompleteListener.invoke(readyTask, activity, listener)
        } catch (t: Throwable) {
            clearIfMatches(requestId)
            view.deliverPaymentFailed(requestId, describeError(t, "failed to check Google Pay readiness"))
        }
    }

    private fun onReadyComplete(
        api: WalletApi,
        client: Any,
        requestId: Long,
        paymentDataJson: String,
        task: Any?,
    ) {
        if (pendingRequestId != requestId) {
            return
        }
        if (activity.isFinishing || activity.isDestroyed) {
            clearIfMatches(requestId)
            view.deliverPaymentCancelled(requestId)
            return
        }
        try {
            val successful = task != null && (api.taskIsSuccessful.invoke(task) as? Boolean == true)
            if (!successful) {
                val exc = task?.let { api.taskGetException.invoke(it) as? Throwable }
                clearIfMatches(requestId)
                val msg = if (exc != null) {
                    describeError(exc, "Google Pay readiness check failed")
                } else {
                    "Google Pay is not ready on this device"
                }
                view.deliverPaymentFailed(requestId, msg)
                return
            }
            val ready = api.taskGetResult.invoke(task) as? Boolean == true
            if (!ready) {
                clearIfMatches(requestId)
                view.deliverPaymentFailed(requestId, "Google Pay is not ready on this device")
                return
            }
            val dataReq = api.paymentDataRequestFromJson.invoke(null, paymentDataJson)
                ?: throw IllegalStateException("PaymentDataRequest.fromJson returned null")
            val loadTask = api.loadPaymentData.invoke(client, dataReq)
                ?: throw IllegalStateException("PaymentsClient.loadPaymentData returned null")
            sheetLaunched = true
            api.resolveTask.invoke(null, loadTask, activity, requestCode)
        } catch (t: Throwable) {
            clearIfMatches(requestId)
            view.deliverPaymentFailed(requestId, describeError(t, "failed to launch Google Pay sheet"))
        }
    }

    /** Handles `Activity.onActivityResult` for a launched Google Pay sheet. */
    fun onActivityResult(code: Int, resultCode: Int, data: Intent?): Boolean {
        if (code != requestCode) {
            return false
        }
        val requestId = pendingRequestId ?: return true
        pendingRequestId = null
        sheetLaunched = false
        when (resultCode) {
            Activity.RESULT_OK -> {
                if (data == null) {
                    view.deliverPaymentFailed(requestId, "Google Pay returned no result data")
                    return true
                }
                val api = WalletApi.load()
                if (api == null) {
                    view.deliverPaymentFailed(requestId, "Google Pay SDK is unavailable")
                    return true
                }
                try {
                    val paymentData = api.paymentDataFromIntent.invoke(null, data)
                    val json = paymentData?.let { api.paymentDataToJson.invoke(it) as? String }
                    val token = json?.let(::extractToken)
                    if (token != null) {
                        view.deliverPaymentPaid(requestId, token)
                    } else {
                        view.deliverPaymentFailed(requestId, "Google Pay returned an empty payment token")
                    }
                } catch (t: Throwable) {
                    view.deliverPaymentFailed(requestId, describeError(t, "failed to read Google Pay token"))
                }
            }
            Activity.RESULT_CANCELED -> view.deliverPaymentCancelled(requestId)
            else -> {
                val message = readStatusError(data, resultCode)
                view.deliverPaymentFailed(requestId, message)
            }
        }
        return true
    }

    /**
     * Transfers ownership of an already-launched Google Pay sheet request ID across a
     * configuration-change recreation so the new [Activity] can deliver `onActivityResult`.
     *
     * If `isReadyToPay` was still in flight when the old [Activity] began recreating, returns
     * `null` so [detachForConfigChange] cancels it cleanly instead of leaving it stranded.
     */
    fun takePendingRequestId(): Long? {
        if (!sheetLaunched) {
            return null
        }
        val id = pendingRequestId
        pendingRequestId = null
        sheetLaunched = false
        return id
    }

    /** Restores a transferred Google Pay sheet request ID after configuration-change recreation. */
    fun restorePendingRequestId(requestId: Long?) {
        pendingRequestId = requestId
        sheetLaunched = requestId != null
    }

    /** Detaches for a configuration-change recreation, cancelling any unlaunched readiness check. */
    fun detachForConfigChange() {
        val id = pendingRequestId
        val launched = sheetLaunched
        pendingRequestId = null
        sheetLaunched = false
        if (id != null && !launched) {
            view.deliverPaymentCancelled(id)
        }
    }

    /** Cancels any pending payment request when the hosting [Activity] is permanently destroyed. */
    fun onDestroy() {
        val id = pendingRequestId
        pendingRequestId = null
        sheetLaunched = false
        if (id != null) {
            view.deliverPaymentCancelled(id)
        }
    }

    private fun clearIfMatches(requestId: Long) {
        if (pendingRequestId == requestId) {
            pendingRequestId = null
            sheetLaunched = false
        }
    }

    private fun readStatusError(data: Intent?, resultCode: Int): String {
        val api = WalletApi.load()
        if (api != null && data != null) {
            try {
                val status = api.getStatusFromIntent.invoke(null, data)
                if (status != null) {
                    val code = api.statusGetCode.invoke(status) as? Int
                    val msg = (api.statusGetMessage.invoke(status) as? String)?.trim().orEmpty()
                    if (msg.isNotEmpty() && code != null) {
                        return "Google Pay failed ($code): $msg"
                    }
                    if (msg.isNotEmpty()) {
                        return msg
                    }
                    if (code != null) {
                        return "Google Pay failed (status $code)"
                    }
                }
            } catch (_: Throwable) {
                // Fall through to generic result-code message.
            }
        }
        return if (resultCode == RESULT_ERROR) {
            "Google Pay sheet returned an error"
        } else {
            "Google Pay sheet failed (result $resultCode)"
        }
    }

    private class WalletApi(
        val optionsBuilderCtor: java.lang.reflect.Constructor<*>,
        val setEnvironment: Method,
        val buildOptions: Method,
        val getPaymentsClient: Method,
        val isReadyFromJson: Method,
        val isReadyToPay: Method,
        val paymentDataRequestFromJson: Method,
        val loadPaymentData: Method,
        val resolveTask: Method,
        val getStatusFromIntent: Method,
        val statusGetCode: Method,
        val statusGetMessage: Method,
        val paymentDataFromIntent: Method,
        val paymentDataToJson: Method,
        val onCompleteListenerClass: Class<*>,
        val addOnCompleteListener: Method,
        val taskIsSuccessful: Method,
        val taskGetResult: Method,
        val taskGetException: Method,
    ) {
        companion object {
            @Volatile
            private var probed: Boolean = false

            @Volatile
            private var cached: WalletApi? = null

            fun load(): WalletApi? {
                if (probed) {
                    return cached
                }
                val resolved = try {
                    val wallet = Class.forName("com.google.android.gms.wallet.Wallet")
                    val options = Class.forName("com.google.android.gms.wallet.Wallet\$WalletOptions")
                    val builder = Class.forName("com.google.android.gms.wallet.Wallet\$WalletOptions\$Builder")
                    val client = Class.forName("com.google.android.gms.wallet.PaymentsClient")
                    val isReadyReq = Class.forName("com.google.android.gms.wallet.IsReadyToPayRequest")
                    val payDataReq = Class.forName("com.google.android.gms.wallet.PaymentDataRequest")
                    val payData = Class.forName("com.google.android.gms.wallet.PaymentData")
                    val autoResolve = Class.forName("com.google.android.gms.wallet.AutoResolveHelper")
                    val status = Class.forName("com.google.android.gms.common.api.Status")
                    val task = Class.forName("com.google.android.gms.tasks.Task")
                    val listener = Class.forName("com.google.android.gms.tasks.OnCompleteListener")
                    WalletApi(
                        optionsBuilderCtor = builder.getConstructor(),
                        setEnvironment = builder.getMethod("setEnvironment", Int::class.javaPrimitiveType),
                        buildOptions = builder.getMethod("build"),
                        getPaymentsClient = wallet.getMethod("getPaymentsClient", Activity::class.java, options),
                        isReadyFromJson = isReadyReq.getMethod("fromJson", String::class.java),
                        isReadyToPay = client.getMethod("isReadyToPay", isReadyReq),
                        paymentDataRequestFromJson = payDataReq.getMethod("fromJson", String::class.java),
                        loadPaymentData = client.getMethod("loadPaymentData", payDataReq),
                        resolveTask = autoResolve.getMethod(
                            "resolveTask",
                            task,
                            Activity::class.java,
                            Int::class.javaPrimitiveType,
                        ),
                        getStatusFromIntent = autoResolve.getMethod("getStatusFromIntent", Intent::class.java),
                        statusGetCode = status.getMethod("getStatusCode"),
                        statusGetMessage = status.getMethod("getStatusMessage"),
                        paymentDataFromIntent = payData.getMethod("getFromIntent", Intent::class.java),
                        paymentDataToJson = payData.getMethod("toJson"),
                        onCompleteListenerClass = listener,
                        addOnCompleteListener = task.getMethod(
                            "addOnCompleteListener",
                            Activity::class.java,
                            listener,
                        ),
                        taskIsSuccessful = task.getMethod("isSuccessful"),
                        taskGetResult = task.getMethod("getResult"),
                        taskGetException = task.getMethod("getException"),
                    )
                } catch (_: Throwable) {
                    null
                }
                cached = resolved
                probed = true
                return resolved
            }
        }
    }

    companion object {
        /** `AutoResolveHelper.RESULT_ERROR`. */
        private const val RESULT_ERROR: Int = 1

        internal fun extractToken(paymentDataJson: String): String? {
            val root = JSONObject(paymentDataJson)
            val methodData = root.optJSONObject("paymentMethodData") ?: return null
            val tokenization = methodData.optJSONObject("tokenizationData") ?: return null
            val token = tokenization.optString("token", "")
            return token.takeIf { it.isNotEmpty() }
        }

        private fun describeError(t: Throwable, fallback: String): String {
            val cause = if (t is InvocationTargetException) t.targetException ?: t else t
            val msg = cause.message?.trim().orEmpty()
            return if (msg.isNotEmpty()) msg else "$fallback (${cause.javaClass.simpleName})"
        }
    }
}
