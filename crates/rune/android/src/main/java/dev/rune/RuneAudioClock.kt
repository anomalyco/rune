package dev.rune

/**
 * Pure, framework-free audio playback clock backing [RuneMediaPlayer] for audio-only playback.
 *
 * Modelled on AndroidX Media3's `AudioTrackPositionTracker`: prefers `AudioTrack.getTimestamp()`
 * with signed `System.nanoTime()` extrapolation scaled by playback speed, and falls back to 64-bit
 * unwrapped `AudioTrack.playbackHeadPosition` with bounded wall-clock interpolation. Rate-limits
 * native playhead/timestamp sampling between reads so repeated status polls reuse the cached
 * anchor and interpolate smoothly without extra native calls.
 *
 * Kept strictly free of `android.*` imports so it compiles and executes directly on the JVM (via
 * `kotlinc` + `java`) without `android.jar` or Gradle, while also being compiled into `dev.rune`
 * by `scripts/android-run.sh` and `rune android build`.
 */

internal class AudioTrackSample(
    val nowNs: Long,
    val rawHead: Long,
    val hasTimestamp: Boolean,
    val tsFramePosition: Long,
    val tsNanoTime: Long,
)

/**
 * Tracks audible playback position for `AudioTrack` under `RuneMediaPlayer`'s `stateLock`.
 */
internal class AudioPlaybackClock {
    private data class WrittenSpan(
        val sampleRate: Int,
        val lastPacketPtsUs: Long,
        val lastPacketStartFrames: Long,
        val framesWritten: Long,
    ) {
        fun writtenEndUs(): Long {
            val tailFrames = framesWritten - lastPacketStartFrames
            return (lastPacketPtsUs + Math.round((tailFrames.toDouble() * 1_000_000.0) / sampleRate.toDouble()))
                .coerceAtLeast(0L)
        }

        fun framesToPositionUs(playedFrames: Double, durationUs: Long): Long {
            val clampedFrames = if (playedFrames.isFinite()) {
                playedFrames.coerceIn(0.0, framesWritten.toDouble())
            } else {
                0.0
            }
            val deltaFrames = clampedFrames - lastPacketStartFrames.toDouble()
            var posUs = lastPacketPtsUs +
                Math.round((deltaFrames * 1_000_000.0) / sampleRate.toDouble())
            if (posUs < 0L) posUs = 0L
            if (durationUs > 0L && posUs > durationUs) posUs = durationUs
            return posUs
        }
    }

    private class TsAnchor(
        var frames: Double,
        var nanoTime: Long,
    )

    private sealed class HeadSync {
        object Unanchored : HeadSync()
        class WaitingForAdvance(val baselineFrames: Long) : HeadSync()
        class Anchored(val frames: Long, val nanoTime: Long) : HeadSync()
    }

    private sealed class PlaybackMode {
        object Idle : PlaybackMode()

        class Playing(
            var playEpochNanoTime: Long,
            var headSync: HeadSync,
            var tsAnchor: TsAnchor? = null,
            var lastRawTsFramePosition: Long = -1L,
            var lastRawTsNanoTime: Long = 0L,
            var lastSampleNanoTime: Long? = null,
        ) : PlaybackMode()

        object Paused : PlaybackMode()

        class Draining(
            val startPosUs: Long,
            val startNanoTime: Long,
        ) : PlaybackMode()
    }

    var generation: Long = 0L
        private set

    private var mode: PlaybackMode = PlaybackMode.Idle
    private var written: WrittenSpan? = null
    private var speed: Float = 1f

    // 32-bit unsigned playbackHeadPosition wrap tracker (preserved across pause/resume, cleared on reset).
    private var lastRawHead: Long = 0L
    private var headWrapCount: Long = 0L
    private var lastUnwrappedHead: Long = 0L

    // Monotonicity floor within a continuous playback segment (cleared on reset).
    private var lastReportedPosUs: Long? = null

    fun bumpGeneration() {
        generation++
    }

    fun hasWrittenSamples(): Boolean = written != null

