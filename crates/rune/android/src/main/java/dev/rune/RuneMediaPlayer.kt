package dev.rune

import android.content.Context
import android.graphics.ImageFormat
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioTimestamp
import android.media.AudioTrack
import android.media.Image
import android.media.ImageReader
import android.media.MediaCodec
import android.media.MediaDataSource
import android.media.MediaExtractor
import android.media.MediaFormat
import android.media.PlaybackParams
import android.net.Uri
import android.os.Build
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import java.io.Closeable
import java.io.File
import java.io.IOException
import java.util.Locale
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock

/**
 * Android hardware-accelerated video and audio player built on [MediaExtractor], [MediaCodec],
 * [ImageReader] (`YUV_420_888`), and [AudioTrack] (API 26+, AndroidX-free).
 *
 * Enforces strict frame-dimension and buffer bounds before configuring [MediaCodec] or
 * [ImageReader], manages [AudioManager] focus, supports `file://`, local paths, `content://`,
 * `http(s)://`, and in-memory [MediaDataSource] streams, and deterministically stops the decode
 * worker and releases all hardware codec/audio/extractor handles on [close].
 */
class RuneMediaPlayer private constructor(
    private val sourceKind: Int,
    private val source: String,
    private val headers: Map<String, String>,
    private val streamHandle: Long,
    private val videoEnabled: Boolean,
    initialMuted: Boolean,
    initialVolume: Float,
    private val wakeHandle: Long,
) {
    private val stateLock = ReentrantLock()
    private val stateChanged = stateLock.newCondition()
    private val closed = AtomicBoolean(false)
    private val resourceLock = Any()
    private val resourcesReleased = AtomicBoolean(false)

    private var activeExtractor: MediaExtractor? = null
    private var activePfd: ParcelFileDescriptor? = null
    private var activeDataSource: Closeable? = null
    private var activeVideoCodec: MediaCodec? = null
    private var activeAudioCodec: MediaCodec? = null
    private var activeImageReader: ImageReader? = null
    private var activeAudioTrack: AudioTrack? = null
    private val audioTimestamp = AudioTimestamp()
    private val audioClock = AudioPlaybackClock()

    @Volatile private var ready = false
    @Volatile private var ended = false
    @Volatile private var seeking = false
    @Volatile private var errorMessage: String? = null
    @Volatile private var durationUs: Long = 0L
    @Volatile private var positionUs: Long = 0L
    @Volatile private var videoWidth: Int = 0
    @Volatile private var videoHeight: Int = 0
    @Volatile private var rotationDegrees: Int = 0
    @Volatile private var fps: Float = 0f
    @Volatile private var hasAudioTrack = false
    @Volatile private var colorStandard: Int = 1 // COLOR_STANDARD_BT709
    @Volatile private var colorRange: Int = 2 // COLOR_RANGE_LIMITED
    @Volatile private var colorTransfer: Int = 3 // COLOR_TRANSFER_SDR_VIDEO

    @Volatile private var targetRate: Float = 0f
    @Volatile private var muted: Boolean = initialMuted
    @Volatile private var volume: Float = initialVolume.coerceIn(0f, 1f)
    @Volatile private var duckFactor: Float = 1f
    @Volatile private var audioFocusState: Long = FOCUS_ACTIVE
    private var resumeRateOnFocusGain: Float = 0f
    @Volatile private var pendingSeekUs: Long = -1L
    @Volatile private var pendingSeekExact: Boolean = true
    @Volatile private var pendingRestart: Boolean = false
    @Volatile private var audioDirty: Boolean = true
    @Volatile private var latestFrame: Array<Any>? = null

    private var audioManager: AudioManager? = null
    private var focusRequest: Any? = null
    private var hasAudioFocus = false
    private val focusListener = AudioManager.OnAudioFocusChangeListener { change ->
        if (closed.get()) return@OnAudioFocusChangeListener
        when (change) {
            AudioManager.AUDIOFOCUS_LOSS -> {
                val pauseSnap = sampleLiveAudioIfActive()
                val shouldNotify = stateLock.withLock {
                    if (closed.get()) {
                        false
                    } else {
                        val wasPlaying = targetRate > 0f && !ended
                        snapshotLiveAudioLocked(pauseSnap)
                        resumeRateOnFocusGain = 0f
                        targetRate = 0f
                        if (wasPlaying || audioFocusState == FOCUS_PAUSED_TRANSIENT) {
                            audioFocusState = FOCUS_PAUSED_PERMANENT
                        }
                        audioDirty = true
                        stateChanged.signalAll()
                        wasPlaying
                    }
                }
                abandonAudioFocus()
                if (shouldNotify) {
                    notifyNative()
                }
            }
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> {
                val pauseSnap = sampleLiveAudioIfActive()
                synchronized(resourceLock) {
                    hasAudioFocus = false
                }
                val shouldNotify = stateLock.withLock {
                    if (closed.get()) {
                        false
                    } else if (targetRate > 0f && !ended) {
                        snapshotLiveAudioLocked(pauseSnap)
                        resumeRateOnFocusGain = targetRate
                        targetRate = 0f
                        audioFocusState = FOCUS_PAUSED_TRANSIENT
                        audioDirty = true
                        stateChanged.signalAll()
                        true
                    } else {
                        false
                    }
                }
                if (shouldNotify) {
                    notifyNative()
                }
            }
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> {
                stateLock.withLock {
                    if (!closed.get()) {
                        duckFactor = 0.2f
                        audioDirty = true
                        stateChanged.signalAll()
                    }
                }
            }
            AudioManager.AUDIOFOCUS_GAIN -> {
                synchronized(resourceLock) {
                    if (focusRequest != null && !closed.get() && !resourcesReleased.get()) {
                        hasAudioFocus = true
                    }
                }
                val shouldNotify = stateLock.withLock {
                    if (closed.get()) {
                        false
                    } else {
                        duckFactor = 1f
                        audioDirty = true
                        val resumed = if (audioFocusState == FOCUS_PAUSED_TRANSIENT &&
                            resumeRateOnFocusGain > 0f &&
                            !ended
                        ) {
                            targetRate = resumeRateOnFocusGain
                            resumeRateOnFocusGain = 0f
                            audioFocusState = FOCUS_RESUMED
                            true
                        } else {
                            false
                        }
                        stateChanged.signalAll()
                        resumed
                    }
                }
                if (shouldNotify) {
                    notifyNative()
                }
            }
        }
    }

    @Volatile private var hlsEngine: RuneHlsEngine? = null

    private val workerThread: Thread? = if (
        (sourceKind == SOURCE_FILE_PATH || sourceKind == SOURCE_URI) &&
        RuneHlsEngine.isLikelyHlsUrl(source)
    ) {
        val engine = RuneHlsEngine(
            appContext = appContext,
            sourceKind = sourceKind,
            source = source,
            headers = headers,
            videoEnabled = videoEnabled,
            initialRate = 0f,
            initialMuted = muted,
            initialVolume = volume,
            initialPendingSeekUs = -1L,
            initialPendingSeekExact = true,
            onNotify = { notifyNative() },
        )
        hlsEngine = engine
        engine.start()
        null
    } else {
        Thread(
            { runWorker() },
            "rune-media-player",
        ).apply {
            isDaemon = true
            start()
        }
    }

    fun getStatusLongs(): LongArray {
        hlsEngine?.let { return it.getStatusLongs() }
        var clockGen = 0L
        val fastStatus = stateLock.withLock {
            if (!liveAudioClockLocked()) {
                buildStatusLongsLocked(positionUs)
            } else {
                val nowNs = System.nanoTime()
                if (!audioClock.needsTrackSample(nowNs)) {
                    val computed = audioClock.computePositionUs(null, nowNs, durationUs)
                    positionUs = computed
                    buildStatusLongsLocked(computed)
                } else {
                    clockGen = audioClock.generation
                    null
                }
            }
        }
        if (fastStatus != null) {
            return fastStatus
        }
        val sample = sampleAudioTrack()
        return stateLock.withLock {
            val reportedPositionUs = if (liveAudioClockLocked() && audioClock.generation == clockGen) {
                val computed = audioClock.computePositionUs(
                    sample,
                    sample?.nowNs ?: System.nanoTime(),
                    durationUs,
                )
                positionUs = computed
                computed
            } else {
                positionUs
            }
            buildStatusLongsLocked(reportedPositionUs)
        }
    }

    private fun canUpdateAudioPositionLocked(): Boolean =
        !videoEnabled && !ended && !seeking && pendingSeekUs < 0L && !pendingRestart

    private fun liveAudioClockLocked(): Boolean =
        canUpdateAudioPositionLocked() && targetRate > 0f && audioClock.canComputeLivePosition()

    private fun buildStatusLongsLocked(reportedPositionUs: Long): LongArray {
        var flags = 0L
        if (ready) flags = flags or FLAG_READY
        if (ended) flags = flags or FLAG_ENDED
        if (seeking) flags = flags or FLAG_SEEKING
        if (hasAudioTrack) flags = flags or FLAG_HAS_AUDIO
        if (errorMessage != null) flags = flags or FLAG_HAS_ERROR
        flags = flags or (audioFocusState shl FOCUS_SHIFT)
        return longArrayOf(
            flags,
            durationUs,
            reportedPositionUs,
            videoWidth.toLong(),
            videoHeight.toLong(),
            rotationDegrees.toLong(),
            fps.toRawBits().toLong() and 0xFFFF_FFFFL,
        )
    }

    private fun sampleAudioTrack(): AudioTrackSample? {
        if (videoEnabled || closed.get() || resourcesReleased.get()) return null
        return synchronized(resourceLock) {
            val track = if (closed.get() || resourcesReleased.get()) null else activeAudioTrack
            if (track == null) {
                null
            } else {
                val nowNs = System.nanoTime()
                val rawHead = try {
                    track.playbackHeadPosition.toLong() and 0xFFFF_FFFFL
                } catch (_: Throwable) {
                    -1L
                }
                if (rawHead < 0L) {
                    null
                } else {
                    val hasTs = try {
                        track.getTimestamp(audioTimestamp)
                    } catch (_: Throwable) {
                        false
                    }
                    AudioTrackSample(
                        nowNs = nowNs,
                        rawHead = rawHead,
                        hasTimestamp = hasTs,
                        tsFramePosition = if (hasTs) audioTimestamp.framePosition else 0L,
                        tsNanoTime = if (hasTs) audioTimestamp.nanoTime else 0L,
                    )
                }
            }
        }
    }

    private fun sampleLiveAudioIfActive(): Pair<Long, AudioTrackSample?>? {
        if (videoEnabled) return null
        var needTrackRead = false
        val gen = stateLock.withLock {
            if (!closed.get() && liveAudioClockLocked()) {
                needTrackRead = !audioClock.isDraining()
                audioClock.generation
            } else {
                -1L
            }
        }
        if (gen < 0L) return null
        return Pair(gen, if (needTrackRead) sampleAudioTrack() else null)
    }

    private fun snapshotLiveAudioLocked(pauseSnap: Pair<Long, AudioTrackSample?>?) {
        if (pauseSnap == null) return
        if (liveAudioClockLocked() && audioClock.generation == pauseSnap.first) {
            positionUs = audioClock.computePositionUs(
                pauseSnap.second,
                pauseSnap.second?.nowNs ?: System.nanoTime(),
                durationUs,
            )
        }
    }

    fun getError(): String? {
        hlsEngine?.let { return it.getError() }
        return errorMessage
    }

    fun setRate(rate: Float) {
        val clean = if (rate.isFinite() && rate > 0f) rate.coerceIn(0.01f, 64f) else 0f
        val pauseSnap = if (clean == 0f) sampleLiveAudioIfActive() else null
        val engine = stateLock.withLock {
            if (closed.get()) return
            if (clean == 0f) {
                snapshotLiveAudioLocked(pauseSnap)
            }
            targetRate = clean
            resumeRateOnFocusGain = 0f
            audioFocusState = FOCUS_ACTIVE
            if (clean > 0f && ended) {
                ended = false
                pendingSeekUs = 0L
                pendingSeekExact = true
                seeking = true
                positionUs = 0L
                audioClock.bumpGeneration()
            }
            audioDirty = true
            stateChanged.signalAll()
            hlsEngine
        }
        if (clean == 0f && engine == null) {
            abandonAudioFocus()
        }
        engine?.setRate(rate)
    }

    fun setVolume(value: Float) {
        val clean = if (value.isFinite()) value.coerceIn(0f, 1f) else 0f
        val engine = stateLock.withLock {
            if (closed.get()) return
            volume = clean
            audioDirty = true
            stateChanged.signalAll()
            hlsEngine
        }
        engine?.setVolume(value)
    }

    fun setMuted(value: Boolean) {
        val engine = stateLock.withLock {
            if (closed.get()) return
            muted = value
            audioDirty = true
            stateChanged.signalAll()
            hlsEngine
        }
        engine?.setMuted(value)
    }

    fun seekTo(targetUs: Long, exact: Boolean) {
        val clamped = targetUs.coerceAtLeast(0L)
        val engine = stateLock.withLock {
            if (closed.get()) return
            pendingSeekUs = clamped
            pendingSeekExact = exact
            ended = false
            seeking = true
            positionUs = clamped
            audioClock.bumpGeneration()
            stateChanged.signalAll()
            hlsEngine
        }
        engine?.seekTo(targetUs, exact)
    }

    fun restart(rate: Float) {
        val clean = if (rate.isFinite() && rate > 0f) rate.coerceIn(0.01f, 64f) else 1f
        val engine = stateLock.withLock {
            if (closed.get()) return
            pendingRestart = true
            pendingSeekUs = 0L
            pendingSeekExact = true
            targetRate = clean
            resumeRateOnFocusGain = 0f
            audioFocusState = FOCUS_ACTIVE
            ended = false
            seeking = true
            positionUs = 0L
            audioClock.bumpGeneration()
            audioDirty = true
            stateChanged.signalAll()
            hlsEngine
        }
        engine?.restart(rate)
    }

    fun pauseForBackground() {
        val pauseSnap = sampleLiveAudioIfActive()
        val engine = stateLock.withLock {
            if (closed.get()) return
            snapshotLiveAudioLocked(pauseSnap)
            targetRate = 0f
            resumeRateOnFocusGain = 0f
            audioFocusState = FOCUS_ACTIVE
            audioDirty = true
            stateChanged.signalAll()
            hlsEngine
        }
        if (engine == null) {
            abandonAudioFocus()
        }
        engine?.pauseForBackground()
    }

    fun takeFrame(): Array<Any>? {
        hlsEngine?.let { return it.takeFrame() }
        return stateLock.withLock {
            val f = latestFrame
            latestFrame = null
            f
        }
    }

    fun close() {
        if (!closed.compareAndSet(false, true)) {
            return
        }
        val engine = stateLock.withLock {
            latestFrame = null
            targetRate = 0f
            audioClock.reset()
            stateChanged.signalAll()
            val current = hlsEngine
            hlsEngine = null
            current
        }
        engine?.close()
        val worker = workerThread
        if (worker != null) {
            worker.interrupt()
            if (Thread.currentThread() !== worker) {
                try {
                    worker.join(1500L)
                } catch (_: InterruptedException) {
                    Thread.currentThread().interrupt()
                }
            }
        }
        // Always release MediaCodec, MediaExtractor, AudioTrack, and ImageReader cleanly even if
        // workerThread.join(1500L) timed out or was interrupted; resourceLock + resourcesReleased
        // guarantees neither close() nor an exiting worker ever double-releases a handle.
        releaseResources()
    }

    private fun handOffToHlsEngine(resolvedSource: String, resolvedHeaders: Map<String, String>) {
        val created = stateLock.withLock {
            if (closed.get()) return
            val seekUs = if (pendingRestart) 0L else pendingSeekUs
            val seekExact = if (pendingRestart) true else pendingSeekExact
            val engine = RuneHlsEngine(
                appContext = appContext,
                sourceKind = sourceKind,
                source = resolvedSource,
                headers = resolvedHeaders,
                videoEnabled = videoEnabled,
                initialRate = targetRate,
                initialMuted = muted,
                initialVolume = volume,
                initialPendingSeekUs = seekUs,
                initialPendingSeekExact = seekExact,
                onNotify = { notifyNative() },
            )
            hlsEngine = engine
            engine
        }
        created.start()
        if (closed.get()) {
            created.close()
        }
    }

    private fun isClosedOrReleased(): Boolean =
        synchronized(resourceLock) { closed.get() || resourcesReleased.get() }

    private fun registerOpenedExtractor(opened: OpenedExtractor): Boolean {
        val accepted = synchronized(resourceLock) {
            if (resourcesReleased.get() || closed.get()) {
                false
            } else {
                activeExtractor = opened.extractor
                activePfd = opened.pfd
                activeDataSource = opened.dataSource
                true
            }
        }
        if (!accepted) {
            try { opened.extractor.release() } catch (_: Throwable) {}
            try { opened.pfd?.close() } catch (_: Throwable) {}
            try { opened.dataSource?.close() } catch (_: Throwable) {}
        }
        return accepted
    }

    private fun registerImageReader(reader: ImageReader): Boolean {
        val accepted = synchronized(resourceLock) {
            if (resourcesReleased.get() || closed.get()) {
                false
            } else {
                activeImageReader = reader
                true
            }
        }
        if (!accepted) {
            try { reader.close() } catch (_: Throwable) {}
        }
        return accepted
    }

    private fun registerVideoCodec(codec: MediaCodec): Boolean {
        val accepted = synchronized(resourceLock) {
            if (resourcesReleased.get() || closed.get()) {
                false
            } else {
                activeVideoCodec = codec
                true
            }
        }
        if (!accepted) {
            safeReleaseCodec(codec)
        }
        return accepted
    }

    private fun registerAudioCodec(codec: MediaCodec): Boolean {
        val accepted = synchronized(resourceLock) {
            if (resourcesReleased.get() || closed.get()) {
                false
            } else {
                activeAudioCodec = codec
                true
            }
        }
        if (!accepted) {
            safeReleaseCodec(codec)
        }
        return accepted
    }

    private fun replaceAudioTrack(next: AudioTrack?): AudioTrack? {
        var previous: AudioTrack? = null
        var rejected = false
        synchronized(resourceLock) {
            if (resourcesReleased.get() || closed.get()) {
                rejected = true
            } else {
                previous = activeAudioTrack
                activeAudioTrack = next
            }
        }
        safeReleaseAudioTrack(previous)
        if (rejected) {
            safeReleaseAudioTrack(next)
            return null
        }
        return next
    }

    private fun releaseResources() {
        val vCodec: MediaCodec?
        val aCodec: MediaCodec?
        val track: AudioTrack?
        val reader: ImageReader?
        val ext: MediaExtractor?
        val fd: ParcelFileDescriptor?
        val ds: Closeable?
        synchronized(resourceLock) {
            if (!resourcesReleased.compareAndSet(false, true)) {
                return
            }
            vCodec = activeVideoCodec
            activeVideoCodec = null
            aCodec = activeAudioCodec
            activeAudioCodec = null
            track = activeAudioTrack
            activeAudioTrack = null
            reader = activeImageReader
            activeImageReader = null
            ext = activeExtractor
            activeExtractor = null
            fd = activePfd
            activePfd = null
            ds = activeDataSource
            activeDataSource = null
        }
        abandonAudioFocus()
        safeReleaseCodec(vCodec)
        safeReleaseCodec(aCodec)
        safeReleaseAudioTrack(track)
        try { reader?.close() } catch (_: Throwable) {}
        try { ext?.release() } catch (_: Throwable) {}
        try { fd?.close() } catch (_: Throwable) {}
        try { ds?.close() } catch (_: Throwable) {}
    }

    private fun notifyNative() {
        if (!closed.get() && wakeHandle != 0L) {
            try {
                nativeOnEvent(wakeHandle)
            } catch (_: Throwable) {
                // Native host may already be detaching.
            }
        }
    }

    private fun effectiveGain(): Float = if (muted) 0f else (volume * duckFactor).coerceIn(0f, 1f)

    private fun requestAudioFocusIfNeeded() {
        if (closed.get() || resourcesReleased.get() || !hasAudioTrack || muted) return
        val ctx = appContext ?: return
        var staleReq: Any? = null
        val am = synchronized(resourceLock) {
            if (hasAudioFocus || closed.get() || resourcesReleased.get()) return
            staleReq = focusRequest
            focusRequest = null
            audioManager ?: (ctx.getSystemService(Context.AUDIO_SERVICE) as? AudioManager)?.also {
                audioManager = it
            }
        } ?: return
        if (Build.VERSION.SDK_INT >= 26) {
            (staleReq as? AudioFocusRequest)?.let { old ->
                try {
                    am.abandonAudioFocusRequest(old)
                } catch (_: Throwable) {
                    // Ignore stale focus request teardown errors.
                }
            }
        }
        var req: Any? = null
        val result = try {
            if (Build.VERSION.SDK_INT >= 26) {
                val attrs = AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
                    .build()
                val built = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                    .setAudioAttributes(attrs)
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
        if (result == AudioManager.AUDIOFOCUS_REQUEST_GRANTED) {
            val keep = synchronized(resourceLock) {
                if (closed.get() || resourcesReleased.get()) {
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
                } catch (_: Throwable) {
                    // Ignore teardown races.
                }
            }
        }
    }

    private fun abandonAudioFocus() {
        val am: AudioManager?
        val req: Any?
        val hadFocus: Boolean
        synchronized(resourceLock) {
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
            } catch (_: Throwable) {
                // Ignore teardown races.
            }
        }
    }

    private fun runWorker() {
        var videoCodec: MediaCodec? = null
        var audioCodec: MediaCodec? = null
        var imageReader: ImageReader? = null
        var audioTrack: AudioTrack? = null

        try {
            if (isClosedOrReleased()) return
            val opened = try {
                openExtractorWithRegistration(
                    sourceKind,
                    source,
                    headers,
                    streamHandle,
                ) { registerOpenedExtractor(it) } ?: return
            } catch (ioe: IOException) {
                val sniffed = if (!isClosedOrReleased() &&
                    sourceKind == SOURCE_URI &&
                    RuneHlsEngine.isHttpUrl(source)
                ) {
                    RuneHlsEngine.sniffHlsHttp(source, headers)
                } else {
                    null
                }
                if (sniffed != null) {
                    handOffToHlsEngine(sniffed.resolvedUrl, sniffed.headers)
                    return
                }
                throw ioe
            }
            if (isClosedOrReleased()) return
            val extractor = opened.extractor

            val tracks = selectTracks(extractor, videoEnabled)
            if (tracks.videoIndex < 0 && tracks.audioIndex < 0) {
                throw IOException("no playable audio or video track found")
            }
            if (videoEnabled && tracks.videoIndex < 0) {
                throw IOException("no playable video track found")
            }

            durationUs = tracks.durationUs
            rotationDegrees = tracks.rotationDegrees
            fps = tracks.fps
            hasAudioTrack = tracks.audioIndex >= 0
            colorStandard = tracks.colorStandard
            colorRange = tracks.colorRange
            colorTransfer = tracks.colorTransfer

            val vFmt = tracks.videoFormat
            if (tracks.videoIndex >= 0 && vFmt != null) {
                val w = getIntOrDefault(vFmt, MediaFormat.KEY_WIDTH, 0)
                val h = getIntOrDefault(vFmt, MediaFormat.KEY_HEIGHT, 0)
                validateDimensions(w, h)
                videoWidth = w
                videoHeight = h
                val vMime = vFmt.getString(MediaFormat.KEY_MIME)
                    ?: throw IOException("video track missing MIME type")
                extractor.selectTrack(tracks.videoIndex)
                val reader = ImageReader.newInstance(w, h, ImageFormat.YUV_420_888, 3)
                if (!registerImageReader(reader)) return
                imageReader = reader
                val vCodec = MediaCodec.createDecoderByType(vMime)
                if (!registerVideoCodec(vCodec)) return
                videoCodec = vCodec
                vCodec.configure(vFmt, reader.surface, null, 0)
                vCodec.start()
            }

            val aFmt = tracks.audioFormat
            if (tracks.audioIndex >= 0 && aFmt != null) {
                val aMime = aFmt.getString(MediaFormat.KEY_MIME)
                    ?: throw IOException("audio track missing MIME type")
                extractor.selectTrack(tracks.audioIndex)
                val aCodec = MediaCodec.createDecoderByType(aMime)
                if (!registerAudioCodec(aCodec)) return
                audioCodec = aCodec
                aCodec.configure(aFmt, null, null, 0)
                aCodec.start()
                audioTrack = replaceAudioTrack(buildAudioTrack(aFmt)) ?: return
            }

            stateLock.withLock {
                ready = true
            }
            notifyNative()

            var extractorEos = false
            var videoInputEos = videoCodec == null
            var audioInputEos = audioCodec == null
            var videoEos = videoCodec == null
            var audioEos = audioCodec == null
            var audioPlaying = false
            var framesWritten = 0L
            var appliedSpeed = 1f
            var effectiveAudioSpeed = 1f
            var clockAnchorWallMs = SystemClock.elapsedRealtime()
            var clockAnchorMediaUs = 0L
            var seekDropUntilUs = -1L
            var deliveredInitialFrame = videoCodec == null
            val videoInfo = MediaCodec.BufferInfo()
            val audioInfo = MediaCodec.BufferInfo()

            while (!closed.get()) {
                var rateSnapshot = 0f
                var endedSnapshot = false
                var seekingSnapshot = false
                var seekTarget = -1L
                var seekExact = true
                var needAudioSync = false
                var keepFocusForTransientLoss = false

                stateLock.withLock {
                    if (pendingSeekUs >= 0L || pendingRestart) {
                        seekTarget = if (pendingSeekUs >= 0L) pendingSeekUs else 0L
                        seekExact = pendingSeekExact
                        pendingSeekUs = -1L
                        pendingRestart = false
                        ended = false
                    }
                    rateSnapshot = targetRate
                    endedSnapshot = ended
                    seekingSnapshot = seeking
                    needAudioSync = audioDirty
                    audioDirty = false
                    keepFocusForTransientLoss = audioFocusState == FOCUS_PAUSED_TRANSIENT
                }

                if (seekTarget >= 0L) {
                    if (audioPlaying) {
                        audioTrack?.pause()
                        audioPlaying = false
                    }
                    audioTrack?.flush()
                    framesWritten = 0L
                    val mode = if (seekExact) {
                        MediaExtractor.SEEK_TO_PREVIOUS_SYNC
                    } else {
                        MediaExtractor.SEEK_TO_CLOSEST_SYNC
                    }
                    extractor.seekTo(seekTarget, mode)
                    videoCodec?.flush()
                    audioCodec?.flush()
                    extractorEos = false
                    videoInputEos = videoCodec == null
                    audioInputEos = audioCodec == null
                    videoEos = videoCodec == null
                    audioEos = audioCodec == null
                    seekDropUntilUs = if (seekExact) seekTarget else -1L
                    clockAnchorMediaUs = seekTarget
                    clockAnchorWallMs = SystemClock.elapsedRealtime()
                    deliveredInitialFrame = videoCodec == null
                    val seekSuperseded = stateLock.withLock {
                        audioClock.reset()
                        val waiting = pendingSeekUs >= 0L || pendingRestart
                        if (!waiting) {
                            positionUs = seekTarget
                            if (videoCodec == null) {
                                seeking = false
                                seekingSnapshot = false
                            }
                        }
                        waiting
                    }
                    if (seekSuperseded) continue
                    if (videoCodec == null) {
                        notifyNative()
                    }
                }

                val isPlaying = rateSnapshot > 0f && !endedSnapshot

                if (needAudioSync || (isPlaying != audioPlaying)) {
                    val track = audioTrack
                    if (track != null) {
                        track.setVolume(effectiveGain())
                        if (isPlaying) {
                            requestAudioFocusIfNeeded()
                            if (appliedSpeed != rateSnapshot) {
                                effectiveAudioSpeed = applyAudioSpeed(track, rateSnapshot, effectiveAudioSpeed)
                                appliedSpeed = rateSnapshot
                                if (videoCodec == null && audioPlaying) {
                                    val nowNs = System.nanoTime()
                                    stateLock.withLock {
                                        audioClock.onSpeedChanged(effectiveAudioSpeed, nowNs)
                                    }
                                }
                            }
                            if (!audioPlaying) {
                                track.play()
                                audioPlaying = true
                                if (videoCodec == null) {
                                    val nowNs = System.nanoTime()
                                    stateLock.withLock {
                                        audioClock.onPlay(effectiveAudioSpeed, nowNs)
                                    }
                                }
                            }
                        } else {
                            if (audioPlaying) {
                                val pauseSample = if (videoCodec == null) sampleAudioTrack() else null
                                track.pause()
                                audioPlaying = false
                                if (videoCodec == null) {
                                    stateLock.withLock {
                                        val snap = audioClock.onPause(pauseSample, durationUs)
                                        if (snap != null && targetRate <= 0f && canUpdateAudioPositionLocked()) {
                                            positionUs = snap
                                        }
                                    }
                                }
                            }
                            if (!keepFocusForTransientLoss) {
                                abandonAudioFocus()
                            }
                        }
                    }
                    clockAnchorMediaUs = positionUs
                    clockAnchorWallMs = SystemClock.elapsedRealtime()
                }

                if (!isPlaying && deliveredInitialFrame && !seekingSnapshot) {
                    var interrupted = false
                    stateLock.withLock {
                        if (!closed.get() && (targetRate <= 0f || ended) && pendingSeekUs < 0L && !pendingRestart && !audioDirty) {
                            try {
                                stateChanged.await(200L, TimeUnit.MILLISECONDS)
                            } catch (_: InterruptedException) {
                                interrupted = true
                            }
                        }
                    }
                    if (interrupted) break
                    continue
                }

                if (!extractorEos) {
                    val sampleTrack = extractor.sampleTrackIndex
                    if (sampleTrack < 0) {
                        extractorEos = true
                    } else if (sampleTrack == tracks.videoIndex && videoCodec != null && !videoInputEos) {
                        val inIdx = videoCodec.dequeueInputBuffer(2_000L)
                        if (inIdx >= 0) {
                            val inBuf = videoCodec.getInputBuffer(inIdx)
                            val sampleSize = if (inBuf != null) extractor.readSampleData(inBuf, 0) else -1
                            if (sampleSize < 0) {
                                videoCodec.queueInputBuffer(
                                    inIdx,
                                    0,
                                    0,
                                    0L,
                                    MediaCodec.BUFFER_FLAG_END_OF_STREAM,
                                )
                                videoInputEos = true
                                if (inBuf != null) {
                                    extractorEos = true
                                } else {
                                    extractor.advance()
                                }
                            } else {
                                videoCodec.queueInputBuffer(
                                    inIdx,
                                    0,
                                    sampleSize,
                                    extractor.sampleTime.coerceAtLeast(0L),
                                    extractor.sampleFlags,
                                )
                                extractor.advance()
                            }
                        }
                    } else if (sampleTrack == tracks.audioIndex && audioCodec != null && !audioInputEos) {
                        val inIdx = audioCodec.dequeueInputBuffer(2_000L)
                        if (inIdx >= 0) {
                            val inBuf = audioCodec.getInputBuffer(inIdx)
                            val sampleSize = if (inBuf != null) extractor.readSampleData(inBuf, 0) else -1
                            if (sampleSize < 0) {
                                audioCodec.queueInputBuffer(
                                    inIdx,
                                    0,
                                    0,
                                    0L,
                                    MediaCodec.BUFFER_FLAG_END_OF_STREAM,
                                )
                                audioInputEos = true
                                if (inBuf != null) {
                                    extractorEos = true
                                } else {
                                    extractor.advance()
                                }
                            } else {
                                audioCodec.queueInputBuffer(
                                    inIdx,
                                    0,
                                    sampleSize,
                                    extractor.sampleTime.coerceAtLeast(0L),
                                    extractor.sampleFlags,
                                )
                                extractor.advance()
                            }
                        }
                    } else {
                        extractor.advance()
                    }
                }

                if (extractorEos) {
                    if (!videoInputEos) {
                        videoInputEos = queueEos(videoCodec)
                    }
                    if (!audioInputEos) {
                        audioInputEos = queueEos(audioCodec)
                    }
                }

                if (audioCodec != null && !audioEos) {
                    val outIdx = audioCodec.dequeueOutputBuffer(audioInfo, 2_000L)
                    if (outIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                        val newFmt = audioCodec.outputFormat
                        if (videoCodec == null) {
                            val fmtSample = sampleAudioTrack()
                            stateLock.withLock {
                                val snap = audioClock.onPause(fmtSample, durationUs)
                                if (snap != null && pendingSeekUs < 0L && !pendingRestart && !ended) {
                                    positionUs = snap
                                }
                                audioClock.reset()
                            }
                        }
                        replaceAudioTrack(null)
                        audioTrack = replaceAudioTrack(buildAudioTrack(newFmt))
                        framesWritten = 0L
                        audioPlaying = false
                        appliedSpeed = 1f
                        effectiveAudioSpeed = 1f
                        stateLock.withLock {
                            audioDirty = true
                        }
                        if (audioTrack == null) break
                    } else if (outIdx >= 0) {
                        val pts = audioInfo.presentationTimeUs.coerceAtLeast(0L)
                        val skipForSeek = seekDropUntilUs >= 0L && pts + 1_000L < seekDropUntilUs
                        if (audioInfo.size > 0 && !skipForSeek && isPlaying) {
                            val outBuf = audioCodec.getOutputBuffer(outIdx)
                            val track = audioTrack
                            if (outBuf != null && track != null) {
                                outBuf.position(audioInfo.offset)
                                outBuf.limit(audioInfo.offset + audioInfo.size)
                                val pcm = ByteArray(audioInfo.size)
                                outBuf.get(pcm)
                                val wrote = track.write(pcm, 0, pcm.size).coerceAtLeast(0)
                                val bytesPerSample = when (track.audioFormat) {
                                    AudioFormat.ENCODING_PCM_8BIT -> 1
                                    AudioFormat.ENCODING_PCM_FLOAT -> 4
                                    else -> 2
                                }
                                val frameSize = (track.channelCount.coerceAtLeast(1) * bytesPerSample).coerceAtLeast(1)
                                val chunkFrames = (wrote / frameSize).toLong()
                                framesWritten += chunkFrames
                                if (videoCodec == null && chunkFrames > 0L) {
                                    val sr = track.sampleRate
                                    stateLock.withLock {
                                        if (pendingSeekUs < 0L && !pendingRestart) {
                                            audioClock.onFramesWritten(pts, chunkFrames, sr)
                                        }
                                    }
                                }
                            }
                        }
                        audioCodec.releaseOutputBuffer(outIdx, false)
                        if ((audioInfo.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0) {
                            audioEos = true
                        }
                    }
                }

                if (videoCodec != null && !videoEos) {
                    val outIdx = videoCodec.dequeueOutputBuffer(videoInfo, 4_000L)
                    if (outIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                        val fmt = videoCodec.outputFormat
                        colorStandard = getIntOrDefault(fmt, MediaFormat.KEY_COLOR_STANDARD, colorStandard)
                        colorRange = getIntOrDefault(fmt, MediaFormat.KEY_COLOR_RANGE, colorRange)
                        colorTransfer = getIntOrDefault(fmt, MediaFormat.KEY_COLOR_TRANSFER, colorTransfer)
                    } else if (outIdx >= 0) {
                        val pts = videoInfo.presentationTimeUs.coerceAtLeast(0L)
                        val isEosFrame = (videoInfo.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0
                        val skipForSeek = seekDropUntilUs >= 0L && pts + 1_000L < seekDropUntilUs && !isEosFrame
                        if (skipForSeek) {
                            videoCodec.releaseOutputBuffer(outIdx, false)
                        } else {
                            if (isPlaying && deliveredInitialFrame && !seekingSnapshot) {
                                val elapsedWallUs = (SystemClock.elapsedRealtime() - clockAnchorWallMs) * 1_000L
                                val mediaClockUs = clockAnchorMediaUs + (elapsedWallUs * rateSnapshot.toDouble()).toLong()
                                val aheadUs = pts - mediaClockUs
                                if (aheadUs > 2_000L) {
                                    val sleepMs = ((aheadUs.toDouble() / rateSnapshot.toDouble()) / 1_000.0)
                                        .toLong()
                                        .coerceIn(1L, 100L)
                                    var interrupted = false
                                    stateLock.withLock {
                                        if (!closed.get() && pendingSeekUs < 0L && !pendingRestart && targetRate > 0f) {
                                            try {
                                                stateChanged.await(sleepMs, TimeUnit.MILLISECONDS)
                                            } catch (_: InterruptedException) {
                                                interrupted = true
                                            }
                                        }
                                    }
                                    if (interrupted) {
                                        videoCodec.releaseOutputBuffer(outIdx, false)
                                        break
                                    }
                                }
                            }
                            videoCodec.releaseOutputBuffer(outIdx, true)
                            val image = imageReader?.acquireLatestImage()
                            if (image != null) {
                                try {
                                    val packet = extractYuvFramePacket(
                                        image,
                                        rotationDegrees,
                                        pts,
                                        colorStandard,
                                        colorRange,
                                        colorTransfer,
                                    )
                                    var clearedSeek = false
                                    val superseded = stateLock.withLock {
                                        val waiting = pendingSeekUs >= 0L || pendingRestart
                                        if (!waiting) {
                                            latestFrame = packet
                                            positionUs = pts
                                            if (!deliveredInitialFrame || seeking) {
                                                seeking = false
                                                clearedSeek = true
                                            }
                                        }
                                        waiting
                                    }
                                    if (!superseded) {
                                        if (!deliveredInitialFrame || clearedSeek) {
                                            deliveredInitialFrame = true
                                            seekDropUntilUs = -1L
                                            clockAnchorMediaUs = pts
                                            clockAnchorWallMs = SystemClock.elapsedRealtime()
                                        }
                                        notifyNative()
                                    }
                                } finally {
                                    image.close()
                                }
                            }
                        }
                        if (isEosFrame) {
                            videoEos = true
                        }
                    }
                }

                if (videoEos && audioEos) {
                    val track = audioTrack
                    if (audioPlaying && track != null) {
                        // pause() drops buffered PCM not yet played; stop() lets the tail drain.
                        val left = if (videoCodec == null) {
                            val drainSample = sampleAudioTrack()
                            val drainNowNs = drainSample?.nowNs ?: System.nanoTime()
                            stateLock.withLock {
                                val (startPos, remaining) = audioClock.onDrainStart(
                                    drainSample,
                                    drainNowNs,
                                    durationUs,
                                )
                                if (pendingSeekUs < 0L && !pendingRestart && !ended) {
                                    positionUs = startPos
                                }
                                remaining
                            }
                        } else {
                            val played = track.playbackHeadPosition.toLong() and 0xFFFF_FFFFL
                            (framesWritten - played).coerceAtLeast(0L)
                        }
                        track.stop()
                        audioPlaying = false
                        val rate = track.sampleRate.coerceAtLeast(1) * effectiveAudioSpeed.coerceIn(0.25f, 4f)
                        var waitNs = ((left * 1_000_000_000.0) / rate).toLong().coerceIn(0L, 2_000_000_000L)
                        var interrupted = false
                        stateLock.withLock {
                            while (waitNs > 0L && !closed.get() && targetRate > 0f &&
                                pendingSeekUs < 0L && !pendingRestart
                            ) {
                                try {
                                    waitNs = stateChanged.awaitNanos(waitNs)
                                } catch (_: InterruptedException) {
                                    interrupted = true
                                    break
                                }
                            }
                        }
                        if (interrupted) {
                            Thread.currentThread().interrupt()
                            break
                        }
                    } else if (audioPlaying) {
                        audioPlaying = false
                    }
                    if (closed.get()) break
                    // Finalize EOS under stateLock so a seek/restart queued since this round
                    // began is never overwritten by the old stream end. Clear targetRate to match
                    // Rust's zeroed rate on EOS so a subsequent paused seek stays silent until an
                    // explicit setRate(> 0) or restart().
                    val overtaken = stateLock.withLock {
                        val waiting = pendingSeekUs >= 0L || pendingRestart
                        if (!waiting) {
                            if (durationUs > 0L) {
                                positionUs = durationUs
                            } else if (videoCodec == null && audioClock.hasWrittenSamples()) {
                                positionUs = audioClock.writtenEndUs().coerceAtLeast(positionUs)
                            }
                            audioClock.reset()
                            targetRate = 0f
                            resumeRateOnFocusGain = 0f
                            audioFocusState = FOCUS_ACTIVE
                            seeking = false
                            ended = true
                        }
                        waiting
                    }
                    if (overtaken) continue
                    deliveredInitialFrame = true
                    abandonAudioFocus()
                    notifyNative()
                }
            }
        } catch (t: Throwable) {
            if (!closed.get()) {
                val msg = t.message?.takeIf { it.isNotBlank() } ?: t.javaClass.simpleName
                stateLock.withLock {
                    errorMessage = msg
                    seeking = false
                }
                notifyNative()
            }
        } finally {
            releaseResources()
        }
    }

    private class OpenedExtractor(
        val extractor: MediaExtractor,
        val pfd: ParcelFileDescriptor?,
        val dataSource: Closeable?,
    )

    private class TrackSelection(
        val videoIndex: Int,
        val videoFormat: MediaFormat?,
        val audioIndex: Int,
        val audioFormat: MediaFormat?,
        val durationUs: Long,
        val rotationDegrees: Int,
        val fps: Float,
        val colorStandard: Int,
        val colorRange: Int,
        val colorTransfer: Int,
    )

    private class NativeStreamDataSource(
        private val handle: Long,
    ) : MediaDataSource() {
        private val closedFlag = AtomicBoolean(false)

        override fun getSize(): Long {
            if (closedFlag.get()) return -1L
            return nativeStreamSize(handle)
        }

        override fun readAt(position: Long, buffer: ByteArray, offset: Int, size: Int): Int {
            if (closedFlag.get() || size <= 0) return 0
            val bounded = size.coerceAtMost(buffer.size - offset).coerceAtMost(1024 * 1024)
            if (bounded <= 0) return 0
            return nativeStreamRead(handle, position, buffer, offset, bounded)
        }

        override fun close() {
            if (closedFlag.compareAndSet(false, true)) {
                try {
                    nativeStreamClose(handle)
                } catch (_: Throwable) {
                    // Native side may already have released the stream registry entry.
                }
            }
        }
    }

    companion object {
        internal const val SOURCE_FILE_PATH = 0
        internal const val SOURCE_URI = 1
        private const val SOURCE_STREAM = 2

        internal const val FLAG_READY = 1L shl 0
        internal const val FLAG_ENDED = 1L shl 1
        internal const val FLAG_SEEKING = 1L shl 2
        internal const val FLAG_HAS_AUDIO = 1L shl 3
        internal const val FLAG_HAS_ERROR = 1L shl 4
        internal const val FOCUS_SHIFT = 5
        internal const val FOCUS_ACTIVE = 0L
        internal const val FOCUS_PAUSED_PERMANENT = 1L
        internal const val FOCUS_PAUSED_TRANSIENT = 2L
        internal const val FOCUS_RESUMED = 3L

        private const val MAX_VIDEO_DIM = 16384
        private const val MAX_FRAME_PIXELS = 33_554_432L
        private const val MAX_PLANE_BYTES = 67_108_864

        @Volatile
        private var appContext: Context? = null

        @JvmStatic
        fun init(context: Context) {
            appContext = context.applicationContext
        }

        @JvmStatic
        fun open(
            sourceKind: Int,
            source: String,
            headerKeys: Array<String>,
            headerValues: Array<String>,
            streamHandle: Long,
            videoEnabled: Boolean,
            muted: Boolean,
            volume: Float,
            wakeHandle: Long,
        ): RuneMediaPlayer {
            return RuneMediaPlayer(
                sourceKind = sourceKind,
                source = source,
                headers = buildHeaderMap(headerKeys, headerValues),
                streamHandle = streamHandle,
                videoEnabled = videoEnabled,
                initialMuted = muted,
                initialVolume = volume,
                wakeHandle = wakeHandle,
            )
        }

        @JvmStatic
        fun probeMetadata(
            sourceKind: Int,
            source: String,
            headerKeys: Array<String>,
            headerValues: Array<String>,
            streamHandle: Long,
            videoEnabled: Boolean,
        ): LongArray {
            val headerMap = buildHeaderMap(headerKeys, headerValues)
            if ((sourceKind == SOURCE_FILE_PATH || sourceKind == SOURCE_URI) &&
                RuneHlsEngine.isLikelyHlsUrl(source)
            ) {
                return RuneHlsEngine.probeMetadata(appContext, sourceKind, source, headerMap, videoEnabled)
            }
            val opened = try {
                openExtractor(sourceKind, source, headerMap, streamHandle)
            } catch (ioe: IOException) {
                val sniffed = if (sourceKind == SOURCE_URI && RuneHlsEngine.isHttpUrl(source)) {
                    RuneHlsEngine.sniffHlsHttp(source, headerMap)
                } else {
                    null
                }
                if (sniffed != null) {
                    return RuneHlsEngine.probeMetadata(
                        appContext,
                        sourceKind,
                        sniffed.resolvedUrl,
                        sniffed.headers,
                        videoEnabled,
                    )
                }
                throw ioe
            }
            try {
                val tracks = selectTracks(opened.extractor, videoEnabled)
                if (tracks.videoIndex < 0 && tracks.audioIndex < 0) {
                    throw IOException("no playable audio or video track found")
                }
                var width = 0
                var height = 0
                val vFmt = tracks.videoFormat
                if (vFmt != null) {
                    width = getIntOrDefault(vFmt, MediaFormat.KEY_WIDTH, 0)
                    height = getIntOrDefault(vFmt, MediaFormat.KEY_HEIGHT, 0)
                    validateDimensions(width, height)
                }
                var flags = FLAG_READY
                if (tracks.audioIndex >= 0) flags = flags or FLAG_HAS_AUDIO
                return longArrayOf(
                    flags,
                    tracks.durationUs,
                    0L,
                    width.toLong(),
                    height.toLong(),
                    tracks.rotationDegrees.toLong(),
                    tracks.fps.toRawBits().toLong() and 0xFFFF_FFFFL,
                )
            } finally {
                try { opened.extractor.release() } catch (_: Throwable) {}
                try { opened.pfd?.close() } catch (_: Throwable) {}
                try { opened.dataSource?.close() } catch (_: Throwable) {}
            }
        }

        @JvmStatic
        fun decodeStill(
            sourceKind: Int,
            source: String,
            headerKeys: Array<String>,
            headerValues: Array<String>,
            streamHandle: Long,
            atUs: Long,
        ): Array<Any>? {
            val headerMap = buildHeaderMap(headerKeys, headerValues)
            if ((sourceKind == SOURCE_FILE_PATH || sourceKind == SOURCE_URI) &&
                RuneHlsEngine.isLikelyHlsUrl(source)
            ) {
                return RuneHlsEngine.decodeStill(appContext, sourceKind, source, headerMap, atUs)
            }
            val opened = try {
                openExtractor(sourceKind, source, headerMap, streamHandle)
            } catch (ioe: IOException) {
                val sniffed = if (sourceKind == SOURCE_URI && RuneHlsEngine.isHttpUrl(source)) {
                    RuneHlsEngine.sniffHlsHttp(source, headerMap)
                } else {
                    null
                }
                if (sniffed != null) {
                    return RuneHlsEngine.decodeStill(
                        appContext,
                        sourceKind,
                        sniffed.resolvedUrl,
                        sniffed.headers,
                        atUs,
                    )
                }
                throw ioe
            }
            var videoCodec: MediaCodec? = null
            var reader: ImageReader? = null
            try {
                val tracks = selectTracks(opened.extractor, true)
                val vFmt = tracks.videoFormat
                if (tracks.videoIndex < 0 || vFmt == null) {
                    throw IOException("no playable video track found")
                }
                val w = getIntOrDefault(vFmt, MediaFormat.KEY_WIDTH, 0)
                val h = getIntOrDefault(vFmt, MediaFormat.KEY_HEIGHT, 0)
                validateDimensions(w, h)
                val vMime = vFmt.getString(MediaFormat.KEY_MIME)
                    ?: throw IOException("video track missing MIME type")
                opened.extractor.selectTrack(tracks.videoIndex)
                val targetUs = atUs.coerceAtLeast(0L)
                if (targetUs > 0L) {
                    opened.extractor.seekTo(targetUs, MediaExtractor.SEEK_TO_PREVIOUS_SYNC)
                }
                reader = ImageReader.newInstance(w, h, ImageFormat.YUV_420_888, 2)
                videoCodec = MediaCodec.createDecoderByType(vMime)
                videoCodec.configure(vFmt, reader.surface, null, 0)
                videoCodec.start()

                val info = MediaCodec.BufferInfo()
                var inputDone = false
                var colorStd = tracks.colorStandard
                var colorRng = tracks.colorRange
                var colorXfer = tracks.colorTransfer
                var lastPacket: Array<Any>? = null
                var iterations = 0

                while (iterations < 600) {
                    iterations++
                    if (!inputDone) {
                        val inIdx = videoCodec.dequeueInputBuffer(5_000L)
                        if (inIdx >= 0) {
                            val buf = videoCodec.getInputBuffer(inIdx)
                            val size = if (buf != null) opened.extractor.readSampleData(buf, 0) else -1
                            if (size < 0) {
                                videoCodec.queueInputBuffer(
                                    inIdx,
                                    0,
                                    0,
                                    0L,
                                    MediaCodec.BUFFER_FLAG_END_OF_STREAM,
                                )
                                inputDone = true
                            } else {
                                videoCodec.queueInputBuffer(
                                    inIdx,
                                    0,
                                    size,
                                    opened.extractor.sampleTime.coerceAtLeast(0L),
                                    opened.extractor.sampleFlags,
                                )
                                opened.extractor.advance()
                            }
                        }
                    }
                    val outIdx = videoCodec.dequeueOutputBuffer(info, 5_000L)
                    if (outIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                        val fmt = videoCodec.outputFormat
                        colorStd = getIntOrDefault(fmt, MediaFormat.KEY_COLOR_STANDARD, colorStd)
                        colorRng = getIntOrDefault(fmt, MediaFormat.KEY_COLOR_RANGE, colorRng)
                        colorXfer = getIntOrDefault(fmt, MediaFormat.KEY_COLOR_TRANSFER, colorXfer)
                    } else if (outIdx >= 0) {
                        val pts = info.presentationTimeUs.coerceAtLeast(0L)
                        val isEos = (info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0
                        val reached = pts + 1_000L >= targetUs || isEos
                        videoCodec.releaseOutputBuffer(outIdx, reached)
                        if (reached) {
                            val image = reader.acquireLatestImage()
                            if (image != null) {
                                try {
                                    lastPacket = extractYuvFramePacket(
                                        image,
                                        tracks.rotationDegrees,
                                        pts,
                                        colorStd,
                                        colorRng,
                                        colorXfer,
                                    )
                                } finally {
                                    image.close()
                                }
                                break
                            }
                        }
                        if (isEos) break
                    }
                }
                return lastPacket
            } finally {
                safeReleaseCodec(videoCodec)
                try { reader?.close() } catch (_: Throwable) {}
                try { opened.extractor.release() } catch (_: Throwable) {}
                try { opened.pfd?.close() } catch (_: Throwable) {}
                try { opened.dataSource?.close() } catch (_: Throwable) {}
            }
        }

        private fun buildHeaderMap(keys: Array<String>, values: Array<String>): Map<String, String> {
            val count = minOf(keys.size, values.size)
            if (count == 0) return emptyMap()
            val map = LinkedHashMap<String, String>(count)
            for (i in 0 until count) {
                map[keys[i]] = values[i]
            }
            return map
        }

        private fun openExtractor(
            sourceKind: Int,
            source: String,
            headers: Map<String, String>,
            streamHandle: Long,
        ): OpenedExtractor =
            openExtractorWithRegistration(sourceKind, source, headers, streamHandle, null)
                ?: throw IOException("media extractor initialization aborted")

        private fun openExtractorWithRegistration(
            sourceKind: Int,
            source: String,
            headers: Map<String, String>,
            streamHandle: Long,
            registerBeforeSetDataSource: ((OpenedExtractor) -> Boolean)?,
        ): OpenedExtractor? {
            var extractor: MediaExtractor? = null
            var pfd: ParcelFileDescriptor? = null
            var dataSource: Closeable? = null
            var registered = false
            try {
                var isHttp = false
                when (sourceKind) {
                    SOURCE_FILE_PATH -> {
                        val file = File(source)
                        if (!file.isFile) {
                            throw IOException("no such file: $source")
                        }
                        pfd = ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY)
                    }
                    SOURCE_URI -> {
                        val uri = Uri.parse(source)
                        when (uri.scheme?.lowercase(Locale.ROOT)) {
                            "content" -> {
                                val ctx = appContext
                                    ?: throw IOException("Android Context is unavailable for content:// URI")
                                pfd = ctx.contentResolver.openFileDescriptor(uri, "r")
                                    ?: throw IOException("ContentResolver returned null descriptor")
                            }
                            "file" -> {
                                val host = uri.host
                                if (!host.isNullOrEmpty() && !host.equals("localhost", ignoreCase = true)) {
                                    throw IOException("unsupported remote file:// host")
                                }
                                val path = uri.path ?: throw IOException("file:// URI has no path")
                                pfd = ParcelFileDescriptor.open(File(path), ParcelFileDescriptor.MODE_READ_ONLY)
                            }
                            "http", "https" -> {
                                isHttp = true
                            }
                            else -> throw IOException("unsupported media URI scheme")
                        }
                    }
                    SOURCE_STREAM -> {
                        if (Build.VERSION.SDK_INT < 23) {
                            throw IOException("in-memory media streams require Android 6.0 (API 23) or newer")
                        }
                        if (streamHandle == 0L) {
                            throw IOException("invalid native media stream handle")
                        }
                        dataSource = NativeStreamDataSource(streamHandle)
                    }
                    else -> throw IOException("unknown media source kind: $sourceKind")
                }

                val createdExtractor = MediaExtractor()
                extractor = createdExtractor
                val opened = OpenedExtractor(createdExtractor, pfd, dataSource)
                if (registerBeforeSetDataSource != null) {
                    if (!registerBeforeSetDataSource(opened)) {
                        // Registration callback already released opened handles on rejection.
                        return null
                    }
                    registered = true
                }

                val localPfd = opened.pfd
                val localDataSource = opened.dataSource
                when {
                    localPfd != null -> createdExtractor.setDataSource(localPfd.fileDescriptor)
                    isHttp -> createdExtractor.setDataSource(source, headers)
                    localDataSource != null && Build.VERSION.SDK_INT >= 23 -> createdExtractor.setDataSource(localDataSource as MediaDataSource)
                    else -> throw IOException("no media data source configured")
                }
                return opened
            } catch (t: Throwable) {
                if (!registered) {
                    try { extractor?.release() } catch (_: Throwable) {}
                    try { pfd?.close() } catch (_: Throwable) {}
                    try { dataSource?.close() } catch (_: Throwable) {}
                }
                throw t
            }
        }

        private fun selectTracks(extractor: MediaExtractor, wantVideo: Boolean): TrackSelection {
            var videoIndex = -1
            var videoFormat: MediaFormat? = null
            var audioIndex = -1
            var audioFormat: MediaFormat? = null
            var durationUs = 0L
            var rotation = 0
            var fps = 0f
            var colorStd = 1
            var colorRng = 2
            var colorXfer = 3

            val count = extractor.trackCount
            for (i in 0 until count) {
                val fmt = extractor.getTrackFormat(i)
                val mime = fmt.getString(MediaFormat.KEY_MIME) ?: continue
                if (fmt.containsKey(MediaFormat.KEY_DURATION)) {
                    val d = try { fmt.getLong(MediaFormat.KEY_DURATION) } catch (_: Throwable) { 0L }
                    if (d > durationUs) durationUs = d
                }
                if (wantVideo && videoIndex < 0 && mime.startsWith("video/")) {
                    videoIndex = i
                    videoFormat = fmt
                    rotation = getIntOrDefault(fmt, MediaFormat.KEY_ROTATION, 0)
                    fps = readFrameRate(fmt)
                    colorStd = getIntOrDefault(fmt, MediaFormat.KEY_COLOR_STANDARD, 1)
                    colorRng = getIntOrDefault(fmt, MediaFormat.KEY_COLOR_RANGE, 2)
                    colorXfer = getIntOrDefault(fmt, MediaFormat.KEY_COLOR_TRANSFER, 3)
                } else if (audioIndex < 0 && mime.startsWith("audio/")) {
                    audioIndex = i
                    audioFormat = fmt
                }
            }

            return TrackSelection(
                videoIndex = videoIndex,
                videoFormat = videoFormat,
                audioIndex = audioIndex,
                audioFormat = audioFormat,
                durationUs = durationUs,
                rotationDegrees = rotation,
                fps = fps,
                colorStandard = colorStd,
                colorRange = colorRng,
                colorTransfer = colorXfer,
            )
        }

        internal fun validateDimensions(width: Int, height: Int) {
            if (width <= 0 || height <= 0 || width > MAX_VIDEO_DIM || height > MAX_VIDEO_DIM) {
                throw IllegalArgumentException("video dimensions ${width}x${height} exceed limit")
            }
            val pixels = width.toLong() * height.toLong()
            if (pixels > MAX_FRAME_PIXELS) {
                throw IllegalArgumentException("video frame ${width}x${height} exceeds pixel limit")
            }
        }

        private fun buildAudioTrack(format: MediaFormat): AudioTrack {
            val sampleRate = getIntOrDefault(format, MediaFormat.KEY_SAMPLE_RATE, 48_000)
                .coerceIn(4_000, 384_000)
            val channels = getIntOrDefault(format, MediaFormat.KEY_CHANNEL_COUNT, 2)
                .coerceIn(1, 8)
            val encoding = getIntOrDefault(
                format,
                MediaFormat.KEY_PCM_ENCODING,
                AudioFormat.ENCODING_PCM_16BIT,
            )
            val pcmEncoding = when (encoding) {
                AudioFormat.ENCODING_PCM_8BIT,
                AudioFormat.ENCODING_PCM_16BIT,
                AudioFormat.ENCODING_PCM_FLOAT,
                -> encoding
                else -> AudioFormat.ENCODING_PCM_16BIT
            }
            val channelMask = when (channels) {
                1 -> AudioFormat.CHANNEL_OUT_MONO
                2 -> AudioFormat.CHANNEL_OUT_STEREO
                4 -> AudioFormat.CHANNEL_OUT_QUAD
                6 -> AudioFormat.CHANNEL_OUT_5POINT1
                8 -> AudioFormat.CHANNEL_OUT_7POINT1_SURROUND
                else -> AudioFormat.CHANNEL_OUT_STEREO
            }
            val minBuf = AudioTrack.getMinBufferSize(sampleRate, channelMask, pcmEncoding)
            val bufferBytes = if (minBuf > 0) maxOf(minBuf * 2, 4096) else 16384
            val attrs = AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_MEDIA)
                .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
                .build()
            val audioFormat = AudioFormat.Builder()
                .setSampleRate(sampleRate)
                .setEncoding(pcmEncoding)
                .setChannelMask(channelMask)
                .build()
            if (Build.VERSION.SDK_INT >= 23) {
                return AudioTrack.Builder()
                    .setAudioAttributes(attrs)
                    .setAudioFormat(audioFormat)
                    .setBufferSizeInBytes(bufferBytes)
                    .setTransferMode(AudioTrack.MODE_STREAM)
                    .build()
            }
            return AudioTrack(
                attrs,
                audioFormat,
                bufferBytes,
                AudioTrack.MODE_STREAM,
                AudioManager.AUDIO_SESSION_ID_GENERATE,
            )
        }

        private fun applyAudioSpeed(track: AudioTrack, speed: Float, previousSpeed: Float): Float {
            if (Build.VERSION.SDK_INT < 23) return previousSpeed
            val clamped = speed.coerceIn(0.25f, 4.0f)
            return try {
                val params = PlaybackParams().setSpeed(clamped)
                track.playbackParams = params
                clamped
            } catch (_: Throwable) {
                // Some devices reject extreme AudioTrack speeds; keep audio running cleanly.
                previousSpeed
            }
        }

        internal fun extractYuvFramePacket(
            image: Image,
            rotationDegrees: Int,
            ptsUs: Long,
            colorStandard: Int,
            colorRange: Int,
            colorTransfer: Int,
        ): Array<Any> {
            val w = image.width
            val h = image.height
            validateDimensions(w, h)
            val planes = image.planes
            if (planes.size < 3) {
                throw IOException("YUV_420_888 image missing chroma planes")
            }
            val yPlane = planes[0]
            val uPlane = planes[1]
            val vPlane = planes[2]
            val yBytes = readBoundedPlane(yPlane)
            val uBytes = readBoundedPlane(uPlane)
            val vBytes = readBoundedPlane(vPlane)
            val meta = longArrayOf(
                w.toLong(),
                h.toLong(),
                rotationDegrees.toLong(),
                ptsUs,
                colorStandard.toLong(),
                colorRange.toLong(),
                colorTransfer.toLong(),
                yPlane.rowStride.toLong(),
                uPlane.rowStride.toLong(),
                uPlane.pixelStride.toLong(),
                vPlane.rowStride.toLong(),
                vPlane.pixelStride.toLong(),
            )
            return arrayOf<Any>(meta, yBytes, uBytes, vBytes)
        }

        private fun readBoundedPlane(plane: Image.Plane): ByteArray {
            val buf = plane.buffer
            val remaining = buf.remaining()
            if (remaining < 0 || remaining > MAX_PLANE_BYTES) {
                throw IOException("video plane buffer size ($remaining) exceeds limit")
            }
            val out = ByteArray(remaining)
            buf.get(out)
            return out
        }

        private fun queueEos(codec: MediaCodec?): Boolean {
            if (codec == null) return true
            val idx = codec.dequeueInputBuffer(5_000L)
            if (idx < 0) return false
            codec.queueInputBuffer(idx, 0, 0, 0L, MediaCodec.BUFFER_FLAG_END_OF_STREAM)
            return true
        }

        private fun safeReleaseCodec(codec: MediaCodec?) {
            if (codec == null) return
            try { codec.stop() } catch (_: Throwable) {}
            try { codec.release() } catch (_: Throwable) {}
        }

        private fun safeReleaseAudioTrack(track: AudioTrack?) {
            if (track == null) return
            try { track.pause() } catch (_: Throwable) {}
            try { track.flush() } catch (_: Throwable) {}
            try { track.release() } catch (_: Throwable) {}
        }

        private fun getIntOrDefault(format: MediaFormat, key: String, default: Int): Int {
            if (!format.containsKey(key)) return default
            return try {
                format.getInteger(key)
            } catch (_: Throwable) {
                default
            }
        }

        private fun readFrameRate(format: MediaFormat): Float {
            if (!format.containsKey(MediaFormat.KEY_FRAME_RATE)) return 0f
            return try {
                format.getFloat(MediaFormat.KEY_FRAME_RATE)
            } catch (_: Throwable) {
                try {
                    format.getInteger(MediaFormat.KEY_FRAME_RATE).toFloat()
                } catch (_: Throwable) {
                    0f
                }
            }
        }

        @JvmStatic
        private external fun nativeOnEvent(wakeHandle: Long)

        @JvmStatic
        private external fun nativeStreamSize(streamHandle: Long): Long

        @JvmStatic
        private external fun nativeStreamRead(
            streamHandle: Long,
            position: Long,
            buffer: ByteArray,
            offset: Int,
            size: Int,
        ): Int

        @JvmStatic
        private external fun nativeStreamClose(streamHandle: Long)
    }
}