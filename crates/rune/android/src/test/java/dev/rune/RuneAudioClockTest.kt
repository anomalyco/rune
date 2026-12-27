package dev.rune

private const val SAMPLE_RATE_44100 = 44_100
private const val AAC_CHUNK_FRAMES = 1024L
private const val NS_PER_MS = 1_000_000L

private fun assertTrue(condition: Boolean, message: () -> String) {
    if (!condition) {
        throw AssertionError(message())
    }
}

private fun <T> assertEq(actual: T, expected: T, label: String) {
    if (actual != expected) {
        throw AssertionError("$label: expected <$expected>, got <$actual>")
    }
}

private fun assertNear(actual: Long, expected: Long, tolUs: Long, label: String) {
    val diff = Math.abs(actual - expected)
    if (diff > tolUs) {
        throw AssertionError("$label: expected <$expected> +- $tolUs us, got <$actual> (diff=$diff)")
    }
}

private fun writeContiguousPackets(
    clock: AudioPlaybackClock,
    startPtsUs: Long,
    packetCount: Int,
    chunkFrames: Long = AAC_CHUNK_FRAMES,
    sampleRate: Int = SAMPLE_RATE_44100,
): Long {
    var writtenFrames = 0L
    var lastPts = startPtsUs
    for (i in 0 until packetCount) {
        val pts = startPtsUs + Math.round((writtenFrames.toDouble() * 1_000_000.0) / sampleRate.toDouble())
        clock.onFramesWritten(pts, chunkFrames, sampleRate)
        lastPts = pts
        writtenFrames += chunkFrames
    }
    return lastPts
}

private fun testReportsPlayedNotWrittenBufferedPosition() {
    val clock = AudioPlaybackClock()
    val durationUs = 10_000_000L
    val t0 = 1_000_000_000L
    clock.onPlay(1f, t0)

    // Pre-fill 8 AAC packets (~185.76 ms buffered); last packet PTS is ~162.54 ms.
    val lastWrittenPts = writeContiguousPackets(clock, startPtsUs = 0L, packetCount = 8)
    assertTrue(lastWrittenPts > 150_000L) { "last written PTS should be >150 ms, got $lastWrittenPts" }

    // Nothing played yet: must report 0 us, NOT lastWrittenPts (~162 ms).
    val atStart = clock.computePositionUs(
        AudioTrackSample(nowNs = t0, rawHead = 0L, hasTimestamp = false, tsFramePosition = 0L, tsNanoTime = 0L),
        t0,
        durationUs,
    )
    assertEq(atStart, 0L, "position before any audio plays must be 0, not written packet PTS")

    // 2205 frames played (50 ms at 44.1 kHz) while 8 packets remain buffered: must report ~50 ms.
    val t50 = t0 + 50L * NS_PER_MS
    val at50 = clock.computePositionUs(
        AudioTrackSample(nowNs = t50, rawHead = 2205L, hasTimestamp = true, tsFramePosition = 2205L, tsNanoTime = t50),
        t50,
        durationUs,
    )
    assertNear(at50, 50_000L, 100L, "played position should subtract buffered frames")
    assertTrue(at50 < lastWrittenPts - 100_000L) {
        "played position ($at50) must lag well behind written packet PTS ($lastWrittenPts)"
    }

    // Bluetooth future timestamp: frame 0 won't reach ears until +120 ms; holds at 0 until then.
    val btClock = AudioPlaybackClock()
    btClock.onPlay(1f, t0)
    writeContiguousPackets(btClock, startPtsUs = 0L, packetCount = 12)
    val btSampleEarly = AudioTrackSample(
        nowNs = t0 + 40L * NS_PER_MS,
        rawHead = 1764L,
        hasTimestamp = true,
        tsFramePosition = 0L,
        tsNanoTime = t0 + 120L * NS_PER_MS,
    )
    assertEq(
        btClock.computePositionUs(btSampleEarly, t0 + 40L * NS_PER_MS, durationUs),
        0L,
        "future presentation timestamp holds at 0 until sound reaches output",
    )
    val btAt170 = btClock.computePositionUs(null, t0 + 170L * NS_PER_MS, durationUs)
    assertNear(btAt170, 50_000L, 100L, "50 ms after Bluetooth presentation epoch reports ~50 ms")
}

