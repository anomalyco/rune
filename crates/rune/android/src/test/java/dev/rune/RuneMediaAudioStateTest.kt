package dev.rune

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

private fun testFocusClassification() {
    assertEq(classifyAudioFocusResult(1, 1), AudioFocusOutcome.GRANTED, "granted")
    assertEq(classifyAudioFocusResult(0, 1), AudioFocusOutcome.REFUSED, "failed")
    assertEq(classifyAudioFocusResult(2, 1), AudioFocusOutcome.REFUSED, "delayed without opt-in")
}

private fun testClockTracksHeardPositionSmoothlyAcrossBurstWrites() {
    val clock = RuneAudioClock()
    val t0 = 1_000_000_000L
    clock.reset(0L, t0)
    // Simulate writing 200 ms (9600 frames at 48 kHz) in a single burst of 10 x 20 ms packets.
    for (i in 0 until 10) {
        clock.onFramesWritten(i * 20_000L, 960L, 48_000)
    }
    assertEq(clock.framesWritten, 9_600L, "framesWritten")
    assertEq(clock.lastWrittenEndUs, 200_000L, "lastWrittenEndUs")

    // Only 10 ms (480 frames) has been presented at t0 + 10 ms: must NOT jump to 180-200 ms.
    val p1 = clock.samplePositionUs(
        nowNanoTime = t0 + 10_000_000L,
        playing = true,
        speed = 1f,
        durationUs = 40_000_000L,
        hasTimestamp = true,
        timestampFramePosition = 480L,
        timestampNanoTime = t0 + 10_000_000L,
        rawPlaybackHeadFrames = 960L,
    )
    assertEq(p1, 10_000L, "heard position at 10 ms")

    // 1 ms later with the same timestamp: advances smoothly by 1 ms.
    val p2 = clock.samplePositionUs(
        nowNanoTime = t0 + 11_000_000L,
        playing = true,
        speed = 1f,
        durationUs = 40_000_000L,
        hasTimestamp = true,
        timestampFramePosition = 480L,
        timestampNanoTime = t0 + 10_000_000L,
        rawPlaybackHeadFrames = 960L,
    )
    assertEq(p2, 11_000L, "interpolated position at 11 ms")

    // At 2x speed, 10 ms of wall time advances 20 ms of media from the timestamp.
    val p3 = clock.samplePositionUs(
        nowNanoTime = t0 + 20_000_000L,
        playing = true,
        speed = 2f,
        durationUs = 40_000_000L,
        hasTimestamp = true,
        timestampFramePosition = 480L,
        timestampNanoTime = t0 + 10_000_000L,
        rawPlaybackHeadFrames = 1_440L,
    )
    assertEq(p3, 30_000L, "interpolated position at 2x speed")

    // Never extrapolates past the last written frame.
    val p4 = clock.samplePositionUs(
        nowNanoTime = t0 + 500_000_000L,
        playing = true,
        speed = 1f,
        durationUs = 40_000_000L,
        hasTimestamp = true,
        timestampFramePosition = 480L,
        timestampNanoTime = t0 + 10_000_000L,
        rawPlaybackHeadFrames = 9_600L,
    )
    assertEq(p4, 200_000L, "clamped to lastWrittenEndUs")
}

private fun testClockRejectsStalePreFlushSamplesAndFallsBackToHead() {
    val clock = RuneAudioClock()
    val t0 = 5_000_000_000L
    clock.reset(10_000_000L, t0)
    // Write 40 ms (1920 frames) starting at 10.0 s after seek/flush.
    clock.onFramesWritten(10_000_000L, 1_920L, 48_000)

    // Stale pre-flush timestamp (before resetNanoTime) and stale head (> framesWritten) are ignored.
    val stale = clock.samplePositionUs(
        nowNanoTime = t0 + 5_000_000L,
        playing = true,
        speed = 1f,
        durationUs = 40_000_000L,
        hasTimestamp = true,
        timestampFramePosition = 900L,
        timestampNanoTime = t0 - 1_000_000L,
        rawPlaybackHeadFrames = 500_000L,
    )
    assertEq(stale, 10_000_000L, "stale pre-flush values stay at seek target")

    // Fallback to playbackHeadPosition when timestamp is unavailable, then smooth extrapolation.
    val h1 = clock.samplePositionUs(
        nowNanoTime = t0 + 10_000_000L,
        playing = true,
        speed = 1f,
        durationUs = 40_000_000L,
        hasTimestamp = false,
        timestampFramePosition = 0L,
        timestampNanoTime = 0L,
        rawPlaybackHeadFrames = 480L,
    )
    assertEq(h1, 10_010_000L, "head fallback at 480 frames")

    val h2 = clock.samplePositionUs(
        nowNanoTime = t0 + 15_000_000L,
        playing = true,
        speed = 1f,
        durationUs = 40_000_000L,
        hasTimestamp = false,
        timestampFramePosition = 0L,
        timestampNanoTime = 0L,
        rawPlaybackHeadFrames = 480L,
    )
    assertEq(h2, 10_015_000L, "head fallback extrapolated +5 ms")

    // When getTimestamp later arrives slightly behind head (output latency), stay monotonic.
    val h3 = clock.samplePositionUs(
        nowNanoTime = t0 + 16_000_000L,
        playing = true,
        speed = 1f,
        durationUs = 40_000_000L,
        hasTimestamp = true,
        timestampFramePosition = 240L,
        timestampNanoTime = t0 + 16_000_000L,
        rawPlaybackHeadFrames = 720L,
    )
    assertEq(h3, 10_015_000L, "monotonic when timestamp lags head")

    // While paused, no extrapolation occurs.
    val paused = clock.samplePositionUs(
        nowNanoTime = t0 + 100_000_000L,
        playing = false,
        speed = 1f,
        durationUs = 40_000_000L,
        hasTimestamp = true,
        timestampFramePosition = 240L,
        timestampNanoTime = t0 + 16_000_000L,
        rawPlaybackHeadFrames = 720L,
    )
    assertEq(paused, 10_015_000L, "paused does not extrapolate")
}

private fun testBufferingStarvationDetection() {
    val clock = RuneAudioClock()
    clock.reset(0L, 0L)
    assertEq(clock.remainingFrames(0L), 0L, "empty clock has 0 remaining")
    assertEq(clock.remainingMillis(0L, 1f), 0L, "empty clock has 0 ms")

    clock.onFramesWritten(0L, 4_800L, 48_000) // 100 ms
    assertEq(clock.remainingFrames(2_400L), 2_400L, "half remaining")
    assertEq(clock.remainingMillis(2_400L, 1f), 50L, "50 ms at 1x")
    assertEq(clock.remainingMillis(2_400L, 2f), 25L, "25 ms at 2x")

    assertTrue(!shouldReportBuffering(true, 2_400L, -1L)) { "first check with audio buffered is not buffering" }
    assertTrue(!shouldReportBuffering(true, 1_200L, 2_400L)) { "draining audio is not buffering" }
    assertTrue(shouldReportBuffering(true, 0L, 1_200L)) { "drained audio is buffering" }
    assertTrue(shouldReportBuffering(true, 1_200L, 1_200L)) { "stalled playback head is buffering" }
    assertTrue(shouldReportBuffering(false, 999L, -1L)) { "video-only stalled read is buffering" }
}

fun main() {
    testFocusClassification()
    testClockTracksHeardPositionSmoothlyAcrossBurstWrites()
    testClockRejectsStalePreFlushSamplesAndFallsBackToHead()
    testBufferingStarvationDetection()
    println("RuneMediaAudioStateTest: all 4 tests passed")
}