    fun isDraining(): Boolean = mode is PlaybackMode.Draining

    fun canComputeLivePosition(): Boolean = when (mode) {
        is PlaybackMode.Playing -> written != null
        is PlaybackMode.Draining -> true
        PlaybackMode.Idle, PlaybackMode.Paused -> false
    }

    /**
     * Returns `true` when [RuneMediaPlayer] should poll `AudioTrack.playbackHeadPosition` and
     * `AudioTrack.getTimestamp()` rather than reusing the cached anchor for interpolation.
     */
    fun needsTrackSample(nowNs: Long): Boolean {
        val playing = mode as? PlaybackMode.Playing ?: return false
        if (written == null) return false
        val lastSample = playing.lastSampleNanoTime ?: return true
        val intervalNs = if (playing.tsAnchor != null || playing.headSync is HeadSync.Anchored) {
            PLAYHEAD_POLL_INTERVAL_NS
        } else {
            INITIAL_POLL_INTERVAL_NS
        }
        return nowNs - lastSample >= intervalNs
    }

    fun reset() {
        generation++
        mode = PlaybackMode.Idle
        written = null
        speed = 1f
        lastRawHead = 0L
        headWrapCount = 0L
        lastUnwrappedHead = 0L
        lastReportedPosUs = null
    }

    fun onFramesWritten(ptsUs: Long, chunkFrames: Long, trackSampleRate: Int) {
        if (chunkFrames <= 0L || trackSampleRate <= 0) return
        val prevFrames = written?.framesWritten ?: 0L
        written = WrittenSpan(
            sampleRate = trackSampleRate,
            lastPacketPtsUs = ptsUs.coerceAtLeast(0L),
            lastPacketStartFrames = prevFrames,
            framesWritten = prevFrames + chunkFrames,
        )
    }

    fun writtenEndUs(): Long = written?.writtenEndUs() ?: 0L

    fun onPlay(appliedSpeed: Float, nowNs: Long) {
        speed = sanitizeSpeed(appliedSpeed)
        val initialHeadSync = if (written != null && lastUnwrappedHead > 0L) {
            HeadSync.WaitingForAdvance(lastUnwrappedHead)
        } else {
            HeadSync.Unanchored
        }
        mode = PlaybackMode.Playing(
            playEpochNanoTime = nowNs,
            headSync = initialHeadSync,
        )
    }

    fun onSpeedChanged(newSpeed: Float, nowNs: Long) {
        val cleanSpeed = sanitizeSpeed(newSpeed)
        val playing = mode as? PlaybackMode.Playing
        val span = written
        if (playing != null && span != null) {
            playing.tsAnchor?.let { anchor ->
                val deltaNs = (nowNs - anchor.nanoTime).coerceIn(-MAX_TIMESTAMP_OFFSET_NS, MAX_TS_STALE_NS)
                anchor.frames = (anchor.frames +
                    (deltaNs.toDouble() * span.sampleRate.toDouble() * speed.toDouble()) / 1_000_000_000.0)
                    .coerceIn(0.0, span.framesWritten.toDouble())
                anchor.nanoTime = nowNs
            }
            val head = playing.headSync
            if (head is HeadSync.Anchored) {
                val deltaNs = (nowNs - head.nanoTime).coerceIn(0L, MAX_HEAD_INTERP_NS)
                val carriedFrames = (head.frames +
                    Math.round((deltaNs.toDouble() * span.sampleRate.toDouble() * speed.toDouble()) / 1_000_000_000.0))
                    .coerceIn(0L, span.framesWritten)
                playing.headSync = HeadSync.Anchored(carriedFrames, nowNs)
            }
            playing.playEpochNanoTime = nowNs
            playing.lastRawTsFramePosition = -1L
            playing.lastRawTsNanoTime = 0L
            playing.lastSampleNanoTime = null
        }
        speed = cleanSpeed
    }

