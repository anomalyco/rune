package dev.rune

import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference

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

private class FakeAudioTrack(
    private val onApply: ((Float) -> Unit)? = null,
    private val onRelease: (() -> Unit)? = null,
) {
    val released = AtomicBoolean(false)
    val releaseCount = AtomicInteger(0)
    val inFlightApplies = AtomicInteger(0)
    val maxConcurrentApplies = AtomicInteger(0)
    val applyAfterOrDuringRelease = AtomicInteger(0)
    val applyCount = AtomicInteger(0)
    val lastGain = AtomicReference<Float?>(null)

    fun setVolume(gain: Float) {
        val active = inFlightApplies.incrementAndGet()
        maxConcurrentApplies.accumulateAndGet(active) { cur, next -> maxOf(cur, next) }
        try {
            if (released.get()) {
                applyAfterOrDuringRelease.incrementAndGet()
            }
            onApply?.invoke(gain)
            if (released.get()) {
                applyAfterOrDuringRelease.incrementAndGet()
            }
            lastGain.set(gain)
            applyCount.incrementAndGet()
        } finally {
            inFlightApplies.decrementAndGet()
        }
    }

    fun release() {
        if (inFlightApplies.get() > 0) {
            applyAfterOrDuringRelease.incrementAndGet()
        }
        released.set(true)
        releaseCount.incrementAndGet()
        onRelease?.invoke()
    }
}

private fun testEffectiveGainSanitization() {
    assertEq(sanitizeAudioVolume(Float.NaN), 0f, "NaN volume")
    assertEq(sanitizeAudioVolume(Float.POSITIVE_INFINITY), 0f, "+Inf volume")
    assertEq(sanitizeAudioVolume(-0.5f), 0f, "negative volume")
    assertEq(sanitizeAudioVolume(1.5f), 1f, "oversized volume")
    assertEq(sanitizeAudioVolume(0.25f), 0.25f, "valid volume")

    assertEq(computeEffectiveGain(muted = true, volume = 1f, duckFactor = 1f), 0f, "muted is silent")
    assertEq(computeEffectiveGain(muted = false, volume = 0.5f, duckFactor = 0.2f), 0.1f, "ducked gain")
    assertEq(computeEffectiveGain(muted = false, volume = Float.NaN, duckFactor = 1f), 0f, "NaN volume gain")
    assertEq(computeEffectiveGain(muted = false, volume = 0.5f, duckFactor = Float.NaN), 0.5f, "NaN duck defaults to 1")
    assertEq(computeEffectiveGain(muted = false, volume = 2f, duckFactor = 2f), 1f, "clamped to 1")
}

private fun testTrackSlotAppliesGainImmediatelyAndAcrossReplacement() {
    val slot = RuneAudioTrackSlot<FakeAudioTrack>(
        initialMuted = false,
        initialVolume = 0f,
        applyGain = { track, gain -> track.setVolume(gain) },
        releaseTrack = { track -> track.release() },
    )

    // Volume set before the track exists is applied as soon as the track is installed.
    slot.setVolume(0.4f)
    val t1 = FakeAudioTrack()
    assertTrue(slot.replace(t1) === t1) { "t1 installed" }
    assertEq(t1.lastGain.get(), 0.4f, "t1 initial gain")

    // Subsequent volume, mute, and duck changes hit the active track immediately.
    slot.setVolume(1f)
    assertEq(t1.lastGain.get(), 1f, "t1 immediate volume 1")

    slot.setMuted(true)
    assertEq(t1.lastGain.get(), 0f, "t1 immediate mute")

    slot.setVolume(0.75f)
    assertEq(t1.lastGain.get(), 0f, "t1 stays silent while muted")

    slot.setMuted(false)
    assertEq(t1.lastGain.get(), 0.75f, "t1 immediate unmute restores volume")

    slot.setDuckFactor(0.2f)
    assertEq(t1.lastGain.get(), 0.75f * 0.2f, "t1 immediate duck")

    slot.setDuckFactor(1f)
    assertEq(t1.lastGain.get(), 0.75f, "t1 immediate unduck")

    // Replacing the track releases t1 once, seeds t2 with the latest gain, and stops touching t1.
    val t1AppliesBeforeReplace = t1.applyCount.get()
    val t2 = FakeAudioTrack()
    assertTrue(slot.replace(t2) === t2) { "t2 installed" }
    assertEq(t1.releaseCount.get(), 1, "t1 released once")
    assertEq(t2.lastGain.get(), 0.75f, "t2 seeded with latest gain")

    slot.setVolume(0.25f)
    assertEq(t2.lastGain.get(), 0.25f, "t2 updated")
    assertEq(t1.applyCount.get(), t1AppliesBeforeReplace, "t1 untouched after replacement")

    // Clearing via replace(null) releases t2 once and leaves no snapshot.
    assertEq(slot.replace(null), null, "replace(null) returns null")
    assertEq(t2.releaseCount.get(), 1, "t2 released once")
    assertEq(slot.snapshot(), null, "snapshot cleared")

    // Detaching for close is idempotent, blocks further gain updates, and rejects later tracks.
    val t3 = FakeAudioTrack()
    assertTrue(slot.replace(t3) === t3) { "t3 installed" }
    assertEq(t3.lastGain.get(), 0.25f, "t3 seeded with latest gain")
    val t3Applies = t3.applyCount.get()
    assertTrue(slot.detachForRelease() === t3) { "detach returns t3" }
    assertEq(slot.detachForRelease(), null, "second detach returns null")
    assertEq(slot.snapshot(), null, "snapshot null after detach")
    t3.release()

    slot.setVolume(1f)
    slot.setMuted(true)
    slot.setDuckFactor(0.2f)
    slot.syncGain()
    assertEq(t3.applyCount.get(), t3Applies, "t3 untouched after detach")
    assertEq(t3.applyAfterOrDuringRelease.get(), 0, "no apply after release")

    val t4 = FakeAudioTrack()
    assertEq(slot.replace(t4), null, "replace after detach rejected")
    assertEq(t4.releaseCount.get(), 1, "rejected t4 released once")
    assertEq(t4.applyCount.get(), 0, "rejected t4 never received gain")
}