private fun testSmoothProgressionBetweenPacketsWithRateLimiting() {
    // 1) Timestamp path: 8 packets buffered up front, polled every 1 ms for 150 ms.
    val tsClock = AudioPlaybackClock()
    val durationUs = 10_000_000L
    val t0 = 5_000_000_000L
    tsClock.onPlay(1f, t0)
    writeContiguousPackets(tsClock, startPtsUs = 0L, packetCount = 12)

    var prev = 0L
    var nativePolls = 0
    var maxStepUs = 0L
    var maxStallMs = 0
    var stallMs = 0
    for (ms in 0..150) {
        val nowNs = t0 + ms * NS_PER_MS
        val playedFrames = Math.round((ms.toDouble() * SAMPLE_RATE_44100.toDouble()) / 1000.0)
        // Simulate coarse 100 ms AudioFlinger head updates + periodic AudioTimestamp updates.
        val blockHead = (playedFrames / 4410L) * 4410L
        val sample = if (tsClock.needsTrackSample(nowNs)) {
            nativePolls++
            AudioTrackSample(
                nowNs = nowNs,
                rawHead = blockHead,
                hasTimestamp = true,
                tsFramePosition = playedFrames,
                tsNanoTime = nowNs,
            )
        } else {
            null
        }
        val pos = tsClock.computePositionUs(sample, nowNs, durationUs)
        assertTrue(pos >= prev) { "timestamp position moved backwards at ${ms}ms: $prev -> $pos" }
        val step = pos - prev
        if (ms > 0) {
            if (step > maxStepUs) maxStepUs = step
            if (step == 0L) stallMs++ else stallMs = 0
            if (stallMs > maxStallMs) maxStallMs = stallMs
        }
        assertNear(pos, ms * 1_000L, 1_500L, "timestamp position at ${ms}ms")
        prev = pos
    }
    assertTrue(maxStepUs <= 2_000L) { "expected <=2 ms steps with timestamp, got maxStepUs=$maxStepUs" }
    assertEq(maxStallMs, 0, "expected no stalls with timestamp")
    assertTrue(nativePolls <= 10) { "rate limiter should cap native polls over 150 ms, got $nativePolls" }

    // 2) Fallback playbackHeadPosition path (getTimestamp() == false) with coarse 100 ms head blocks.
    val headClock = AudioPlaybackClock()
    headClock.onPlay(1f, t0)
    writeContiguousPackets(headClock, startPtsUs = 0L, packetCount = 16)
    // First 100 ms block pulled at t0 -> head = 4410.
    var prevHeadPos = headClock.computePositionUs(
        AudioTrackSample(nowNs = t0, rawHead = 4410L, hasTimestamp = false, tsFramePosition = 0L, tsNanoTime = 0L),
        t0,
        durationUs,
    )
    assertNear(prevHeadPos, 100_000L, 100L, "initial head anchor at 100 ms")
    var headPolls = 1
    var headMaxStepUs = 0L
    for (ms in 1..150) {
        val nowNs = t0 + ms * NS_PER_MS
        val blockHead = 4410L + ((ms / 100) * 4410L)
        val sample = if (headClock.needsTrackSample(nowNs)) {
            headPolls++
            AudioTrackSample(nowNs = nowNs, rawHead = blockHead, hasTimestamp = false, tsFramePosition = 0L, tsNanoTime = 0L)
        } else {
            null
        }
        val pos = headClock.computePositionUs(sample, nowNs, durationUs)
        assertTrue(pos >= prevHeadPos) { "head fallback moved backwards at ${ms}ms: $prevHeadPos -> $pos" }
        val step = pos - prevHeadPos
        if (step > headMaxStepUs) headMaxStepUs = step
        prevHeadPos = pos
    }
    assertTrue(headMaxStepUs <= 2_000L) { "expected <=2 ms steps on head fallback, got $headMaxStepUs" }
    assertNear(prevHeadPos, 250_000L, 25_000L, "head fallback reached ~250 ms smoothly")
    assertTrue(headPolls <= 10) { "rate limiter should cap fallback polls, got $headPolls" }
}

