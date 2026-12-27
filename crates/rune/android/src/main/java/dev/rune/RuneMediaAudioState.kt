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
