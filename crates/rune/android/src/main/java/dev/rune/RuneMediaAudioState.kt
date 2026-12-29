package dev.rune

/** Outcome of requesting Android `AudioManager` focus before starting audible playback. */
internal enum class AudioFocusOutcome {
    /** Focus is held, or not required (muted, no audio track, or no `AudioManager`). */
    GRANTED,

    /** `AudioManager` refused the request (for example, during a phone call). Do not play. */
    REFUSED,

    /** The player closed or released resources while requesting focus. Do not play or notify. */
    ABORTED,
}

/** Maps an `AudioManager.requestAudioFocus` return code to [AudioFocusOutcome]. */
internal fun classifyAudioFocusResult(result: Int, grantedCode: Int): AudioFocusOutcome =
    if (result == grantedCode) AudioFocusOutcome.GRANTED else AudioFocusOutcome.REFUSED

/**
 * Returns `true` when an in-flight stream read has starved playback: either there is no audio
 * track, no buffered PCM frames remain, or the playback head has stopped draining since the
 * previous check ([previousLeftFrames] `>= 0`).
 */
internal fun shouldReportBuffering(
    hasAudio: Boolean,
    leftFrames: Long,
    previousLeftFrames: Long,
): Boolean {
    if (!hasAudio || leftFrames <= 0L) return true
    return previousLeftFrames >= 0L && leftFrames >= previousLeftFrames
}

/**
 * Resolves the combined duration (in microseconds) for a paired video + audio session
 * (`Player::tracks`). A positive audio-leg duration wins so audio ending drives `Ended`, matching
 * the desktop backends.
 */
internal fun resolvePairedDurationUs(videoDurationUs: Long, audioDurationUs: Long): Long =
    if (audioDurationUs > 0L) audioDurationUs else videoDurationUs.coerceAtLeast(0L)

/**
 * Clamps a seek target for the video leg of a paired session to [videoDurationUs] when known and
 * positive, so seeking into trailing audio past a shorter video leg does not seek beyond EOF.
 */
internal fun clampPairedVideoSeekUs(targetUs: Long, videoDurationUs: Long): Long {
    val clean = targetUs.coerceAtLeast(0L)
    return if (videoDurationUs > 0L) clean.coerceAtMost(videoDurationUs) else clean
}

/**
 * Returns `true` when playback has reached end-of-stream. For paired sessions, the audio leg drives
 * completion while a shorter video leg holds its last decoded frame; single-source sessions wait
 * for both active legs.
 */
internal fun isPlaybackEnded(hasPairedAudio: Boolean, videoEos: Boolean, audioEos: Boolean): Boolean =
    if (hasPairedAudio) audioEos else (videoEos && audioEos)

/**
 * Returns `true` when the reported playback position should be sampled directly from the audio
 * clock (audio-only clips, or paired clips whose shorter video leg has already ended).
 */
internal fun shouldSampleAudioPosition(
    videoEnabled: Boolean,
    videoLegEnded: Boolean,
    ready: Boolean,
    ended: Boolean,
    seeking: Boolean,
    hasPendingSeek: Boolean,
    playing: Boolean,
): Boolean =
    (!videoEnabled || videoLegEnded) && ready && !ended && !seeking && !hasPendingSeek && playing

/** Sentinel returned by `RuneMediaPlayer.getActiveAudioTrack` while a track switch is in flight. */
internal const val ACTIVE_AUDIO_TRACK_PENDING: Long = -2L

/** Pure-Kotlin descriptor for one `MediaExtractor` audio track (zero `android.*` imports). */
internal data class RuneAudioTrackEntry(
    val index: Int,
    val mime: String,
    val language: String?,
    val label: String?,
    val channels: Int,
    val isDefault: Boolean,
)

/** Selects the initial audio track index: first track marked default, else the first audio track. */
internal fun pickInitialAudioTrackIndex(tracks: List<RuneAudioTrackEntry>): Int =
    tracks.firstOrNull { it.isDefault }?.index ?: tracks.firstOrNull()?.index ?: -1