private fun testResetAfterBackwardSeekClearsMonotonicClamp() {
    val clock = AudioPlaybackClock()
    val durationUs = 60_000_000L
    val t0 = 10_000_000_000L
    clock.onPlay(1f, t0)
    writeContiguousPackets(clock, startPtsUs = 30_000_000L, packetCount = 8)

    val at30 = clock.computePositionUs(
        AudioTrackSample(nowNs = t0 + 50L * NS_PER_MS, rawHead = 2205L, hasTimestamp = true, tsFramePosition = 2205L, tsNanoTime = t0 + 50L * NS_PER_MS),
        t0 + 50L * NS_PER_MS,
        durationUs,
    )
    assertNear(at30, 30_050_000L, 100L, "pre-seek position at 30.05s")

    // Seek backwards to 5.00 s: reset() must clear monotonic clamp and bump generation.
    val genBefore = clock.generation
    clock.reset()
    assertTrue(clock.generation > genBefore) { "reset() must bump generation" }
    assertTrue(!clock.canComputeLivePosition()) { "clock must not be live immediately after reset" }

    val tSeek = t0 + 100L * NS_PER_MS
    clock.onPlay(1f, tSeek)
    writeContiguousPackets(clock, startPtsUs = 5_000_000L, packetCount = 8)

    val rightAfterSeek = clock.computePositionUs(
        AudioTrackSample(nowNs = tSeek, rawHead = 0L, hasTimestamp = false, tsFramePosition = 0L, tsNanoTime = 0L),
        tSeek,
        durationUs,
    )
    assertEq(rightAfterSeek, 5_000_000L, "post-seek position must start at 5.00 s, not clamped at 30 s")

    val later = clock.computePositionUs(
        AudioTrackSample(nowNs = tSeek + 40L * NS_PER_MS, rawHead = 1764L, hasTimestamp = true, tsFramePosition = 1764L, tsNanoTime = tSeek + 40L * NS_PER_MS),
        tSeek + 40L * NS_PER_MS,
        durationUs,
    )
    assertNear(later, 5_040_000L, 100L, "post-seek advances cleanly from 5.00 s")
}

private fun testPauseFreezesAndResumeWaitsForHeadAdvance() {
    val clock = AudioPlaybackClock()
    val durationUs = 60_000_000L
    val t0 = 20_000_000_000L
    clock.onPlay(1f, t0)
    writeContiguousPackets(clock, startPtsUs = 0L, packetCount = 40) // ~928 ms buffered

    // Advance to 500 ms (22050 frames).
    val t500 = t0 + 500L * NS_PER_MS
    val beforePause = clock.computePositionUs(
        AudioTrackSample(nowNs = t500, rawHead = 22_050L, hasTimestamp = true, tsFramePosition = 22_050L, tsNanoTime = t500),
        t500,
        durationUs,
    )
    assertNear(beforePause, 500_000L, 100L, "position before pause")

    // Pause at t = 520 ms.
    val tPause = t0 + 520L * NS_PER_MS
    val pauseSnap = clock.onPause(
        AudioTrackSample(nowNs = tPause, rawHead = 22_932L, hasTimestamp = true, tsFramePosition = 22_932L, tsNanoTime = tPause),
        durationUs,
    )
    assertTrue(pauseSnap != null) { "onPause should return snapped position" }
    assertNear(pauseSnap!!, 520_000L, 100L, "pause snapshot")
    assertTrue(!clock.canComputeLivePosition()) { "paused clock is not live" }

    // While paused for 60 seconds, computePositionUs stays frozen at 520 ms.
    val tPausedLater = tPause + 60_000L * NS_PER_MS
    assertEq(clock.computePositionUs(null, tPausedLater, durationUs), pauseSnap, "paused clock stays frozen")

    // Resume after 60 seconds.
    val tResume = tPausedLater
    clock.onPlay(1f, tResume)

    // 1) Stale pre-pause AudioTimestamp (tsNanoTime < playEpochNanoTime) and unchanged rawHead must NOT jump.
    val staleSample = AudioTrackSample(
        nowNs = tResume + 15L * NS_PER_MS,
        rawHead = 22_932L,
        hasTimestamp = true,
        tsFramePosition = 22_932L,
        tsNanoTime = tPause,
    )
    val waitingPos = clock.computePositionUs(staleSample, tResume + 15L * NS_PER_MS, durationUs)
    assertNear(waitingPos, 520_000L, 100L, "resume with unchanged head and stale timestamp must not jump")

    // 2) Even 80 ms later if head still hasn't moved, WaitingForAdvance holds at 520 ms.
    val stillWaiting = clock.computePositionUs(null, tResume + 80L * NS_PER_MS, durationUs)
    assertNear(stillWaiting, 520_000L, 100L, "WaitingForAdvance must not extrapolate before head moves")

    // 3) Once head advances past baseline (22932 -> 23814, +20 ms), playback advances smoothly.
    val tMoved = tResume + 100L * NS_PER_MS
    val movedPos = clock.computePositionUs(
        AudioTrackSample(nowNs = tMoved, rawHead = 23_814L, hasTimestamp = false, tsFramePosition = 0L, tsNanoTime = 0L),
        tMoved,
        durationUs,
    )
    assertNear(movedPos, 540_000L, 100L, "advances once head moves past resume baseline")
    val interpPos = clock.computePositionUs(null, tMoved + 10L * NS_PER_MS, durationUs)
    assertNear(interpPos, 550_000L, 100L, "interpolates smoothly after head advance")
}

