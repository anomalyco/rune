package dev.rune

import android.content.Context
import android.graphics.ImageFormat
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.media.ImageReader
import android.media.MediaPlayer
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URI
import java.net.URL
import java.util.Locale
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference

/**
 * AndroidX-free HLS playback engine backed by Android's framework [MediaPlayer] (`NuPlayer`) and
 * [ImageReader] (`YUV_420_888`) on one owned daemon [HandlerThread].
 *
 * Serializing [MediaPlayer] construction, control calls, listener callbacks, [ImageReader] frame
 * delivery, and teardown on a single `HandlerThread("rune-hls-player")` keeps all Binder IPC off
 * the UI thread while handling delayed `0x0` `onPrepared` dimensions, mid-stream ABR resolution
 * switches, live (`duration <= 0`) playlists, audio focus, background pause, and deterministic
 * cancellation.
 */
internal class RuneHlsEngine(
    private val appContext: Context?,
    private val sourceKind: Int,
    private val source: String,
    private val headers: Map<String, String>,
    private val videoEnabled: Boolean,
    initialRate: Float,
    initialMuted: Boolean,
    initialVolume: Float,
    initialPendingSeekUs: Long,
    initialPendingSeekExact: Boolean,
    private val onNotify: () -> Unit,
) {
    private val closed = AtomicBoolean(false)
    private val resourceLock = Any()
    private val focusLock = Any()
    private val latestFrameRef = AtomicReference<Array<Any>?>(null)

    @Volatile private var ready = false
    @Volatile private var ended = false
    @Volatile private var seeking = initialPendingSeekUs >= 0L
    @Volatile private var errorMessage: String? = null
    @Volatile private var durationUs: Long = 0L
    @Volatile private var positionUs: Long = initialPendingSeekUs.coerceAtLeast(0L)
    @Volatile private var videoWidth: Int = 0
    @Volatile private var videoHeight: Int = 0
    @Volatile private var rotationDegrees: Int = 0
    @Volatile private var fps: Float = 0f
    @Volatile private var hasAudioTrack: Boolean = !videoEnabled
    @Volatile private var colorStandard: Int = 1 // COLOR_STANDARD_BT709
    @Volatile private var colorRange: Int = 2 // COLOR_RANGE_LIMITED
    @Volatile private var colorTransfer: Int = 3 // COLOR_TRANSFER_SDR_VIDEO

    private var mediaPlayer: MediaPlayer? = null
    private var imageReader: ImageReader? = null

    private var prepared = false
    private var playbackStarted = false
    private var awaitingVideoSize = false
    private var observedWidth = 0
    private var observedHeight = 0
    private var targetRate: Float = sanitizeTargetRate(initialRate)
    private var appliedSpeed: Float = 1f
    private var muted: Boolean = initialMuted
    private var volume: Float = if (initialVolume.isFinite()) initialVolume.coerceIn(0f, 1f) else 0f
    private var duckFactor: Float = 1f
    private var pendingSeekUs: Long = initialPendingSeekUs
    private var pendingSeekExact: Boolean = initialPendingSeekExact
    private var seekInFlight = false
    private var positionTickScheduled = false

    private var audioManager: AudioManager? = null
    private var focusRequest: Any? = null
    private var hasAudioFocus = false
    @Volatile private var audioFocusState: Long = RuneMediaPlayer.FOCUS_ACTIVE
    private var resumeRateOnFocusGain: Float = 0f
    private var controlGen: Long = 0L

    private val handlerThread = HandlerThread("rune-hls-player").apply {
        isDaemon = true
        start()
    }
    private val handler = Handler(handlerThread.looper)

    private val focusListener = AudioManager.OnAudioFocusChangeListener { change ->
        if (closed.get()) return@OnAudioFocusChangeListener
        val observedGen = synchronized(focusLock) { controlGen }
        handler.post {
            if (closed.get()) return@post
            when (change) {
                AudioManager.AUDIOFOCUS_LOSS -> {
                    var stale = false
                    var shouldNotify = false
                    synchronized(focusLock) {
                        if (closed.get() || controlGen != observedGen) {
                            stale = true
                        } else {
                            val wasPlaying = targetRate > 0f && !ended
                            resumeRateOnFocusGain = 0f
                            if (wasPlaying || audioFocusState == RuneMediaPlayer.FOCUS_PAUSED_TRANSIENT) {
                                audioFocusState = RuneMediaPlayer.FOCUS_PAUSED_PERMANENT
                            }
                            shouldNotify = wasPlaying
                        }
                    }
                    if (stale) return@post
                    targetRate = 0f
                    currentMediaPlayer()?.let { pausePlayerOnHandler(it, abandonFocus = true) }
                        ?: abandonAudioFocus()
                    if (shouldNotify) {
                        notifySafe()
                    }
                }
                AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> {
                    var stale = false
                    var shouldNotify = false
                    synchronized(focusLock) {
                        if (closed.get() || controlGen != observedGen) {
                            stale = true
                        } else {
                            hasAudioFocus = false
                            if (targetRate > 0f && !ended) {
                                resumeRateOnFocusGain = targetRate
                                audioFocusState = RuneMediaPlayer.FOCUS_PAUSED_TRANSIENT
                                shouldNotify = true
                            }
                        }
                    }
                    if (stale) return@post
                    if (shouldNotify) {
                        targetRate = 0f
                        currentMediaPlayer()?.let { pausePlayerOnHandler(it, abandonFocus = false) }
                        notifySafe()
                    }
                }
                AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> {
                    duckFactor = 0.2f
                    currentMediaPlayer()?.let { applyVolumeOnHandler(it) }
                }
                AudioManager.AUDIOFOCUS_GAIN -> {
                    var resumeRate = 0f
                    synchronized(focusLock) {
                        if (!closed.get()) {
                            if (focusRequest != null) {
                                hasAudioFocus = true
                            }
                            if (controlGen == observedGen &&
                                audioFocusState == RuneMediaPlayer.FOCUS_PAUSED_TRANSIENT &&
                                resumeRateOnFocusGain > 0f &&
                                !ended
                            ) {
                                resumeRate = resumeRateOnFocusGain
                                resumeRateOnFocusGain = 0f
                                audioFocusState = RuneMediaPlayer.FOCUS_RESUMED
                            }
                        }
                    }
                    duckFactor = 1f
                    if (resumeRate > 0f) {
                        targetRate = resumeRate
                        currentMediaPlayer()?.let { applyPlaybackOnHandler(it) }
                        notifySafe()
                    } else {
                        currentMediaPlayer()?.let { applyVolumeOnHandler(it) }
                    }
                }
            }
        }
    }

    private val positionTickRunnable = Runnable {
        positionTickScheduled = false
        if (closed.get()) return@Runnable
        val mp = currentMediaPlayer() ?: return@Runnable
        if (!prepared || !ready) return@Runnable
        val playing = playbackStarted || (try { mp.isPlaying } catch (_: Throwable) { false })
        if (playing) {
            val posMs = try { mp.currentPosition.coerceAtLeast(0) } catch (_: Throwable) { -1 }
            if (posMs >= 0) {
                positionUs = posMs.toLong() * 1_000L
            }
            if (!videoEnabled) {
                notifySafe()
            }
            schedulePositionTickOnHandler()
        }
    }

    private val imageAvailableListener = ImageReader.OnImageAvailableListener { reader ->
        if (closed.get()) {
            try { reader.acquireLatestImage()?.close() } catch (_: Throwable) {}
            return@OnImageAvailableListener
        }
        val image = try {
            reader.acquireLatestImage()
        } catch (_: Throwable) {
            null
        } ?: return@OnImageAvailableListener
        try {
            val mp = currentMediaPlayer()
            val posMs = if (mp != null && prepared) {
                try { mp.currentPosition.coerceAtLeast(0) } catch (_: Throwable) { 0 }
            } else {
                0
            }
            val ptsUs = posMs.toLong() * 1_000L
            val packet = RuneMediaPlayer.extractYuvFramePacket(
                image = image,
                rotationDegrees = rotationDegrees,
                ptsUs = ptsUs,
                colorStandard = colorStandard,
                colorRange = colorRange,
                colorTransfer = colorTransfer,
            )
            latestFrameRef.set(packet)
            positionUs = ptsUs
            if (seeking && !seekInFlight) {
                seeking = false
            }
            notifySafe()
        } catch (_: Throwable) {
            // Ignore transient frame extraction errors during ABR surface reconfiguration.
        } finally {
            try { image.close() } catch (_: Throwable) {}
        }
    }

    fun start() {
        if (closed.get()) return
        handler.post { initializeOnHandler() }
    }

    fun getStatusLongs(): LongArray {
        var flags = 0L
        if (ready) flags = flags or RuneMediaPlayer.FLAG_READY
        if (ended) flags = flags or RuneMediaPlayer.FLAG_ENDED
        if (seeking) flags = flags or RuneMediaPlayer.FLAG_SEEKING
        if (hasAudioTrack) flags = flags or RuneMediaPlayer.FLAG_HAS_AUDIO
        if (errorMessage != null) flags = flags or RuneMediaPlayer.FLAG_HAS_ERROR
        flags = flags or (audioFocusState shl RuneMediaPlayer.FOCUS_SHIFT)
        return longArrayOf(
            flags,
            durationUs,
            positionUs,
            videoWidth.toLong(),
            videoHeight.toLong(),
            rotationDegrees.toLong(),
            fps.toRawBits().toLong() and 0xFFFF_FFFFL,
        )
    }

    fun getError(): String? = errorMessage

    fun setRate(rate: Float) {
        if (closed.get()) return
        val clean = sanitizeTargetRate(rate)
        synchronized(focusLock) {
            controlGen++
            resumeRateOnFocusGain = 0f
            audioFocusState = RuneMediaPlayer.FOCUS_ACTIVE
        }
        if (clean == 0f) {
            abandonAudioFocus()
        }
        handler.post {
            if (closed.get()) return@post
            targetRate = clean
            val mp = currentMediaPlayer()
            if (clean > 0f && ended) {
                ended = false
                if (mp != null && prepared && ready) {
                    executeSeekOnHandler(mp, 0L, true)
                    return@post
                }
                pendingSeekUs = 0L
                pendingSeekExact = true
                seeking = true
            }
            if (mp != null && prepared && ready) {
                applyPlaybackOnHandler(mp)
            }
        }
    }

    fun setVolume(value: Float) {
        if (closed.get()) return
        val clean = if (value.isFinite()) value.coerceIn(0f, 1f) else 0f
        handler.post {
            if (closed.get()) return@post
            volume = clean
            currentMediaPlayer()?.let { applyVolumeOnHandler(it) }
        }
    }

    fun setMuted(value: Boolean) {
        if (closed.get()) return
        handler.post {
            if (closed.get()) return@post
            muted = value
            currentMediaPlayer()?.let { applyVolumeOnHandler(it) }
        }
    }

    fun seekTo(targetUs: Long, exact: Boolean) {
        if (closed.get()) return
        val clamped = targetUs.coerceAtLeast(0L)
        seeking = true
        ended = false
        positionUs = clamped
        handler.post {
            if (closed.get()) return@post
            pendingSeekUs = clamped
            pendingSeekExact = exact
            ended = false
            val mp = currentMediaPlayer()
            if (mp != null && prepared && ready) {
                executeSeekOnHandler(mp, clamped, exact)
            }
        }
    }

    fun restart(rate: Float) {
        if (closed.get()) return
        val clean = if (rate.isFinite() && rate > 0f) rate.coerceIn(0.01f, 64f) else 1f
        synchronized(focusLock) {
            controlGen++
            resumeRateOnFocusGain = 0f
            audioFocusState = RuneMediaPlayer.FOCUS_ACTIVE
        }
        ended = false
        seeking = true
        positionUs = 0L
        handler.post {
            if (closed.get()) return@post
            targetRate = clean
            ended = false
            pendingSeekUs = 0L
            pendingSeekExact = true
            val mp = currentMediaPlayer()
            if (mp != null && prepared && ready) {
                executeSeekOnHandler(mp, 0L, true)
            }
        }
    }

    fun pauseForBackground() {
        if (closed.get()) return
        synchronized(focusLock) {
            controlGen++
            resumeRateOnFocusGain = 0f
            audioFocusState = RuneMediaPlayer.FOCUS_ACTIVE
        }
        abandonAudioFocus()
        handler.post {
            if (closed.get()) return@post
            targetRate = 0f
            val mp = currentMediaPlayer()
            if (mp != null && prepared) {
                pausePlayerOnHandler(mp, abandonFocus = true)
            } else {
                playbackStarted = false
                abandonAudioFocus()
            }
        }
    }

    fun takeFrame(): Array<Any>? = latestFrameRef.getAndSet(null)

    fun close() {
        if (!closed.compareAndSet(false, true)) {
            return
        }
        latestFrameRef.set(null)
        if (Thread.currentThread() === handlerThread) {
            handler.removeCallbacksAndMessages(null)
            releaseResourcesOnWorker()
            handlerThread.quitSafely()
            return
        }
        val posted = try {
            handler.removeCallbacksAndMessages(null)
            handler.post {
                releaseResourcesOnWorker()
                handlerThread.quitSafely()
            }
        } catch (_: Throwable) {
            false
        }
        if (!posted) {
            handlerThread.quitSafely()
            return
        }
        try {
            handlerThread.join(1500L)
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        }
        // Never invoke MediaPlayer/ImageReader Binder teardown on the caller/UI thread;
        // closed + queued worker cleanup guarantees teardown completes on handlerThread.
    }

    private fun currentMediaPlayer(): MediaPlayer? = synchronized(resourceLock) { mediaPlayer }

    private fun initializeOnHandler() {
        if (closed.get()) return
        try {
            val mp = MediaPlayer()
            val published = synchronized(resourceLock) {
                if (closed.get()) {
                    false
                } else {
                    mediaPlayer = mp
                    true
                }
            }
            if (!published) {
                releaseHandlesOnWorker(mp, null)
                return
            }
            mp.setAudioAttributes(buildAudioAttributes())
            mp.setOnPreparedListener { player -> onPreparedOnHandler(player) }
            mp.setOnVideoSizeChangedListener { player, w, h ->
                onVideoSizeChangedOnHandler(player, w, h)
            }
            mp.setOnSeekCompleteListener { player -> onSeekCompleteOnHandler(player) }
            mp.setOnCompletionListener { player -> onCompletionOnHandler(player) }
            mp.setOnErrorListener { _, what, extra ->
                failOnHandler("Android MediaPlayer HLS error ($what, $extra)")
                true
            }
            configureDataSource(mp, appContext, sourceKind, source, headers)
            if (closed.get()) {
                releaseResourcesOnWorker()
                return
            }
            mp.prepareAsync()
            if (closed.get()) {
                releaseResourcesOnWorker()
            }
        } catch (t: Throwable) {
            releaseResourcesOnWorker()
            failOnHandler(t.message?.takeIf { it.isNotBlank() } ?: t.javaClass.simpleName)
        }
    }

    private fun onPreparedOnHandler(mp: MediaPlayer) {
        if (closed.get() || currentMediaPlayer() !== mp) return
        prepared = true
        val durMs = try { mp.duration } catch (_: Throwable) { -1 }
        durationUs = if (durMs <= 0) 0L else durMs.toLong() * 1_000L
        hasAudioTrack = detectHasAudio(mp, videoEnabled)
        applyVolumeOnHandler(mp)

        if (!videoEnabled) {
            ready = true
            applyPendingSeekAndPlaybackOnHandler(mp)
            notifySafe()
            return
        }

        val mpW = try { mp.videoWidth } catch (_: Throwable) { 0 }
        val mpH = try { mp.videoHeight } catch (_: Throwable) { 0 }
        val w = if (mpW > 0) mpW else observedWidth
        val h = if (mpH > 0) mpH else observedHeight
        if (w <= 0 || h <= 0) {
            if (hasExplicitNoVideoTrack(mp)) {
                failOnHandler("no playable video track found")
                return
            }
            // Defer readiness until OnVideoSizeChangedListener delivers non-zero dimensions.
            awaitingVideoSize = true
            return
        }

        try {
            if (!configureImageReaderOnHandler(mp, w, h)) return
        } catch (t: Throwable) {
            failOnHandler(t.message?.takeIf { it.isNotBlank() } ?: t.javaClass.simpleName)
            return
        }
        awaitingVideoSize = false
        ready = true
        applyPendingSeekAndPlaybackOnHandler(mp)
        notifySafe()
    }

    private fun onVideoSizeChangedOnHandler(mp: MediaPlayer, width: Int, height: Int) {
        if (closed.get() || currentMediaPlayer() !== mp || !videoEnabled) return
        if (width <= 0 || height <= 0) return
        observedWidth = width
        observedHeight = height
        if (!prepared) return
        val hasReader = synchronized(resourceLock) { imageReader != null }
        if (width == videoWidth && height == videoHeight && hasReader) return

        try {
            if (!configureImageReaderOnHandler(mp, width, height)) return
        } catch (t: Throwable) {
            failOnHandler(t.message?.takeIf { it.isNotBlank() } ?: t.javaClass.simpleName)
            return
        }
        if (awaitingVideoSize || !ready) {
            awaitingVideoSize = false
            ready = true
            applyPendingSeekAndPlaybackOnHandler(mp)
        }
        notifySafe()
    }

    private fun configureImageReaderOnHandler(mp: MediaPlayer, width: Int, height: Int): Boolean {
        if (closed.get()) return false
        RuneMediaPlayer.validateDimensions(width, height)
        val previous = synchronized(resourceLock) {
            val prev = imageReader
            imageReader = null
            prev
        }
        if (previous != null) {
            // Detach MediaPlayer surface & listener BEFORE closing the previous ImageReader.
            try { mp.setSurface(null) } catch (_: Throwable) {}
            try { previous.setOnImageAvailableListener(null, null) } catch (_: Throwable) {}
            try { previous.close() } catch (_: Throwable) {}
        }
        if (closed.get()) return false
        val next = ImageReader.newInstance(width, height, ImageFormat.YUV_420_888, 3)
        val published = synchronized(resourceLock) {
            if (closed.get() || mediaPlayer !== mp) {
                false
            } else {
                imageReader = next
                true
            }
        }
        if (!published) {
            try { next.setOnImageAvailableListener(null, null) } catch (_: Throwable) {}
            try { next.close() } catch (_: Throwable) {}
            return false
        }
        next.setOnImageAvailableListener(imageAvailableListener, handler)
        videoWidth = width
        videoHeight = height
        mp.setSurface(next.surface)
        return true
    }

    private fun applyPendingSeekAndPlaybackOnHandler(mp: MediaPlayer) {
        if (pendingSeekUs >= 0L) {
            executeSeekOnHandler(mp, pendingSeekUs, pendingSeekExact)
        } else {
            applyPlaybackOnHandler(mp)
        }
    }

    private fun executeSeekOnHandler(mp: MediaPlayer, targetUs: Long, exact: Boolean) {
        pendingSeekUs = -1L
        seekInFlight = true
        seeking = true
        positionUs = targetUs
        val targetMs = targetUs / 1_000L
        try {
            if (Build.VERSION.SDK_INT >= 26) {
                val mode = if (exact) MediaPlayer.SEEK_CLOSEST else MediaPlayer.SEEK_PREVIOUS_SYNC
                mp.seekTo(targetMs, mode)
            } else {
                mp.seekTo(targetMs.coerceIn(0L, Int.MAX_VALUE.toLong()).toInt())
            }
        } catch (_: Throwable) {
            seekInFlight = false
            seeking = false
            applyPlaybackOnHandler(mp)
            notifySafe()
        }
    }

    private fun onSeekCompleteOnHandler(mp: MediaPlayer) {
        if (closed.get() || currentMediaPlayer() !== mp) return
        seekInFlight = false
        seeking = false
        val posMs = try { mp.currentPosition.coerceAtLeast(0) } catch (_: Throwable) { -1 }
        if (posMs >= 0) {
            positionUs = posMs.toLong() * 1_000L
        }
        applyPlaybackOnHandler(mp)
        notifySafe()
    }

    private fun onCompletionOnHandler(mp: MediaPlayer) {
        if (closed.get() || currentMediaPlayer() !== mp) return
        playbackStarted = false
        synchronized(focusLock) {
            resumeRateOnFocusGain = 0f
            audioFocusState = RuneMediaPlayer.FOCUS_ACTIVE
        }
        abandonAudioFocus()
        if (durationUs > 0L) {
            positionUs = durationUs
        }
        seekInFlight = false
        seeking = false
        ended = true
        notifySafe()
    }

    private fun pausePlayerOnHandler(mp: MediaPlayer, abandonFocus: Boolean = true) {
        val shouldPause = playbackStarted || (try { mp.isPlaying } catch (_: Throwable) { false })
        if (shouldPause) {
            try { mp.pause() } catch (_: Throwable) {}
        }
        playbackStarted = false
        if (abandonFocus) {
            abandonAudioFocus()
        }
    }

    private fun applyPlaybackOnHandler(mp: MediaPlayer) {
        if (closed.get() || !prepared || !ready) return
        applyVolumeOnHandler(mp)
        val desiredRate = targetRate
        val shouldPlay = desiredRate > 0f && !ended
        if (shouldPlay) {
            val observedGen = synchronized(focusLock) { controlGen }
            when (requestAudioFocusIfNeeded()) {
                AudioFocusOutcome.GRANTED -> {}
                AudioFocusOutcome.ABORTED -> return
                AudioFocusOutcome.REFUSED -> {
                    var shouldPause = false
                    synchronized(focusLock) {
                        if (!closed.get() && controlGen == observedGen && !muted && targetRate > 0f && !ended) {
                            resumeRateOnFocusGain = 0f
                            audioFocusState = RuneMediaPlayer.FOCUS_PAUSED_PERMANENT
                            shouldPause = true
                        }
                    }
                    if (shouldPause) {
                        targetRate = 0f
                        pausePlayerOnHandler(mp, abandonFocus = false)
                        notifySafe()
                    }
                    return
                }
            }
            val wasPlaying = playbackStarted || (try { mp.isPlaying } catch (_: Throwable) { false })
            if (!wasPlaying) {
                try {
                    mp.start()
                    playbackStarted = true
                } catch (t: Throwable) {
                    playbackStarted = false
                    failOnHandler(t.message?.takeIf { it.isNotBlank() } ?: "HLS start failed")
                    return
                }
            }
            // Apply PlaybackParams strictly while playing with positive rate (never 0f / paused).
            val isPlaying = playbackStarted || (try { mp.isPlaying } catch (_: Throwable) { false })
            if (Build.VERSION.SDK_INT >= 23 && isPlaying && targetRate > 0f && !ended && appliedSpeed != desiredRate) {
                val clamped = desiredRate.coerceIn(0.25f, 4.0f)
                try {
                    val params = mp.playbackParams
                    params.speed = clamped
                    mp.playbackParams = params
                    appliedSpeed = desiredRate
                } catch (_: Throwable) {
                    appliedSpeed = desiredRate
                }
            }
            schedulePositionTickOnHandler()
        } else {
            val keepFocus = synchronized(focusLock) {
                audioFocusState == RuneMediaPlayer.FOCUS_PAUSED_TRANSIENT
            }
            pausePlayerOnHandler(mp, abandonFocus = !keepFocus)
        }
    }

    private fun applyVolumeOnHandler(mp: MediaPlayer) {
        val gain = if (muted) 0f else (volume * duckFactor).coerceIn(0f, 1f)
        try {
            mp.setVolume(gain, gain)
        } catch (_: Throwable) {
            // Ignore transient state errors during teardown.
        }
    }

    private fun schedulePositionTickOnHandler() {
        if (closed.get() || positionTickScheduled) return
        positionTickScheduled = true
        handler.postDelayed(positionTickRunnable, 100L)
    }

    private fun failOnHandler(message: String) {
        if (closed.get()) return
        if (errorMessage == null) {
            errorMessage = message
        }
        seeking = false
        seekInFlight = false
        releaseResourcesOnWorker()
        notifySafe()
    }

    private fun notifySafe() {
        if (!closed.get()) {
            onNotify()
        }
    }

    private fun requestAudioFocusIfNeeded(): AudioFocusOutcome {
        if (closed.get()) return AudioFocusOutcome.ABORTED
        if (!hasAudioTrack || muted) return AudioFocusOutcome.GRANTED
        val ctx = appContext ?: return AudioFocusOutcome.GRANTED
        var staleReq: Any? = null
        val am = synchronized(focusLock) {
            if (closed.get()) return AudioFocusOutcome.ABORTED
            if (hasAudioFocus) return AudioFocusOutcome.GRANTED
            staleReq = focusRequest
            focusRequest = null
            audioManager ?: (ctx.getSystemService(Context.AUDIO_SERVICE) as? AudioManager)?.also {
                audioManager = it
            }
        } ?: return AudioFocusOutcome.GRANTED
        if (Build.VERSION.SDK_INT >= 26) {
            (staleReq as? AudioFocusRequest)?.let { old ->
                try { am.abandonAudioFocusRequest(old) } catch (_: Throwable) {}
            }
        }
        var req: Any? = null
        val result = try {
            if (Build.VERSION.SDK_INT >= 26) {
                val built = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                    .setAudioAttributes(buildAudioAttributes())
                    .setWillPauseWhenDucked(false)
                    .setOnAudioFocusChangeListener(focusListener)
                    .build()
                req = built
                am.requestAudioFocus(built)
            } else {
                @Suppress("DEPRECATION")
                am.requestAudioFocus(focusListener, AudioManager.STREAM_MUSIC, AudioManager.AUDIOFOCUS_GAIN)
            }
        } catch (_: Throwable) {
            AudioManager.AUDIOFOCUS_REQUEST_FAILED
        }
        val outcome = classifyAudioFocusResult(result, AudioManager.AUDIOFOCUS_REQUEST_GRANTED)
        if (outcome == AudioFocusOutcome.GRANTED) {
            val keep = synchronized(focusLock) {
                if (closed.get()) {
                    false
                } else {
                    focusRequest = req
                    hasAudioFocus = true
                    true
                }
            }
            if (!keep) {
                try {
                    if (Build.VERSION.SDK_INT >= 26) {
                        (req as? AudioFocusRequest)?.let { am.abandonAudioFocusRequest(it) }
                    } else {
                        @Suppress("DEPRECATION")
                        am.abandonAudioFocus(focusListener)
                    }
                } catch (_: Throwable) {}
                return AudioFocusOutcome.ABORTED
            }
            return AudioFocusOutcome.GRANTED
        }
        if (Build.VERSION.SDK_INT >= 26 && result == AudioManager.AUDIOFOCUS_REQUEST_DELAYED) {
            try {
                (req as? AudioFocusRequest)?.let { am.abandonAudioFocusRequest(it) }
            } catch (_: Throwable) {}
        }
        return AudioFocusOutcome.REFUSED
    }

    private fun abandonAudioFocus() {
        val am: AudioManager?
        val req: Any?
        val hadFocus: Boolean
        synchronized(focusLock) {
            am = audioManager
            req = focusRequest
            hadFocus = hasAudioFocus
            hasAudioFocus = false
            focusRequest = null
        }
        if (am != null) {
            try {
                if (Build.VERSION.SDK_INT >= 26) {
                    (req as? AudioFocusRequest)?.let { am.abandonAudioFocusRequest(it) }
                } else if (hadFocus) {
                    @Suppress("DEPRECATION")
                    am.abandonAudioFocus(focusListener)
                }
            } catch (_: Throwable) {}
        }
    }

    private fun releaseResourcesOnWorker() {
        val mp: MediaPlayer?
        val reader: ImageReader?
        synchronized(resourceLock) {
            mp = mediaPlayer
            mediaPlayer = null
            reader = imageReader
            imageReader = null
        }
        playbackStarted = false
        releaseHandlesOnWorker(mp, reader)
        abandonAudioFocus()
    }

    data class SniffResult(
        val resolvedUrl: String,
        val headers: Map<String, String>,
    )

    companion object {
        private const val SNIFF_CONNECT_TIMEOUT_MS = 4_000
        private const val SNIFF_READ_TIMEOUT_MS = 4_000
        private const val SNIFF_MAX_BYTES = 512
        private const val MAX_REDIRECT_HOPS = 5
        private const val PROBE_TIMEOUT_MS = 15_000L

        fun isLikelyHlsUrl(source: String): Boolean {
            if (hasCrlfOrNul(source)) return false
            val trimmed = source.trim()
            if (trimmed.isEmpty() || hasControlChars(trimmed)) return false
            val withoutFrag = trimmed.substringBefore('#')
            val withoutQuery = withoutFrag.substringBefore('?')
            val schemeSep = withoutQuery.indexOf("://")
            val path = if (schemeSep >= 0) {
                val scheme = withoutQuery.substring(0, schemeSep).lowercase(Locale.ROOT)
                val rest = withoutQuery.substring(schemeSep + 3)
                when (scheme) {
                    "http", "https" -> {
                        val slash = rest.indexOf('/')
                        if (slash < 0) return false
                        rest.substring(slash + 1)
                    }
                    "file", "content" -> rest
                    else -> return false
                }
            } else {
                withoutQuery
            }
            val lastSlash = maxOf(path.lastIndexOf('/'), path.lastIndexOf('\\'))
            val segment = path.substring(lastSlash + 1).substringBefore(';')
            return segment.length > 5 && segment.endsWith(".m3u8", ignoreCase = true)
        }

        fun isHttpUrl(source: String): Boolean {
            if (hasCrlfOrNul(source)) return false
            val trimmed = source.trim()
            if (trimmed.isEmpty() || hasControlChars(trimmed)) return false
            val schemeSep = trimmed.indexOf("://")
            if (schemeSep <= 0) return false
            val scheme = trimmed.substring(0, schemeSep)
            return scheme.equals("http", ignoreCase = true) ||
                scheme.equals("https", ignoreCase = true)
        }

        fun sniffHlsHttp(source: String, headers: Map<String, String>): SniffResult? {
            if (!isHttpUrl(source)) return null
            var currentUrl = source.trim()
            var activeHeaders: Map<String, String> = headers
            var hops = 0
            while (true) {
                if (Thread.currentThread().isInterrupted) return null
                var conn: HttpURLConnection? = null
                try {
                    val parsed = URI(currentUrl)
                    val curScheme = parsed.scheme?.lowercase(Locale.ROOT) ?: return null
                    if (curScheme != "http" && curScheme != "https") return null
                    val opened = URL(currentUrl).openConnection() as? HttpURLConnection ?: return null
                    conn = opened
                    opened.instanceFollowRedirects = false
                    opened.connectTimeout = SNIFF_CONNECT_TIMEOUT_MS
                    opened.readTimeout = SNIFF_READ_TIMEOUT_MS
                    opened.requestMethod = "GET"
                    for ((k, v) in activeHeaders) {
                        if (!k.equals("Range", ignoreCase = true)) {
                            opened.setRequestProperty(k, v)
                        }
                    }
                    opened.setRequestProperty("Range", "bytes=0-511")

                    val status = opened.responseCode
                    if (status in 300..399 && status != 304) {
                        val rawLocation = opened.getHeaderField("Location") ?: return null
                        if (hops >= MAX_REDIRECT_HOPS || hasCrlfOrNul(rawLocation)) {
                            return null
                        }
                        val location = rawLocation.trim()
                        if (location.isEmpty() || hasControlChars(location)) {
                            return null
                        }
                        val nextUri = parsed.resolve(location)
                        val nextScheme = nextUri.scheme?.lowercase(Locale.ROOT) ?: return null
                        val nextHost = nextUri.host?.lowercase(Locale.ROOT) ?: return null
                        if ((nextScheme != "http" && nextScheme != "https") || nextHost.isEmpty()) {
                            return null
                        }
                        if (curScheme == "https" && nextScheme == "http") {
                            return null
                        }
                        val curHost = parsed.host?.lowercase(Locale.ROOT) ?: return null
                        val crossOrigin = curScheme != nextScheme ||
                            curHost != nextHost ||
                            effectivePort(parsed, curScheme) != effectivePort(nextUri, nextScheme)
                        if (crossOrigin) {
                            activeHeaders = stripSensitiveHeaders(activeHeaders)
                        }
                        currentUrl = nextUri.toASCIIString()
                        hops++
                        continue
                    }

                    if (status !in 200..299) return null
                    val prefix = readBoundedPrefix(opened)
                    if (!looksLikeHlsManifest(opened.contentType, prefix)) return null
                    return SniffResult(resolvedUrl = currentUrl, headers = activeHeaders)
                } catch (_: Throwable) {
                    return null
                } finally {
                    try { conn?.disconnect() } catch (_: Throwable) {}
                }
            }
        }

        fun probeMetadata(
            appContext: Context?,
            sourceKind: Int,
            source: String,
            headers: Map<String, String>,
            videoEnabled: Boolean,
        ): LongArray {
            val thread = HandlerThread("rune-hls-probe").apply {
                isDaemon = true
                start()
            }
            val handler = Handler(thread.looper)
            val latch = CountDownLatch(1)
            val closed = AtomicBoolean(false)
            val stateLock = Any()
            var activeMp: MediaPlayer? = null
            val resultRef = AtomicReference<LongArray?>(null)
            val errorRef = AtomicReference<String?>(null)

            fun releaseOnWorker() {
                val mp = synchronized(stateLock) {
                    val current = activeMp
                    activeMp = null
                    current
                }
                releaseHandlesOnWorker(mp, null)
            }

            handler.post {
                if (closed.get()) return@post
                var prepared = false
                var durationUs = 0L
                var hasAudio = !videoEnabled
                var seenW = 0
                var seenH = 0

                fun finish(w: Int, h: Int) {
                    var flags = RuneMediaPlayer.FLAG_READY
                    if (hasAudio) flags = flags or RuneMediaPlayer.FLAG_HAS_AUDIO
                    resultRef.compareAndSet(
                        null,
                        longArrayOf(flags, durationUs, 0L, w.toLong(), h.toLong(), 0L, 0L),
                    )
                    latch.countDown()
                }

                try {
                    val mp = MediaPlayer()
                    val published = synchronized(stateLock) {
                        if (closed.get()) {
                            false
                        } else {
                            activeMp = mp
                            true
                        }
                    }
                    if (!published) {
                        releaseHandlesOnWorker(mp, null)
                        return@post
                    }
                    mp.setAudioAttributes(buildAudioAttributes())
                    mp.setVolume(0f, 0f)
                    mp.setOnPreparedListener { player ->
                        if (closed.get()) return@setOnPreparedListener
                        prepared = true
                        val durMs = try { player.duration } catch (_: Throwable) { -1 }
                        durationUs = if (durMs <= 0) 0L else durMs.toLong() * 1_000L
                        hasAudio = detectHasAudio(player, videoEnabled)
                        if (!videoEnabled) {
                            finish(0, 0)
                            return@setOnPreparedListener
                        }
                        val w = maxOf(try { player.videoWidth } catch (_: Throwable) { 0 }, seenW)
                        val h = maxOf(try { player.videoHeight } catch (_: Throwable) { 0 }, seenH)
                        if (w > 0 && h > 0) {
                            finish(w, h)
                        } else if (hasExplicitNoVideoTrack(player)) {
                            finish(0, 0)
                        } else {
                            // Allow brief time for delayed OnVideoSizeChanged before falling back for audio-only HLS.
                            handler.postDelayed({
                                if (resultRef.get() == null && errorRef.get() == null && !closed.get()) {
                                    if (seenW > 0 && seenH > 0) {
                                        finish(seenW, seenH)
                                    } else if (hasAudio) {
                                        finish(0, 0)
                                    }
                                }
                            }, 5_000L)
                        }
                    }
                    mp.setOnVideoSizeChangedListener { _, w, h ->
                        if (closed.get()) return@setOnVideoSizeChangedListener
                        if (w > 0 && h > 0) {
                            seenW = w
                            seenH = h
                            if (prepared && videoEnabled) {
                                finish(w, h)
                            }
                        }
                    }
                    mp.setOnErrorListener { _, what, extra ->
                        errorRef.compareAndSet(null, "Android MediaPlayer HLS probe error ($what, $extra)")
                        latch.countDown()
                        true
                    }
                    configureDataSource(mp, appContext, sourceKind, source, headers)
                    if (closed.get()) {
                        releaseOnWorker()
                        return@post
                    }
                    mp.prepareAsync()
                    if (closed.get()) {
                        releaseOnWorker()
                    }
                } catch (t: Throwable) {
                    errorRef.compareAndSet(null, t.message?.takeIf { it.isNotBlank() } ?: t.javaClass.simpleName)
                    releaseOnWorker()
                    latch.countDown()
                }
            }

            try {
                val done = latch.await(PROBE_TIMEOUT_MS, TimeUnit.MILLISECONDS)
                errorRef.get()?.let { throw IOException(it) }
                if (!done) {
                    throw IOException("timed out probing HLS metadata")
                }
                val result = resultRef.get() ?: throw IOException("HLS metadata probe returned no result")
                val w = result[3].toInt()
                val h = result[4].toInt()
                if (w > 0 || h > 0) {
                    RuneMediaPlayer.validateDimensions(w, h)
                }
                return result
            } finally {
                closed.set(true)
                latch.countDown()
                val posted = try {
                    handler.removeCallbacksAndMessages(null)
                    handler.post {
                        releaseOnWorker()
                        thread.quitSafely()
                    }
                } catch (_: Throwable) {
                    false
                }
                if (!posted) {
                    thread.quitSafely()
                } else {
                    try {
                        thread.join(1500L)
                    } catch (_: InterruptedException) {
                        Thread.currentThread().interrupt()
                    }
                }
            }
        }

        fun decodeStill(
            appContext: Context?,
            sourceKind: Int,
            source: String,
            headers: Map<String, String>,
            atUs: Long,
        ): Array<Any>? {
            val targetUs = atUs.coerceAtLeast(0L)
            val thread = HandlerThread("rune-hls-still").apply {
                isDaemon = true
                start()
            }
            val handler = Handler(thread.looper)
            val latch = CountDownLatch(1)
            val closed = AtomicBoolean(false)
            val seekReady = AtomicBoolean(targetUs == 0L)
            val stateLock = Any()
            var activeMp: MediaPlayer? = null
            var activeReader: ImageReader? = null
            val packetRef = AtomicReference<Array<Any>?>(null)
            val errorRef = AtomicReference<String?>(null)

            fun releaseOnWorker() {
                val mp: MediaPlayer?
                val reader: ImageReader?
                synchronized(stateLock) {
                    mp = activeMp
                    activeMp = null
                    reader = activeReader
                    activeReader = null
                }
                releaseHandlesOnWorker(mp, reader)
            }

            handler.post {
                if (closed.get()) return@post
                var prepared = false
                var captureStarted = false
                var seenW = 0
                var seenH = 0

                fun beginCapture(player: MediaPlayer, w: Int, h: Int) {
                    if (captureStarted || closed.get()) return
                    captureStarted = true
                    try {
                        RuneMediaPlayer.validateDimensions(w, h)
                        val reader = ImageReader.newInstance(w, h, ImageFormat.YUV_420_888, 2)
                        val published = synchronized(stateLock) {
                            if (closed.get() || activeMp !== player) {
                                false
                            } else {
                                activeReader = reader
                                true
                            }
                        }
                        if (!published) {
                            try { reader.setOnImageAvailableListener(null, null) } catch (_: Throwable) {}
                            try { reader.close() } catch (_: Throwable) {}
                            return
                        }
                        reader.setOnImageAvailableListener({ r ->
                            val img = try { r.acquireLatestImage() } catch (_: Throwable) { null }
                                ?: return@setOnImageAvailableListener
                            try {
                                if (closed.get() || !seekReady.get()) {
                                    return@setOnImageAvailableListener
                                }
                                val posMs = try { player.currentPosition.coerceAtLeast(0) } catch (_: Throwable) { -1 }
                                val ptsUs = if (posMs >= 0) posMs.toLong() * 1_000L else targetUs
                                val pkt = RuneMediaPlayer.extractYuvFramePacket(
                                    image = img,
                                    rotationDegrees = 0,
                                    ptsUs = ptsUs,
                                    colorStandard = 1,
                                    colorRange = 2,
                                    colorTransfer = 3,
                                )
                                if (packetRef.compareAndSet(null, pkt)) {
                                    latch.countDown()
                                }
                            } catch (t: Throwable) {
                                errorRef.compareAndSet(null, t.message?.takeIf { it.isNotBlank() } ?: t.javaClass.simpleName)
                                latch.countDown()
                            } finally {
                                try { img.close() } catch (_: Throwable) {}
                            }
                        }, handler)
                        player.setSurface(reader.surface)
                        if (targetUs > 0L) {
                            val targetMs = targetUs / 1_000L
                            player.setOnSeekCompleteListener { p ->
                                if (closed.get()) return@setOnSeekCompleteListener
                                seekReady.set(true)
                                try {
                                    p.start()
                                } catch (t: Throwable) {
                                    errorRef.compareAndSet(
                                        null,
                                        t.message?.takeIf { it.isNotBlank() } ?: t.javaClass.simpleName,
                                    )
                                    latch.countDown()
                                }
                            }
                            try {
                                if (Build.VERSION.SDK_INT >= 26) {
                                    player.seekTo(targetMs, MediaPlayer.SEEK_CLOSEST)
                                } else {
                                    player.seekTo(targetMs.coerceIn(0L, Int.MAX_VALUE.toLong()).toInt())
                                }
                            } catch (_: Throwable) {
                                try {
                                    if (Build.VERSION.SDK_INT >= 26) {
                                        player.seekTo(targetMs, MediaPlayer.SEEK_PREVIOUS_SYNC)
                                    } else {
                                        player.seekTo(targetMs.coerceIn(0L, Int.MAX_VALUE.toLong()).toInt())
                                    }
                                } catch (seekErr: Throwable) {
                                    errorRef.compareAndSet(
                                        null,
                                        seekErr.message?.takeIf { it.isNotBlank() }
                                            ?: "failed to seek HLS stream for still frame",
                                    )
                                    latch.countDown()
                                    return
                                }
                            }
                        } else {
                            seekReady.set(true)
                            player.start()
                        }
                    } catch (t: Throwable) {
                        errorRef.compareAndSet(null, t.message?.takeIf { it.isNotBlank() } ?: t.javaClass.simpleName)
                        latch.countDown()
                    }
                }

                try {
                    val mp = MediaPlayer()
                    val published = synchronized(stateLock) {
                        if (closed.get()) {
                            false
                        } else {
                            activeMp = mp
                            true
                        }
                    }
                    if (!published) {
                        releaseHandlesOnWorker(mp, null)
                        return@post
                    }
                    mp.setAudioAttributes(buildAudioAttributes())
                    mp.setVolume(0f, 0f)
                    mp.setOnPreparedListener { player ->
                        if (closed.get()) return@setOnPreparedListener
                        prepared = true
                        val w = maxOf(try { player.videoWidth } catch (_: Throwable) { 0 }, seenW)
                        val h = maxOf(try { player.videoHeight } catch (_: Throwable) { 0 }, seenH)
                        if (w > 0 && h > 0) {
                            beginCapture(player, w, h)
                        }
                    }
                    mp.setOnVideoSizeChangedListener { player, w, h ->
                        if (closed.get()) return@setOnVideoSizeChangedListener
                        if (w > 0 && h > 0) {
                            seenW = w
                            seenH = h
                            if (prepared) {
                                beginCapture(player, w, h)
                            }
                        }
                    }
                    mp.setOnErrorListener { _, what, extra ->
                        errorRef.compareAndSet(null, "Android MediaPlayer HLS decode error ($what, $extra)")
                        latch.countDown()
                        true
                    }
                    configureDataSource(mp, appContext, sourceKind, source, headers)
                    if (closed.get()) {
                        releaseOnWorker()
                        return@post
                    }
                    mp.prepareAsync()
                    if (closed.get()) {
                        releaseOnWorker()
                    }
                } catch (t: Throwable) {
                    errorRef.compareAndSet(null, t.message?.takeIf { it.isNotBlank() } ?: t.javaClass.simpleName)
                    releaseOnWorker()
                    latch.countDown()
                }
            }

            try {
                latch.await(PROBE_TIMEOUT_MS, TimeUnit.MILLISECONDS)
                errorRef.get()?.let { throw IOException(it) }
                return packetRef.get()
            } finally {
                closed.set(true)
                latch.countDown()
                val posted = try {
                    handler.removeCallbacksAndMessages(null)
                    handler.post {
                        releaseOnWorker()
                        thread.quitSafely()
                    }
                } catch (_: Throwable) {
                    false
                }
                if (!posted) {
                    thread.quitSafely()
                } else {
                    try {
                        thread.join(1500L)
                    } catch (_: InterruptedException) {
                        Thread.currentThread().interrupt()
                    }
                }
            }
        }

        private fun releaseHandlesOnWorker(mp: MediaPlayer?, reader: ImageReader?) {
            if (mp != null) {
                try { mp.setOnPreparedListener(null) } catch (_: Throwable) {}
                try { mp.setOnVideoSizeChangedListener(null) } catch (_: Throwable) {}
                try { mp.setOnSeekCompleteListener(null) } catch (_: Throwable) {}
                try { mp.setOnCompletionListener(null) } catch (_: Throwable) {}
                try { mp.setOnErrorListener(null) } catch (_: Throwable) {}
                try { mp.setSurface(null) } catch (_: Throwable) {}
            }
            if (reader != null) {
                try { reader.setOnImageAvailableListener(null, null) } catch (_: Throwable) {}
            }
            if (mp != null) {
                try { if (mp.isPlaying) mp.stop() } catch (_: Throwable) {}
                try { mp.reset() } catch (_: Throwable) {}
                try { mp.release() } catch (_: Throwable) {}
            }
            if (reader != null) {
                try { reader.close() } catch (_: Throwable) {}
            }
        }

        private fun configureDataSource(
            mp: MediaPlayer,
            appContext: Context?,
            sourceKind: Int,
            source: String,
            headers: Map<String, String>,
        ) {
            when (sourceKind) {
                RuneMediaPlayer.SOURCE_FILE_PATH -> {
                    val file = File(source)
                    if (!file.isFile) {
                        throw IOException("no such file: $source")
                    }
                    mp.setDataSource(file.absolutePath)
                }
                RuneMediaPlayer.SOURCE_URI -> {
                    val uri = Uri.parse(source)
                    when (uri.scheme?.lowercase(Locale.ROOT)) {
                        "http", "https" -> {
                            if (appContext != null) {
                                mp.setDataSource(appContext, uri, headers)
                            } else if (headers.isEmpty()) {
                                mp.setDataSource(source)
                            } else {
                                throw IOException("Android Context is unavailable for HTTP HLS headers")
                            }
                        }
                        "file" -> {
                            val host = uri.host
                            if (!host.isNullOrEmpty() && !host.equals("localhost", ignoreCase = true)) {
                                throw IOException("unsupported remote file:// host")
                            }
                            val path = uri.path ?: throw IOException("file:// URI has no path")
                            val file = File(path)
                            if (!file.isFile) {
                                throw IOException("no such file: $path")
                            }
                            mp.setDataSource(file.absolutePath)
                        }
                        "content" -> {
                            val ctx = appContext
                                ?: throw IOException("Android Context is unavailable for content:// URI")
                            mp.setDataSource(ctx, uri)
                        }
                        else -> throw IOException("unsupported HLS URI scheme")
                    }
                }
                else -> throw IOException("unsupported HLS source kind: $sourceKind")
            }
        }

        private fun buildAudioAttributes(): AudioAttributes =
            AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_MEDIA)
                .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
                .build()

        private fun detectHasAudio(mp: MediaPlayer, videoEnabled: Boolean): Boolean {
            if (!videoEnabled) return true
            return try {
                val tracks = mp.trackInfo ?: emptyArray()
                if (tracks.isEmpty()) {
                    true
                } else {
                    tracks.any { it.trackType == MediaPlayer.TrackInfo.MEDIA_TRACK_TYPE_AUDIO }
                }
            } catch (_: Throwable) {
                true
            }
        }

        private fun hasExplicitNoVideoTrack(mp: MediaPlayer): Boolean {
            return try {
                val tracks = mp.trackInfo ?: emptyArray()
                tracks.isNotEmpty() &&
                    tracks.any { it.trackType == MediaPlayer.TrackInfo.MEDIA_TRACK_TYPE_AUDIO } &&
                    tracks.none { it.trackType == MediaPlayer.TrackInfo.MEDIA_TRACK_TYPE_VIDEO }
            } catch (_: Throwable) {
                false
            }
        }

        private fun sanitizeTargetRate(rate: Float): Float =
            if (rate.isFinite() && rate > 0f) rate.coerceIn(0.01f, 64f) else 0f

        private fun hasCrlfOrNul(value: String): Boolean {
            for (ch in value) {
                if (ch == '\r' || ch == '\n' || ch == '\u0000') return true
            }
            return false
        }

        private fun hasControlChars(value: String): Boolean {
            for (ch in value) {
                if (ch.code <= 0x1F || ch.code == 0x7F) return true
            }
            return false
        }

        private fun effectivePort(uri: URI, scheme: String): Int =
            if (uri.port >= 0) uri.port else if (scheme == "https") 443 else 80

        private fun stripSensitiveHeaders(headers: Map<String, String>): Map<String, String> {
            if (headers.isEmpty()) return headers
            val filtered = LinkedHashMap<String, String>(headers.size)
            for ((k, v) in headers) {
                val trimmed = k.trim()
                if (!trimmed.equals("Authorization", ignoreCase = true) &&
                    !trimmed.equals("Cookie", ignoreCase = true) &&
                    !trimmed.equals("Proxy-Authorization", ignoreCase = true)
                ) {
                    filtered[k] = v
                }
            }
            return filtered
        }

        private fun readBoundedPrefix(conn: HttpURLConnection): ByteArray {
            val stream = try { conn.inputStream } catch (_: Throwable) { return ByteArray(0) }
            val out = ByteArrayOutputStream(SNIFF_MAX_BYTES)
            val buf = ByteArray(256)
            stream.use { input ->
                while (out.size() < SNIFF_MAX_BYTES) {
                    val remaining = SNIFF_MAX_BYTES - out.size()
                    val n = input.read(buf, 0, minOf(buf.size, remaining))
                    if (n <= 0) break
                    out.write(buf, 0, n)
                }
            }
            return out.toByteArray()
        }

        private fun looksLikeHlsManifest(contentType: String?, prefix: ByteArray): Boolean {
            if (prefix.size >= 8 &&
                prefix[4] == 'f'.code.toByte() &&
                prefix[5] == 't'.code.toByte() &&
                prefix[6] == 'y'.code.toByte() &&
                prefix[7] == 'p'.code.toByte()
            ) {
                return false
            }
            var idx = if (prefix.size >= 3 &&
                prefix[0] == 0xEF.toByte() &&
                prefix[1] == 0xBB.toByte() &&
                prefix[2] == 0xBF.toByte()
            ) {
                3
            } else {
                0
            }
            while (idx < prefix.size) {
                val b = prefix[idx].toInt() and 0xFF
                if (b == ' '.code || b == '\t'.code || b == '\r'.code || b == '\n'.code) {
                    idx++
                } else {
                    break
                }
            }
            if (idx >= prefix.size) {
                return isHlsMime(contentType)
            }
            val tag = "#EXTM3U"
            if (prefix.size - idx < tag.length) return false
            for (i in tag.indices) {
                if (prefix[idx + i] != tag[i].code.toByte()) return false
            }
            val afterIdx = idx + tag.length
            if (afterIdx == prefix.size) return true
            val next = prefix[afterIdx].toInt() and 0xFF
            return next == '\r'.code || next == '\n'.code || next == ' '.code || next == '\t'.code
        }

        private fun isHlsMime(contentType: String?): Boolean {
            if (contentType == null) return false
            val mediaType = contentType.substringBefore(';').trim()
            return mediaType.equals("application/vnd.apple.mpegurl", ignoreCase = true) ||
                mediaType.equals("application/x-mpegurl", ignoreCase = true) ||
                mediaType.equals("application/mpegurl", ignoreCase = true) ||
                mediaType.equals("audio/mpegurl", ignoreCase = true) ||
                mediaType.equals("audio/x-mpegurl", ignoreCase = true)
        }
    }
}