/** Decision for a `RuneMediaPlayer.selectAudioTrack` request. */
internal enum class AudioTrackSwitchDecision {
    REJECT,
    NO_OP,
    SWITCH,
}

/** Validates an incoming audio-track switch against the discovered list and in-flight state. */
internal fun decideAudioTrackSwitch(
    tracks: List<RuneAudioTrackEntry>,
    activeIndex: Int,
    switchingIndex: Int,
    pendingIndex: Int,
    requestedIndex: Int,
    ready: Boolean,
    hasError: Boolean,
): AudioTrackSwitchDecision {
    if (!ready || hasError || requestedIndex < 0) return AudioTrackSwitchDecision.REJECT
    if (tracks.none { it.index == requestedIndex }) return AudioTrackSwitchDecision.REJECT
    val effective = when {
        pendingIndex >= 0 -> pendingIndex
        switchingIndex >= 0 -> switchingIndex
        else -> activeIndex
    }
    return if (effective == requestedIndex) {
        AudioTrackSwitchDecision.NO_OP
    } else {
        AudioTrackSwitchDecision.SWITCH
    }
}

/** Encodes the active/pending audio-track index for the JNI bridge. */
internal fun encodeActiveAudioTrack(
    activeIndex: Int,
    switchingIndex: Int,
    pendingIndex: Int,
): Long = when {
    pendingIndex >= 0 || switchingIndex >= 0 -> ACTIVE_AUDIO_TRACK_PENDING
    activeIndex >= 0 -> activeIndex.toLong()
    else -> -1L
}

/** Returns `0L` (unknown duration) for live streams, otherwise clamps [trackDurationUs] to `>= 0`. */
internal fun resolveStreamDurationUs(isLiveStream: Boolean, trackDurationUs: Long): Long =
    if (isLiveStream) 0L else trackDurationUs.coerceAtLeast(0L)

/** Returns `true` when `setRate(rate)` after EOS should rewind to `0` (never for live streams). */
internal fun shouldRestartOnPlayAfterEnd(isLiveStream: Boolean, ended: Boolean, rate: Float): Boolean =
    !isLiveStream && ended && rate > 0f

/** Clamps a finite linear audio volume into `0f..=1f`, mapping non-finite values to `0f`. */
internal fun sanitizeAudioVolume(value: Float): Float =
    if (value.isFinite()) value.coerceIn(0f, 1f) else 0f

/** Computes the clamped linear `AudioTrack` gain from mute, volume, and audio-focus ducking. */
internal fun computeEffectiveGain(muted: Boolean, volume: Float, duckFactor: Float): Float {
    if (muted) return 0f
    val cleanVolume = sanitizeAudioVolume(volume)
    val cleanDuck = if (duckFactor.isFinite()) duckFactor.coerceIn(0f, 1f) else 1f
    return (cleanVolume * cleanDuck).coerceIn(0f, 1f)
}

/**
 * Thread-safe owner of the active audio output track reference and its live gain (zero `android.*`
 * imports).
 *
 * Serializes gain updates against track replacement and release so callers (`setVolume`,
 * `setMuted`, and audio-focus ducking) apply `AudioTrack.setVolume` immediately on the calling
 * thread without waiting for a blocking `AudioTrack.write`, never touch a released track, and never
 * overwrite a newer gain with a stale one.
 *
 * [releaseTrack] always runs outside the internal lock after the track is detached, while any
 * in-flight [applyGain] completes before [releaseTrack] begins.
 */