    fun onPause(sample: AudioTrackSample?, durationUs: Long): Long? {
        val snap = when (mode) {
            is PlaybackMode.Playing -> if (written != null) {
                computePositionUs(sample, sample?.nowNs ?: System.nanoTime(), durationUs)
            } else {
                lastReportedPosUs
            }
            is PlaybackMode.Draining -> computePositionUs(null, sample?.nowNs ?: System.nanoTime(), durationUs)
            PlaybackMode.Idle, PlaybackMode.Paused -> lastReportedPosUs
        }
        mode = PlaybackMode.Paused
        return snap
    }

    fun onDrainStart(sample: AudioTrackSample?, nowNs: Long, durationUs: Long): Pair<Long, Long> {
        val span = written
        val playing = mode as? PlaybackMode.Playing
        val estimatedFrames = if (span != null && playing != null) {
            val est = estimatePlayedFrames(playing, span, sample, nowNs)
            if (est.isFinite()) est.coerceIn(0.0, span.framesWritten.toDouble()) else 0.0
        } else if (span != null) {
            lastUnwrappedHead.coerceIn(0L, span.framesWritten).toDouble()
        } else {
            0.0
        }
        val rawStartPos = if (span != null && playing != null) {
            span.framesToPositionUs(estimatedFrames, durationUs)
        } else {
            lastReportedPosUs ?: writtenEndUs()
        }
        val startPos = clampMonotonic(rawStartPos)
        mode = PlaybackMode.Draining(startPosUs = startPos, startNanoTime = nowNs)
        val remainingFrames = if (span != null) {
            (span.framesWritten - Math.round(estimatedFrames)).coerceAtLeast(0L)
        } else {
            0L
        }
        return Pair(startPos, remainingFrames)
    }

    fun computePositionUs(sample: AudioTrackSample?, nowNs: Long, durationUs: Long): Long {
        return when (val current = mode) {
            is PlaybackMode.Draining -> {
                val elapsedNs = (nowNs - current.startNanoTime).coerceAtLeast(0L)
                val advanceUs = Math.round((elapsedNs.toDouble() * speed.toDouble()) / 1_000.0)
                var endUs = writtenEndUs()
                if (durationUs > 0L && (endUs == 0L || endUs > durationUs)) {
                    endUs = durationUs
                }
                val unclamped = if (endUs > 0L) {
                    (current.startPosUs + advanceUs).coerceAtMost(endUs)
                } else {
                    current.startPosUs + advanceUs
                }
                clampMonotonic(unclamped)
            }
            is PlaybackMode.Playing -> {
                val span = written ?: return lastReportedPosUs ?: 0L
                val playedFrames = estimatePlayedFrames(current, span, sample, nowNs)
                clampMonotonic(span.framesToPositionUs(playedFrames, durationUs))
            }
            PlaybackMode.Idle, PlaybackMode.Paused -> lastReportedPosUs ?: 0L
        }
    }

