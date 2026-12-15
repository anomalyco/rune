package dev.rune

import android.content.Context
import android.graphics.ImageFormat
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.media.ImageReader
import android.media.MediaPlayer
import android.net.Uri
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
 * Serializing [MediaPlayer] construction, control calls, listener callbacks, and [ImageReader]
 * frame delivery on a single `HandlerThread("rune-hls-player")` keeps all Binder IPC off the UI
 * thread while handling delayed `0x0` `onPrepared` dimensions, mid-stream ABR resolution switches,
 * live (`duration <= 0`) playlists, audio focus, background pause, and deterministic teardown.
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
    private val released = AtomicBoolean(false)
    private val resourcesCleaned = AtomicBoolean(false)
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

    @Volatile private var mediaPlayer: MediaPlayer? = null
    @Volatile private var imageReader: ImageReader? = null

    private var prepared = false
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
    private var focusRequest: AudioFocusRequest? = null
    private var hasAudioFocus = false

    private val handlerThread = HandlerThread("rune-hls-player").apply {
        isDaemon = true
        start()
    }
    private val handler = Handler(handlerThread.looper)

    private val focusListener = AudioManager.OnAudioFocusChangeListener { change ->
        if (released.get()) return@OnAudioFocusChangeListener
        handler.post {
            if (released.get()) return@post
            when (change) {
                AudioManager.AUDIOFOCUS_LOSS,
                AudioManager.AUDIOFOCUS_LOSS_TRANSIENT,
                -> {
                    targetRate = 0f
                    mediaPlayer?.let { applyPlaybackOnHandler(it) }
                    notifySafe()
                }
                AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> {
                    duckFactor = 0.2f
                    mediaPlayer?.let { applyVolumeOnHandler(it) }
                }
                AudioManager.AUDIOFOCUS_GAIN -> {
                    duckFactor = 1f
                    mediaPlayer?.let { applyVolumeOnHandler(it) }
                }
            }
        }
    }

    private val positionTickRunnable = Runnable {
        positionTickScheduled = false
        if (released.get()) return@Runnable
        val mp = mediaPlayer ?: return@Runnable
        if (!prepared || !ready) return@Runnable
        val playing = try { mp.isPlaying } catch (_: Throwable) { false }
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
        if (released.get()) {
            try { reader.acquireLatestImage()?.close() } catch (_: Throwable) {}
            return@OnImageAvailableListener
        }
        val image = try {
            reader.acquireLatestImage()
        } catch (_: Throwable) {
            null
        } ?: return@OnImageAvailableListener
        try {
            val mp = mediaPlayer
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
        if (released.get()) return
        handler.post { initializeOnHandler() }
    }

    fun getStatusLongs(): LongArray {
        var flags = 0L
        if (ready) flags = flags or RuneMediaPlayer.FLAG_READY
        if (ended) flags = flags or RuneMediaPlayer.FLAG_ENDED
        if (seeking) flags = flags or RuneMediaPlayer.FLAG_SEEKING
        if (hasAudioTrack) flags = flags or RuneMediaPlayer.FLAG_HAS_AUDIO
        if (errorMessage != null) flags = flags or RuneMediaPlayer.FLAG_HAS_ERROR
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
        if (released.get()) return
        val clean = sanitizeTargetRate(rate)
        handler.post {
            if (released.get()) return@post
            targetRate = clean
            val mp = mediaPlayer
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
        if (released.get()) return
        val clean = if (value.isFinite()) value.coerceIn(0f, 1f) else 0f
        handler.post {
            if (released.get()) return@post
            volume = clean
            mediaPlayer?.let { applyVolumeOnHandler(it) }
        }
    }

    fun setMuted(value: Boolean) {
        if (released.get()) return
        handler.post {
            if (released.get()) return@post
            muted = value
            mediaPlayer?.let { applyVolumeOnHandler(it) }
        }
    }

    fun seekTo(targetUs: Long, exact: Boolean) {
        if (released.get()) return
        val clamped = targetUs.coerceAtLeast(0L)
        seeking = true
        ended = false
        positionUs = clamped
        handler.post {
            if (released.get()) return@post
            pendingSeekUs = clamped
            pendingSeekExact = exact
            ended = false
            val mp = mediaPlayer
            if (mp != null && prepared && ready) {
                executeSeekOnHandler(mp, clamped, exact)
            }
        }
    }

    fun restart(rate: Float) {
        if (released.get()) return
        val clean = if (rate.isFinite() && rate > 0f) rate.coerceIn(0.01f, 64f) else 1f
        ended = false
        seeking = true
        positionUs = 0L
        handler.post {
            if (released.get()) return@post
            targetRate = clean
            ended = false
            pendingSeekUs = 0L
            pendingSeekExact = true
            val mp = mediaPlayer
            if (mp != null && prepared && ready) {
                executeSeekOnHandler(mp, 0L, true)
            }
        }
    }

    fun pauseForBackground() {
        if (released.get()) return
        handler.post {
            if (released.get()) return@post
            targetRate = 0f
            val mp = mediaPlayer
            if (mp != null && prepared) {
                applyPlaybackOnHandler(mp)
            } else {
                abandonAudioFocus()
            }
        }
    }

    fun takeFrame(): Array<Any>? = latestFrameRef.getAndSet(null)

    fun close() {
        if (!released.compareAndSet(false, true)) {
            return
        }
        latestFrameRef.set(null)
        val posted = try {
            handler.removeCallbacksAndMessages(null)
            handler.post {
                releaseResourcesOnce()
                handlerThread.quitSafely()
            }
        } catch (_: Throwable) {
            false
        }
        if (Thread.currentThread() !== handlerThread) {
            if (!posted) {
                handlerThread.quitSafely()
            }
            try {
                handlerThread.join(1500L)
            } catch (_: InterruptedException) {
                Thread.currentThread().interrupt()
            }
        }
        releaseResourcesOnce()
    }

    private fun initializeOnHandler() {
        if (released.get()) return
        try {
            val mp = MediaPlayer()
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
            mediaPlayer = mp
            configureDataSource(mp, appContext, sourceKind, source, headers)
            mp.prepareAsync()
        } catch (t: Throwable) {
            failOnHandler(t.message?.takeIf { it.isNotBlank() } ?: t.javaClass.simpleName)
        }
    }

    private fun onPreparedOnHandler(mp: MediaPlayer) {
        if (released.get() || mediaPlayer !== mp) return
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
            configureImageReaderOnHandler(mp, w, h)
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
        if (released.get() || mediaPlayer !== mp || !videoEnabled) return
        if (width <= 0 || height <= 0) return
        observedWidth = width
        observedHeight = height
        if (!prepared) return
        if (width == videoWidth && height == videoHeight && imageReader != null) return

        try {
            configureImageReaderOnHandler(mp, width, height)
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

    private fun configureImageReaderOnHandler(mp: MediaPlayer, width: Int, height: Int) {
        RuneMediaPlayer.validateDimensions(width, height)
        val previous = imageReader
        if (previous != null) {
            // Detach MediaPlayer surface & listener BEFORE closing the previous ImageReader.
            try { mp.setSurface(null) } catch (_: Throwable) {}
            try { previous.setOnImageAvailableListener(null, null) } catch (_: Throwable) {}
            imageReader = null
            try { previous.close() } catch (_: Throwable) {}
        }
        val next = ImageReader.newInstance(width, height, ImageFormat.YUV_420_888, 3)
        next.setOnImageAvailableListener(imageAvailableListener, handler)
        imageReader = next
        videoWidth = width
        videoHeight = height
        mp.setSurface(next.surface)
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
        val mode = if (exact) MediaPlayer.SEEK_CLOSEST else MediaPlayer.SEEK_CLOSEST_SYNC
        try {
            mp.seekTo(targetMs, mode)
        } catch (_: Throwable) {
            seekInFlight = false
            seeking = false
            applyPlaybackOnHandler(mp)
            notifySafe()
        }
    }

    private fun onSeekCompleteOnHandler(mp: MediaPlayer) {
        if (released.get() || mediaPlayer !== mp) return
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
        if (released.get() || mediaPlayer !== mp) return
        abandonAudioFocus()
        if (durationUs > 0L) {
            positionUs = durationUs
        }
        seekInFlight = false
        seeking = false
        ended = true
        notifySafe()
    }

    private fun applyPlaybackOnHandler(mp: MediaPlayer) {
        if (released.get() || !prepared || !ready) return
        applyVolumeOnHandler(mp)
        val desiredRate = targetRate
        val shouldPlay = desiredRate > 0f && !ended
        if (shouldPlay) {
            requestAudioFocusIfNeeded()
            val wasPlaying = try { mp.isPlaying } catch (_: Throwable) { false }
            if (!wasPlaying) {
                try {
                    mp.start()
                } catch (t: Throwable) {
                    failOnHandler(t.message?.takeIf { it.isNotBlank() } ?: "HLS start failed")
                    return
                }
            }
            // Apply PlaybackParams strictly while playing with positive rate (never 0f / paused).
            val isPlaying = try { mp.isPlaying } catch (_: Throwable) { false }
            if (isPlaying && targetRate > 0f && !ended && appliedSpeed != desiredRate) {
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
            val isPlaying = try { mp.isPlaying } catch (_: Throwable) { false }
            if (isPlaying) {
                try { mp.pause() } catch (_: Throwable) {}
            }
            abandonAudioFocus()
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
        if (released.get() || positionTickScheduled) return
        positionTickScheduled = true
        handler.postDelayed(positionTickRunnable, 100L)
    }

    private fun failOnHandler(message: String) {
        if (released.get()) return
        if (errorMessage == null) {
            errorMessage = message
        }
        seeking = false
        seekInFlight = false
        releaseResourcesOnce()
        notifySafe()
    }

    private fun notifySafe() {
        if (!released.get()) {
            onNotify()
        }
    }

    private fun requestAudioFocusIfNeeded() {
        if (released.get() || resourcesCleaned.get() || !hasAudioTrack || muted) return
        val ctx = appContext ?: return
        val am = synchronized(focusLock) {
            if (hasAudioFocus || released.get() || resourcesCleaned.get()) return
            audioManager ?: (ctx.getSystemService(Context.AUDIO_SERVICE) as? AudioManager)?.also {
                audioManager = it
            }
        } ?: return
        val req = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(buildAudioAttributes())
            .setWillPauseWhenDucked(false)
            .setOnAudioFocusChangeListener(focusListener)
            .build()
        val result = try {
            am.requestAudioFocus(req)
        } catch (_: Throwable) {
            AudioManager.AUDIOFOCUS_REQUEST_FAILED
        }
        if (result == AudioManager.AUDIOFOCUS_REQUEST_GRANTED) {
            val keep = synchronized(focusLock) {
                if (released.get() || resourcesCleaned.get()) {
                    false
                } else {
                    focusRequest = req
                    hasAudioFocus = true
                    true
                }
            }
            if (!keep) {
                try { am.abandonAudioFocusRequest(req) } catch (_: Throwable) {}
            }
        }
    }

    private fun abandonAudioFocus() {
        val am: AudioManager?
        val req: AudioFocusRequest?
        synchronized(focusLock) {
            if (!hasAudioFocus) return
            am = audioManager
            req = focusRequest
            hasAudioFocus = false
            focusRequest = null
        }
        if (am != null && req != null) {
            try { am.abandonAudioFocusRequest(req) } catch (_: Throwable) {}
        }
    }

    private fun releaseResourcesOnce() {
        if (!resourcesCleaned.compareAndSet(false, true)) {
            return
        }
        val mp = mediaPlayer
        mediaPlayer = null
        val reader = imageReader
        imageReader = null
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
        abandonAudioFocus()
    }

    companion object {
        private const val SNIFF_CONNECT_TIMEOUT_MS = 4_000
        private const val SNIFF_READ_TIMEOUT_MS = 4_000
        private const val SNIFF_MAX_BYTES = 512
        private const val MAX_REDIRECT_HOPS = 5
        private const val PROBE_TIMEOUT_MS = 15_000L

        fun isLikelyHlsUrl(source: String): Boolean {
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
            val trimmed = source.trim()
            if (trimmed.isEmpty() || hasControlChars(trimmed)) return false
            val schemeSep = trimmed.indexOf("://")
            if (schemeSep <= 0) return false
            val scheme = trimmed.substring(0, schemeSep)
            return scheme.equals("http", ignoreCase = true) ||
                scheme.equals("https", ignoreCase = true)
        }

        fun sniffHlsHttp(source: String, headers: Map<String, String>): Boolean {
            if (!isHttpUrl(source)) return false
            var currentUrl = source.trim()
            var activeHeaders: Map<String, String> = headers
            var hops = 0
            while (true) {
                if (Thread.currentThread().isInterrupted) return false
                var conn: HttpURLConnection? = null
                try {
                    val parsed = URI(currentUrl)
                    val curScheme = parsed.scheme?.lowercase(Locale.ROOT) ?: return false
                    if (curScheme != "http" && curScheme != "https") return false
                    val opened = URL(currentUrl).openConnection() as? HttpURLConnection ?: return false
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
                        val location = opened.getHeaderField("Location")?.trim() ?: return false
                        if (hops >= MAX_REDIRECT_HOPS || location.isEmpty() || hasControlChars(location)) {
                            return false
                        }
                        val nextUri = parsed.resolve(location)
                        val nextScheme = nextUri.scheme?.lowercase(Locale.ROOT) ?: return false
                        val nextHost = nextUri.host?.lowercase(Locale.ROOT) ?: return false
                        if ((nextScheme != "http" && nextScheme != "https") || nextHost.isEmpty()) {
                            return false
                        }
                        if (curScheme == "https" && nextScheme == "http") {
                            return false
                        }
                        val curHost = parsed.host?.lowercase(Locale.ROOT) ?: return false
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

                    if (status !in 200..299) return false
                    val prefix = readBoundedPrefix(opened)
                    return looksLikeHlsManifest(opened.contentType, prefix)
                } catch (_: Throwable) {
                    return false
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
            val cleaned = AtomicBoolean(false)
            val mpRef = AtomicReference<MediaPlayer?>(null)
            val resultRef = AtomicReference<LongArray?>(null)
            val errorRef = AtomicReference<String?>(null)

            fun cleanupOnce() {
                if (!cleaned.compareAndSet(false, true)) return
                val mp = mpRef.getAndSet(null) ?: return
                try { mp.setOnPreparedListener(null) } catch (_: Throwable) {}
                try { mp.setOnVideoSizeChangedListener(null) } catch (_: Throwable) {}
                try { mp.setOnErrorListener(null) } catch (_: Throwable) {}
                try { mp.reset() } catch (_: Throwable) {}
                try { mp.release() } catch (_: Throwable) {}
            }

            handler.post {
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
                    mpRef.set(mp)
                    mp.setAudioAttributes(buildAudioAttributes())
                    mp.setVolume(0f, 0f)
                    mp.setOnPreparedListener { player ->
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
                                if (resultRef.get() == null && errorRef.get() == null && !cleaned.get()) {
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
                    mp.prepareAsync()
                } catch (t: Throwable) {
                    errorRef.compareAndSet(null, t.message?.takeIf { it.isNotBlank() } ?: t.javaClass.simpleName)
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
                handler.post {
                    cleanupOnce()
                    thread.quitSafely()
                }
                try { thread.join(1500L) } catch (_: InterruptedException) { Thread.currentThread().interrupt() }
                cleanupOnce()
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
            val cleaned = AtomicBoolean(false)
            val mpRef = AtomicReference<MediaPlayer?>(null)
            val readerRef = AtomicReference<ImageReader?>(null)
            val packetRef = AtomicReference<Array<Any>?>(null)
            val errorRef = AtomicReference<String?>(null)

            fun cleanupOnce() {
                if (!cleaned.compareAndSet(false, true)) return
                val mp = mpRef.getAndSet(null)
                val reader = readerRef.getAndSet(null)
                if (mp != null) {
                    try { mp.setOnPreparedListener(null) } catch (_: Throwable) {}
                    try { mp.setOnVideoSizeChangedListener(null) } catch (_: Throwable) {}
                    try { mp.setOnSeekCompleteListener(null) } catch (_: Throwable) {}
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

            handler.post {
                var prepared = false
                var captureStarted = false
                var seenW = 0
                var seenH = 0

                fun beginCapture(player: MediaPlayer, w: Int, h: Int) {
                    if (captureStarted || cleaned.get()) return
                    captureStarted = true
                    try {
                        RuneMediaPlayer.validateDimensions(w, h)
                        val reader = ImageReader.newInstance(w, h, ImageFormat.YUV_420_888, 2)
                        readerRef.set(reader)
                        reader.setOnImageAvailableListener({ r ->
                            val img = try { r.acquireLatestImage() } catch (_: Throwable) { null }
                                ?: return@setOnImageAvailableListener
                            try {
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
                            player.setOnSeekCompleteListener { p ->
                                try { p.start() } catch (t: Throwable) {
                                    errorRef.compareAndSet(null, t.message?.takeIf { it.isNotBlank() } ?: t.javaClass.simpleName)
                                    latch.countDown()
                                }
                            }
                            try {
                                player.seekTo(targetUs / 1_000L, MediaPlayer.SEEK_CLOSEST)
                            } catch (_: Throwable) {
                                player.start()
                            }
                        } else {
                            player.start()
                        }
                    } catch (t: Throwable) {
                        errorRef.compareAndSet(null, t.message?.takeIf { it.isNotBlank() } ?: t.javaClass.simpleName)
                        latch.countDown()
                    }
                }

                try {
                    val mp = MediaPlayer()
                    mpRef.set(mp)
                    mp.setAudioAttributes(buildAudioAttributes())
                    mp.setVolume(0f, 0f)
                    mp.setOnPreparedListener { player ->
                        prepared = true
                        val w = maxOf(try { player.videoWidth } catch (_: Throwable) { 0 }, seenW)
                        val h = maxOf(try { player.videoHeight } catch (_: Throwable) { 0 }, seenH)
                        if (w > 0 && h > 0) {
                            beginCapture(player, w, h)
                        }
                    }
                    mp.setOnVideoSizeChangedListener { player, w, h ->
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
                    mp.prepareAsync()
                } catch (t: Throwable) {
                    errorRef.compareAndSet(null, t.message?.takeIf { it.isNotBlank() } ?: t.javaClass.simpleName)
                    latch.countDown()
                }
            }

            try {
                latch.await(PROBE_TIMEOUT_MS, TimeUnit.MILLISECONDS)
                errorRef.get()?.let { throw IOException(it) }
                return packetRef.get()
            } finally {
                handler.post {
                    cleanupOnce()
                    thread.quitSafely()
                }
                try { thread.join(1500L) } catch (_: InterruptedException) { Thread.currentThread().interrupt() }
                cleanupOnce()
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