internal class RuneAudioTrackSlot<T : Any>(
    initialMuted: Boolean,
    initialVolume: Float,
    private val applyGain: (T, Float) -> Unit,
    private val releaseTrack: (T) -> Unit,
) {
    private val lock = Any()
    private var track: T? = null
    private var released = false
    private var muted = initialMuted
    private var volume = sanitizeAudioVolume(initialVolume)
    private var duckFactor = 1f

    fun snapshot(): T? = synchronized(lock) {
        if (released) null else track
    }

    fun effectiveGain(): Float = synchronized(lock) {
        currentGainLocked()
    }

    fun setVolume(value: Float) {
        val clean = sanitizeAudioVolume(value)
        synchronized(lock) {
            if (released) return
            volume = clean
            applyCurrentGainLocked()
        }
    }

    fun setMuted(value: Boolean) {
        synchronized(lock) {
            if (released) return
            muted = value
            applyCurrentGainLocked()
        }
    }

    fun setDuckFactor(value: Float) {
        val clean = if (value.isFinite()) value.coerceIn(0f, 1f) else 1f
        synchronized(lock) {
            if (released) return
            duckFactor = clean
            applyCurrentGainLocked()
        }
    }

    fun syncGain() {
        synchronized(lock) {
            if (released) return
            applyCurrentGainLocked()
        }
    }

    /**
     * Installs [next] (applying the current gain before returning) and releases any replaced track
     * outside the lock. If the slot has already been closed via [detachForRelease], [next] is
     * released outside the lock and `null` is returned.
     */
    fun replace(next: T?): T? {
        var previous: T? = null
        var rejected = false
        try {
            synchronized(lock) {
                if (released) {
                    rejected = true
                } else {
                    previous = track
                    track = next
                    if (next != null) {
                        applyGain(next, currentGainLocked())
                    }
                }
            }
        } finally {
            previous?.let { old ->
                if (old !== next) {
                    releaseTrack(old)
                }
            }
            if (rejected && next != null) {
                releaseTrack(next)
            }
        }
        return if (rejected) null else next
    }

    /**
     * Permanently closes the slot and returns the previously active track (if any) so the caller
     * can release it outside any locks. Waits for any in-flight [applyGain] to finish first.
     */
    fun detachForRelease(): T? = synchronized(lock) {
        released = true
        val previous = track
        track = null
        previous
    }

    private fun currentGainLocked(): Float = computeEffectiveGain(muted, volume, duckFactor)

    private fun applyCurrentGainLocked() {
        val current = track ?: return
        applyGain(current, currentGainLocked())
    }
}

/**
 * Pure-Kotlin audio presentation clock for `RuneMediaPlayer` (zero `android.*` imports).
 *
 * Computes the media position actually heard from `AudioTrack` by subtracting unplayed buffered
 * frames (`framesWritten - playedFrames`) from the end PTS of the last written PCM packet. Uses
 * `AudioTrack.getTimestamp` when valid and post-flush, falling back to `playbackHeadPosition` with
 * bounded linear extrapolation while playing, and keeps reported positions monotonic between
 * [reset] calls (seek, flush, or output format change).
 */
internal class RuneAudioClock {
    var framesWritten: Long = 0L
        private set
    var sampleRate: Int = 0
        private set
    var lastWrittenEndUs: Long = 0L
        private set

    private var floorUs: Long = 0L
    private var lastReportedUs: Long = 0L
    private var resetNanoTime: Long = 0L
    private var lastHeadFrames: Long = 0L
    private var lastHeadNanoTime: Long = 0L
    private var hasHeadSample: Boolean = false

    fun hasWrittenFrames(): Boolean = framesWritten > 0L && sampleRate > 0

    fun reset(positionUs: Long, nowNanoTime: Long) {
        val clean = positionUs.coerceAtLeast(0L)
        framesWritten = 0L
        lastWrittenEndUs = clean
        floorUs = clean
        lastReportedUs = clean
        resetNanoTime = nowNanoTime
        lastHeadFrames = 0L
        lastHeadNanoTime = nowNanoTime
        hasHeadSample = false
    }

    fun onFramesWritten(ptsUs: Long, writtenFrames: Long, trackSampleRate: Int) {
        if (writtenFrames <= 0L || trackSampleRate <= 0) return
        sampleRate = trackSampleRate
        framesWritten += writtenFrames
        val packetEndUs = ptsUs.coerceAtLeast(0L) + (writtenFrames * 1_000_000L) / trackSampleRate.toLong()
        if (packetEndUs > lastWrittenEndUs) {
            lastWrittenEndUs = packetEndUs
        }
    }