private fun test32BitHeadWrapAroundAndSpuriousDipGuard() {
    val clock = AudioPlaybackClock()
    val sampleRate = 48_000
    val durationUs = 0L // live / unbounded
    val t0 = 30_000_000_000L
    clock.onPlay(1f, t0)

    // Place written span just past 2^32 frames (~24.855 hours at 48 kHz).
    val nearWrapFrames = 0xFFFF_FE00L // 512 frames before 2^32
    val nearWrapPtsUs = Math.round((nearWrapFrames.toDouble() * 1_000_000.0) / sampleRate.toDouble())
    clock.onFramesWritten(ptsUs = 0L, chunkFrames = nearWrapFrames, trackSampleRate = sampleRate)
    clock.onFramesWritten(ptsUs = nearWrapPtsUs, chunkFrames = 4096L, trackSampleRate = sampleRate)

    // Sample just before wrap.
    val beforeWrap = clock.computePositionUs(
        AudioTrackSample(nowNs = t0, rawHead = nearWrapFrames, hasTimestamp = false, tsFramePosition = 0L, tsNanoTime = 0L),
        t0,
        durationUs,
    )
    assertNear(beforeWrap, nearWrapPtsUs, 50L, "position just before 32-bit wrap")

    // Head wraps past 2^32: rawHead becomes 0x600 (2048 frames after nearWrapFrames = +42.667 ms).
    val tAfterWrap = t0 + 43L * NS_PER_MS
    val afterWrap = clock.computePositionUs(
        AudioTrackSample(nowNs = tAfterWrap, rawHead = 0x0000_0600L, hasTimestamp = false, tsFramePosition = 0L, tsNanoTime = 0L),
        tAfterWrap,
        durationUs,
    )
    val expectedAfterWrap = nearWrapPtsUs + Math.round((2048.0 * 1_000_000.0) / sampleRate.toDouble())
    assertNear(afterWrap, expectedAfterWrap, 100L, "32-bit head wrap continues smoothly")

    // Separate clock: small rawHead dipping momentarily to 0 must NOT falsely add 2^32.
    val dipClock = AudioPlaybackClock()
    dipClock.onPlay(1f, t0)
    writeContiguousPackets(dipClock, startPtsUs = 0L, packetCount = 8, sampleRate = sampleRate)
    val okPos = dipClock.computePositionUs(
        AudioTrackSample(nowNs = t0, rawHead = 2400L, hasTimestamp = false, tsFramePosition = 0L, tsNanoTime = 0L),
        t0,
        durationUs,
    )
    assertNear(okPos, 50_000L, 100L, "normal position before spurious dip")
    val afterDip = dipClock.computePositionUs(
        AudioTrackSample(nowNs = t0 + 5L * NS_PER_MS, rawHead = 0L, hasTimestamp = false, tsFramePosition = 0L, tsNanoTime = 0L),
        t0 + 5L * NS_PER_MS,
        durationUs,
    )
    assertTrue(afterDip < 100_000L) { "spurious rawHead=0 dip must not falsely wrap-add 2^32, got $afterDip" }
}