private fun testTrackSlotAppliesGainWhileWorkerWriteBlocks() {
    val slot = RuneAudioTrackSlot<FakeAudioTrack>(
        initialMuted = false,
        initialVolume = 0f,
        applyGain = { track, gain -> track.setVolume(gain) },
        releaseTrack = { track -> track.release() },
    )
    val track = FakeAudioTrack()
    slot.replace(track)

    val writeStarted = CountDownLatch(1)
    val finishWrite = CountDownLatch(1)
    val worker = Thread {
        // Mirrors RuneMediaPlayer's blocking AudioTrack.write, which runs outside the slot lock.
        writeStarted.countDown()
        finishWrite.await(5, TimeUnit.SECONDS)
        slot.syncGain()
    }
    worker.start()
    try {
        assertTrue(writeStarted.await(5, TimeUnit.SECONDS)) { "worker entered blocked write" }
        slot.setVolume(1f)
        assertEq(track.lastGain.get(), 1f, "volume applied while worker write is blocked")
        slot.setMuted(true)
        assertEq(track.lastGain.get(), 0f, "mute applied while worker write is blocked")
        slot.setMuted(false)
        assertEq(track.lastGain.get(), 1f, "unmute applied while worker write is blocked")
    } finally {
        finishWrite.countDown()
        worker.join(5_000L)
    }
    assertTrue(!worker.isAlive) { "worker finished" }
    assertEq(track.lastGain.get(), 1f, "worker syncGain preserves latest gain")
}