    private fun estimatePlayedFrames(
        playing: PlaybackMode.Playing,
        span: WrittenSpan,
        sample: AudioTrackSample?,
        nowNs: Long,
    ): Double {
        if (sample != null) {
            playing.lastSampleNanoTime = nowNs
            val rawHead = sample.rawHead
            if (lastRawHead - rawHead > 0x8000_0000L) {
                headWrapCount++
            }
            if (rawHead >= lastRawHead || lastRawHead - rawHead > 0x8000_0000L) {
                lastRawHead = rawHead
            }
            val unwrappedHead = (headWrapCount shl 32) + lastRawHead
            lastUnwrappedHead = unwrappedHead

            when (val head = playing.headSync) {
                is HeadSync.WaitingForAdvance -> {
                    if (unwrappedHead > head.baselineFrames) {
                        playing.headSync = HeadSync.Anchored(unwrappedHead, nowNs)
                    }
                }
                HeadSync.Unanchored -> {
                    if (unwrappedHead > 0L) {
                        playing.headSync = HeadSync.Anchored(unwrappedHead, nowNs)
                    }
                }
                is HeadSync.Anchored -> {
                    if (unwrappedHead > head.frames) {
                        playing.headSync = HeadSync.Anchored(unwrappedHead, nowNs)
                    }
                }
            }

            if (sample.hasTimestamp) {
                val tsNano = sample.tsNanoTime
                val tsRawFrames = sample.tsFramePosition
                val maxDriftFrames = span.sampleRate.toLong() * 5L
                if (tsNano > 0L &&
                    tsNano >= playing.playEpochNanoTime &&
                    tsRawFrames >= 0L &&
                    Math.abs(nowNs - tsNano) <= MAX_TIMESTAMP_OFFSET_NS
                ) {
                    var unwrappedTs = tsRawFrames
                    if (headWrapCount > 0L && unwrappedTs < 0x1_0000_0000L) {
                        val lifted = (headWrapCount shl 32) + unwrappedTs
                        if (Math.abs(lifted - unwrappedHead) < Math.abs(unwrappedTs - unwrappedHead)) {
                            unwrappedTs = lifted
                        }
                    }
                    val stuckZero = unwrappedTs == 0L &&
                        tsNano <= nowNs &&
                        unwrappedHead > (span.sampleRate / 4).toLong()
                    val frozenFrame = playing.lastRawTsFramePosition >= 0L &&
                        unwrappedTs == playing.lastRawTsFramePosition &&
                        tsNano - playing.lastRawTsNanoTime > MAX_FROZEN_TS_NS
                    if (!stuckZero &&
                        !frozenFrame &&
                        unwrappedTs <= span.framesWritten + maxDriftFrames &&
                        Math.abs(unwrappedTs - unwrappedHead) <= maxDriftFrames
                    ) {
                        if (unwrappedTs != playing.lastRawTsFramePosition || playing.tsAnchor == null) {
                            playing.lastRawTsFramePosition = unwrappedTs
                            playing.lastRawTsNanoTime = tsNano
                            playing.tsAnchor = TsAnchor(unwrappedTs.toDouble(), tsNano)
                        }
                        if (playing.headSync is HeadSync.WaitingForAdvance && unwrappedHead > 0L) {
                            playing.headSync = HeadSync.Anchored(unwrappedHead, nowNs)
                        }
                    } else if (stuckZero || frozenFrame) {
                        playing.tsAnchor = null
                    }
                }
            }
        }

        val ts = playing.tsAnchor
        if (ts != null && (nowNs - ts.nanoTime) <= MAX_TS_STALE_NS) {
            val deltaNs = (nowNs - ts.nanoTime).coerceIn(-MAX_TIMESTAMP_OFFSET_NS, MAX_TS_STALE_NS)
            return ts.frames +
                (deltaNs.toDouble() * span.sampleRate.toDouble() * speed.toDouble()) / 1_000_000_000.0
        }
        return when (val head = playing.headSync) {
            is HeadSync.Anchored -> {
                val deltaNs = (nowNs - head.nanoTime).coerceIn(0L, MAX_HEAD_INTERP_NS)
                head.frames.toDouble() +
                    (deltaNs.toDouble() * span.sampleRate.toDouble() * speed.toDouble()) / 1_000_000_000.0
            }
            is HeadSync.WaitingForAdvance -> head.baselineFrames.toDouble()
            HeadSync.Unanchored -> lastUnwrappedHead.toDouble()
        }
    }

    private fun clampMonotonic(posUs: Long): Long {
        val prev = lastReportedPosUs
        val result = if (prev != null && posUs < prev) prev else posUs
        lastReportedPosUs = result
        return result
    }

    companion object {
        internal const val INITIAL_POLL_INTERVAL_NS = 10_000_000L
        internal const val PLAYHEAD_POLL_INTERVAL_NS = 30_000_000L
        private const val MAX_TIMESTAMP_OFFSET_NS = 5_000_000_000L
        private const val MAX_TS_STALE_NS = 1_500_000_000L
        private const val MAX_FROZEN_TS_NS = 500_000_000L
        private const val MAX_HEAD_INTERP_NS = 200_000_000L

        private fun sanitizeSpeed(value: Float): Float =
            if (value.isFinite()) value.coerceIn(0.25f, 4f) else 1f
    }
}