    fun remainingFrames(rawPlaybackHeadFrames: Long): Long {
        if (!hasWrittenFrames()) return 0L
        val head = if (rawPlaybackHeadFrames in 0L..framesWritten) rawPlaybackHeadFrames else 0L
        return (framesWritten - head).coerceAtLeast(0L)
    }

    fun remainingMillis(rawPlaybackHeadFrames: Long, speed: Float): Long {
        val left = remainingFrames(rawPlaybackHeadFrames)
        if (left <= 0L || sampleRate <= 0) return 0L
        val cleanSpeed = sanitizeSpeed(speed)
        return ((left.toDouble() * 1_000.0) / (sampleRate.toDouble() * cleanSpeed))
            .toLong()
            .coerceAtLeast(0L)
    }

    fun samplePositionUs(
        nowNanoTime: Long,
        playing: Boolean,
        speed: Float,
        durationUs: Long,
        hasTimestamp: Boolean,
        timestampFramePosition: Long,
        timestampNanoTime: Long,
        rawPlaybackHeadFrames: Long,
    ): Long {
        if (!hasWrittenFrames()) return lastReportedUs
        val rate = sampleRate.toDouble()
        val cleanSpeed = sanitizeSpeed(speed)
        val written = framesWritten
        val writtenD = written.toDouble()

        val tsAgeNs = nowNanoTime - timestampNanoTime
        val tsAfterReset = (timestampNanoTime - resetNanoTime) >= 0L
        val tsValid = hasTimestamp &&
            timestampFramePosition > 0L &&
            timestampFramePosition <= written &&
            tsAfterReset &&
            tsAgeNs >= -MAX_TIMESTAMP_SKEW_NS &&
            tsAgeNs <= MAX_TIMESTAMP_SKEW_NS

        val playedFrames = if (tsValid) {
            if (playing) {
                (timestampFramePosition.toDouble() + (tsAgeNs.toDouble() * rate * cleanSpeed) / 1_000_000_000.0)
                    .coerceIn(0.0, writtenD)
            } else {
                timestampFramePosition.toDouble()
            }
        } else {
            val head = if (rawPlaybackHeadFrames in 0L..written) rawPlaybackHeadFrames else 0L
            if (!hasHeadSample || head != lastHeadFrames) {
                lastHeadFrames = head
                lastHeadNanoTime = nowNanoTime
                hasHeadSample = true
            }
            if (playing && head > 0L && head < written) {
                val elapsedNs = (nowNanoTime - lastHeadNanoTime).coerceIn(0L, MAX_HEAD_EXTRAPOLATE_NS)
                (head.toDouble() + (elapsedNs.toDouble() * rate * cleanSpeed) / 1_000_000_000.0)
                    .coerceIn(0.0, writtenD)
            } else {
                head.toDouble()
            }
        }

        val unplayedFrames = (writtenD - playedFrames).coerceIn(0.0, writtenD)
        val unplayedUs = ((unplayedFrames * 1_000_000.0) / rate).toLong()
        val upper = if (durationUs > 0L) minOf(lastWrittenEndUs, durationUs) else lastWrittenEndUs
        val lower = minOf(floorUs, upper)
        val rawUs = (lastWrittenEndUs - unplayedUs).coerceIn(lower, upper)
        val monotonic = maxOf(lastReportedUs, rawUs)
        lastReportedUs = if (durationUs > 0L) monotonic.coerceAtMost(durationUs) else monotonic
        return lastReportedUs
    }

    private fun sanitizeSpeed(speed: Float): Double =
        if (speed.isFinite() && speed > 0f) speed.coerceIn(0.25f, 4.0f).toDouble() else 1.0

    private companion object {
        const val MAX_TIMESTAMP_SKEW_NS = 5_000_000_000L
        const val MAX_HEAD_EXTRAPOLATE_NS = 200_000_000L
    }
}