private fun testTrackSlotSerializesGainAgainstReplaceAndRelease() {
    val enteredApply = CountDownLatch(1)
    val allowFinishApply = CountDownLatch(1)
    val t1Released = CountDownLatch(1)
    val pauseNextApply = AtomicBoolean(false)

    val t1 = FakeAudioTrack(
        onApply = {
            if (pauseNextApply.compareAndSet(true, false)) {
                enteredApply.countDown()
                allowFinishApply.await(5, TimeUnit.SECONDS)
            }
        },
        onRelease = { t1Released.countDown() },
    )
    val t2 = FakeAudioTrack()
    val slot = RuneAudioTrackSlot<FakeAudioTrack>(
        initialMuted = false,
        initialVolume = 0f,
        applyGain = { track, gain -> track.setVolume(gain) },
        releaseTrack = { track -> track.release() },
    )
    slot.replace(t1)

    pauseNextApply.set(true)
    val setter = Thread { slot.setVolume(0.8f) }
    val replacer = Thread { slot.replace(t2) }
    setter.start()
    try {
        assertTrue(enteredApply.await(5, TimeUnit.SECONDS)) { "setter entered applyGain" }
        replacer.start()
        assertTrue(!t1Released.await(25, TimeUnit.MILLISECONDS)) {
            "t1 must not be released while applyGain is in flight"
        }
        assertTrue(!t1.released.get()) { "t1 still alive during applyGain" }
    } finally {
        allowFinishApply.countDown()
        setter.join(5_000L)
        if (replacer.state != Thread.State.NEW) {
            replacer.join(5_000L)
        }
    }
    assertTrue(!setter.isAlive && !replacer.isAlive) { "threads joined" }
    assertEq(t1.releaseCount.get(), 1, "t1 released once after applyGain finished")
    assertEq(t1.applyAfterOrDuringRelease.get(), 0, "t1 never touched during/after release")
    assertEq(t2.lastGain.get(), 0.8f, "t2 inherited gain from in-flight setter")

    // Concurrent stress check: no use-after-release, no double release, no stale final gain.
    val allTracks = java.util.Collections.synchronizedList(mutableListOf<FakeAudioTrack>())
    val stressSlot = RuneAudioTrackSlot<FakeAudioTrack>(
        initialMuted = false,
        initialVolume = 0f,
        applyGain = { track, gain -> track.setVolume(gain) },
        releaseTrack = { track -> track.release() },
    )
    val initial = FakeAudioTrack().also { allTracks.add(it) }
    stressSlot.replace(initial)

    val startGate = CountDownLatch(1)
    val volumeWriter = Thread {
        startGate.await(5, TimeUnit.SECONDS)
        for (i in 0 until 200) {
            stressSlot.setVolume((i % 101) / 100f)
        }
    }
    val muteWriter = Thread {
        startGate.await(5, TimeUnit.SECONDS)
        for (i in 0 until 200) {
            stressSlot.setMuted(i % 2 == 0)
            stressSlot.syncGain()
        }
    }
    val trackReplacer = Thread {
        startGate.await(5, TimeUnit.SECONDS)
        for (i in 0 until 60) {
            val next = FakeAudioTrack().also { allTracks.add(it) }
            stressSlot.replace(next)
        }
    }
    val threads = listOf(volumeWriter, muteWriter, trackReplacer)
    threads.forEach { it.start() }
    startGate.countDown()
    threads.forEach { it.join(5_000L) }
    threads.forEach { assertTrue(!it.isAlive) { "stress thread joined" } }

    val live = stressSlot.snapshot()
    assertTrue(live != null) { "final track still installed" }
    assertEq(live?.lastGain?.get(), stressSlot.effectiveGain(), "final track matches latest gain")

    stressSlot.detachForRelease()?.release()
    for (t in allTracks) {
        assertEq(t.releaseCount.get(), 1, "every track released exactly once")
        assertEq(t.applyAfterOrDuringRelease.get(), 0, "no apply during or after release")
        assertTrue(t.maxConcurrentApplies.get() <= 1) { "applies serialized per track" }
    }
}

private fun testPairedPlaybackHelpers() {
    assertEq(resolvePairedDurationUs(6_000_000L, 10_000_000L), 10_000_000L, "longer audio wins")
    assertEq(resolvePairedDurationUs(10_000_000L, 6_000_000L), 6_000_000L, "shorter audio wins")
    assertEq(resolvePairedDurationUs(6_000_000L, 0L), 6_000_000L, "unknown audio falls back to video")
    assertEq(resolvePairedDurationUs(-1L, -1L), 0L, "negative durations clamp to 0")

    assertEq(clampPairedVideoSeekUs(8_000_000L, 6_000_000L), 6_000_000L, "clamp past shorter video")
    assertEq(clampPairedVideoSeekUs(3_000_000L, 6_000_000L), 3_000_000L, "within video duration")
    assertEq(clampPairedVideoSeekUs(8_000_000L, 0L), 8_000_000L, "unknown video duration unclamped")
    assertEq(clampPairedVideoSeekUs(-500L, 6_000_000L), 0L, "negative seek clamps to 0")

    assertTrue(!isPlaybackEnded(hasPairedAudio = true, videoEos = true, audioEos = false)) {
        "paired holds last video frame until audio ends"
    }
    assertTrue(isPlaybackEnded(hasPairedAudio = true, videoEos = false, audioEos = true)) {
        "paired ends when shorter audio ends"
    }
    assertTrue(!isPlaybackEnded(hasPairedAudio = false, videoEos = false, audioEos = true)) {
        "single-source waits for video EOS"
    }
    assertTrue(isPlaybackEnded(hasPairedAudio = false, videoEos = true, audioEos = true)) {
        "single-source ends when both finish"
    }

    assertTrue(
        shouldSampleAudioPosition(
            videoEnabled = true,
            videoLegEnded = true,
            ready = true,
            ended = false,
            seeking = false,
            hasPendingSeek = false,
            playing = true,
        ),
    ) { "paired trailing audio drives position after video EOS" }
    assertTrue(
        !shouldSampleAudioPosition(
            videoEnabled = true,
            videoLegEnded = false,
            ready = true,
            ended = false,
            seeking = false,
            hasPendingSeek = false,
            playing = true,
        ),
    ) { "active video leg keeps video PTS" }
    assertTrue(
        !shouldSampleAudioPosition(
            videoEnabled = false,
            videoLegEnded = false,
            ready = true,
            ended = false,
            seeking = true,
            hasPendingSeek = false,
            playing = true,
        ),
    ) { "do not sample audio position while seeking" }
}