private fun testDrainClampsAtWrittenEndAndDuration() {
    val t0 = 40_000_000_000L

    // 1) durationUs == 0 (untagged/live): clamps at writtenEndUs.
    val clock1 = AudioPlaybackClock()
    clock1.onPlay(1f, t0)
    writeContiguousPackets(clock1, startPtsUs = 0L, packetCount = 10) // writtenEndUs ~= 232_200 us
    val writtenEnd = clock1.writtenEndUs()
    assertNear(writtenEnd, 232_200L, 100L, "writtenEndUs of 10 AAC packets")

    val tDrain = t0 + 100L * NS_PER_MS
    val (startPos, remaining) = clock1.onDrainStart(
        AudioTrackSample(nowNs = tDrain, rawHead = 4410L, hasTimestamp = true, tsFramePosition = 4410L, tsNanoTime = tDrain),
        tDrain,
        durationUs = 0L,
    )
    assertNear(startPos, 100_000L, 100L, "drain starts at played position")
    assertEq(remaining, 10L * AAC_CHUNK_FRAMES - 4410L, "remaining frames to drain")
    assertTrue(clock1.isDraining()) { "clock should be in Draining mode" }
    assertTrue(!clock1.needsTrackSample(tDrain + 50L * NS_PER_MS)) { "draining never needs AudioTrack samples" }

    val midDrain = clock1.computePositionUs(null, tDrain + 50L * NS_PER_MS, durationUs = 0L)
    assertNear(midDrain, 150_000L, 100L, "drain advances smoothly at +50 ms")

    val pastEnd = clock1.computePositionUs(null, tDrain + 500L * NS_PER_MS, durationUs = 0L)
    assertEq(pastEnd, writtenEnd, "drain clamps at writtenEndUs when durationUs is 0")

    // 2) durationUs < writtenEndUs (e.g. trailing AAC encoder padding): clamps at durationUs.
    val clock2 = AudioPlaybackClock()
    clock2.onPlay(2f, t0) // 2x playback speed
    writeContiguousPackets(clock2, startPtsUs = 0L, packetCount = 10) // writtenEndUs ~= 232_200 us
    val declaredDurationUs = 200_000L
    clock2.onDrainStart(
        AudioTrackSample(nowNs = tDrain, rawHead = 4410L, hasTimestamp = true, tsFramePosition = 4410L, tsNanoTime = tDrain),
        tDrain,
        durationUs = declaredDurationUs,
    )
    // At 2x speed, 25 ms wall time advances 50 ms media time (100 ms -> 150 ms).
    val mid2x = clock2.computePositionUs(null, tDrain + 25L * NS_PER_MS, durationUs = declaredDurationUs)
    assertNear(mid2x, 150_000L, 100L, "drain advances at 2x speed")
    val clamped2x = clock2.computePositionUs(null, tDrain + 200L * NS_PER_MS, durationUs = declaredDurationUs)
    assertEq(clamped2x, declaredDurationUs, "drain clamps at declared durationUs")
}

private fun testSpeedChangeAndFrozenHalTimestampFallback() {
    val clock = AudioPlaybackClock()
    val durationUs = 60_000_000L
    val t0 = 50_000_000_000L
    clock.onPlay(1f, t0)
    writeContiguousPackets(clock, startPtsUs = 0L, packetCount = 50) // >1.1 s buffered

    val t100 = t0 + 100L * NS_PER_MS
    val p100 = clock.computePositionUs(
        AudioTrackSample(nowNs = t100, rawHead = 4410L, hasTimestamp = true, tsFramePosition = 4410L, tsNanoTime = t100),
        t100,
        durationUs,
    )
    assertNear(p100, 100_000L, 100L, "at 1x t=100ms")

    // Switch to 2x at t=150ms: carried anchor should be 150ms, then advance at 2x without jump.
    val t150 = t0 + 150L * NS_PER_MS
    clock.onSpeedChanged(2f, t150)
    val p150 = clock.computePositionUs(null, t150, durationUs)
    assertNear(p150, 150_000L, 100L, "continuous across speed change")
    val p175 = clock.computePositionUs(null, t150 + 25L * NS_PER_MS, durationUs)
    assertNear(p175, 200_000L, 100L, "25 ms at 2x advances 50 ms media time")

    // Frozen HAL timestamp (tsFramePosition stuck at 0 while rawHead > 0.25 s): must reject and use rawHead.
    val badHalClock = AudioPlaybackClock()
    badHalClock.onPlay(1f, t0)
    writeContiguousPackets(badHalClock, startPtsUs = 0L, packetCount = 40)
    val t400 = t0 + 400L * NS_PER_MS
    val badSample = AudioTrackSample(
        nowNs = t400,
        rawHead = 17_640L, // 400 ms played
        hasTimestamp = true,
        tsFramePosition = 0L,
        tsNanoTime = t400,
    )
    val pos = badHalClock.computePositionUs(badSample, t400, durationUs)
    assertNear(pos, 400_000L, 100L, "stuck-zero HAL timestamp falls back to playbackHeadPosition")
}

fun main() {
    testReportsPlayedNotWrittenBufferedPosition()
    testSmoothProgressionBetweenPacketsWithRateLimiting()
    testResetAfterBackwardSeekClearsMonotonicClamp()
    testPauseFreezesAndResumeWaitsForHeadAdvance()
    test32BitHeadWrapAroundAndSpuriousDipGuard()
    testDrainClampsAtWrittenEndAndDuration()
    testSpeedChangeAndFrozenHalTimestampFallback()
    println("RuneAudioClockTest: all 7 tests passed")
}