private fun testAudioTrackSelectionHelpers() {
    assertEq(pickInitialAudioTrackIndex(emptyList()), -1, "empty list -> -1")
    val t1 = RuneAudioTrackEntry(1, "audio/mp4a-latm", "eng", "English", 2, isDefault = false)
    val t2 = RuneAudioTrackEntry(3, "audio/mp4a-latm", "jpn", "Japanese", 2, isDefault = true)
    assertEq(pickInitialAudioTrackIndex(listOf(t1, t2)), 3, "prefers default track")
    val t2NoDef = t2.copy(isDefault = false)
    assertEq(pickInitialAudioTrackIndex(listOf(t1, t2NoDef)), 1, "falls back to first track")

    val tracks = listOf(t1, t2)
    assertEq(
        decideAudioTrackSwitch(tracks, 3, -1, -1, 3, ready = true, hasError = false),
        AudioTrackSwitchDecision.NO_OP,
        "already active is no-op",
    )
    assertEq(
        decideAudioTrackSwitch(tracks, 3, -1, -1, 1, ready = true, hasError = false),
        AudioTrackSwitchDecision.SWITCH,
        "known different track switches",
    )
    assertEq(
        decideAudioTrackSwitch(tracks, 3, 1, -1, 3, ready = true, hasError = false),
        AudioTrackSwitchDecision.SWITCH,
        "switching back while another switch is in flight queues switch",
    )
    assertEq(
        decideAudioTrackSwitch(tracks, 3, 1, -1, 1, ready = true, hasError = false),
        AudioTrackSwitchDecision.NO_OP,
        "re-requesting in-flight track is no-op",
    )
    assertEq(
        decideAudioTrackSwitch(tracks, 3, -1, -1, 99, ready = true, hasError = false),
        AudioTrackSwitchDecision.REJECT,
        "unknown track rejected",
    )
    assertEq(
        decideAudioTrackSwitch(tracks, 3, -1, -1, 1, ready = false, hasError = false),
        AudioTrackSwitchDecision.REJECT,
        "not ready rejected",
    )
    assertEq(
        decideAudioTrackSwitch(tracks, 3, -1, -1, 1, ready = true, hasError = true),
        AudioTrackSwitchDecision.REJECT,
        "failed player rejected",
    )

    assertEq(encodeActiveAudioTrack(3, -1, -1), 3L, "settled active")
    assertEq(encodeActiveAudioTrack(3, 1, -1), ACTIVE_AUDIO_TRACK_PENDING, "switching -> pending")
    assertEq(encodeActiveAudioTrack(3, -1, 1), ACTIVE_AUDIO_TRACK_PENDING, "queued -> pending")
    assertEq(encodeActiveAudioTrack(-1, -1, -1), -1L, "no active track")
}

private fun testLiveStreamHelpers() {
    assertEq(resolveStreamDurationUs(isLiveStream = true, trackDurationUs = 42_000_000L), 0L, "live duration is unknown")
    assertEq(resolveStreamDurationUs(isLiveStream = false, trackDurationUs = 42_000_000L), 42_000_000L, "vod keeps duration")
    assertEq(resolveStreamDurationUs(isLiveStream = false, trackDurationUs = -10L), 0L, "negative vod clamps to 0")

    assertTrue(!shouldRestartOnPlayAfterEnd(isLiveStream = true, ended = true, rate = 1f)) {
        "live stream must not rewind after EOS"
    }
    assertTrue(shouldRestartOnPlayAfterEnd(isLiveStream = false, ended = true, rate = 1f)) {
        "vod rewinds on play after EOS"
    }
    assertTrue(!shouldRestartOnPlayAfterEnd(isLiveStream = false, ended = true, rate = 0f)) {
        "pause after EOS does not rewind"
    }
    assertTrue(!shouldRestartOnPlayAfterEnd(isLiveStream = false, ended = false, rate = 1f)) {
        "playing before EOS does not rewind"
    }
}

fun main() {
    testFocusClassification()
    testClockTracksHeardPositionSmoothlyAcrossBurstWrites()
    testClockRejectsStalePreFlushSamplesAndFallsBackToHead()
    testBufferingStarvationDetection()
    testEffectiveGainSanitization()
    testTrackSlotAppliesGainImmediatelyAndAcrossReplacement()
    testTrackSlotAppliesGainWhileWorkerWriteBlocks()
    testTrackSlotSerializesGainAgainstReplaceAndRelease()
    testPairedPlaybackHelpers()
    testAudioTrackSelectionHelpers()
    testLiveStreamHelpers()
    println("RuneMediaAudioStateTest: all 11 tests passed")
}
