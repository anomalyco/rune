package dev.rune

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.media.MediaMetadata
import android.media.session.MediaSession
import android.media.session.PlaybackState
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference

/**
 * AndroidX-free wrapper around [android.media.session.MediaSession] (API 21+) driven by Rune's
 * `MediaSession` JNI bridge.
 *
 * Apps that need uninterrupted background playback own their foreground `mediaPlayback` service
 * and `MediaStyle` notification, and can read the current session token via [activeToken].
 * Re-post that notification after updating metadata for a track change so the shade refreshes.
 */
class RuneMediaSession private constructor(
    context: Context,
    tag: String,
    private val callbackHandle: Long,
) {
    private class CustomActionSpec(
        val actionKey: String,
        val label: String,
        val iconResId: Int,
    )

    private val lock = Any()
    private val closed = AtomicBoolean(false)
    private val appContext = context.applicationContext
    private val mainHandler = Handler(Looper.getMainLooper())
    private val mediaSession = MediaSession(appContext, tag)
    private var hasPlayback = false
    private var lastPbState = PlaybackState.STATE_STOPPED
    private var lastPositionMs = 0L
    private var lastEffectiveSpeed = 0f
    private var lastUpdateElapsedMs = 0L
    private var lastActionsMask = 0
    private var reservePrevious = false
    private var reserveNext = false
    private var customActionSpecs: List<CustomActionSpec> = emptyList()
    private var customActions: List<PlaybackState.CustomAction> = emptyList()

    init {
        mediaSession.setCallback(
            object : MediaSession.Callback() {
                override fun onPlay() = dispatch(CMD_PLAY, 0L)
                override fun onPause() = dispatch(CMD_PAUSE, 0L)
                override fun onStop() = dispatch(CMD_STOP, 0L)
                override fun onSkipToNext() = dispatch(CMD_NEXT, 0L)
                override fun onSkipToPrevious() = dispatch(CMD_PREVIOUS, 0L)
                override fun onSeekTo(pos: Long) = dispatch(CMD_SEEK_TO, pos.coerceAtLeast(0L))
                override fun onFastForward() = dispatch(CMD_SKIP_FORWARD, 0L)
                override fun onRewind() = dispatch(CMD_SKIP_BACKWARD, 0L)
                override fun onCustomAction(action: String, extras: Bundle?) {
                    if (!action.startsWith(CUSTOM_ACTION_PREFIX)) return
                    val id = action.removePrefix(CUSTOM_ACTION_PREFIX).toLongOrNull() ?: return
                    if (id < 0L || id > 0xFFFF_FFFFL) return
                    dispatch(CMD_CUSTOM, id)
                }
            },
            mainHandler,
        )
        activeTokenRef.set(mediaSession.sessionToken)
    }

    private fun dispatch(commandCode: Int, valueMs: Long) {
        if (!closed.get()) {
            nativeOnCommand(callbackHandle, commandCode, valueMs)
        }
    }

    fun updateMetadata(
        present: Boolean,
        title: String?,
        artist: String?,
        album: String?,
        albumArtist: String?,
        durationMs: Long,
        trackNumber: Int,
        artUri: String?,
        artBytes: ByteArray?,
    ) {
        synchronized(lock) {
            if (closed.get()) return
            if (!present) {
                mediaSession.setMetadata(null)
                return
            }
            val builder = MediaMetadata.Builder()
            if (title != null) builder.putString(MediaMetadata.METADATA_KEY_TITLE, title)
            if (artist != null) builder.putString(MediaMetadata.METADATA_KEY_ARTIST, artist)
            if (album != null) builder.putString(MediaMetadata.METADATA_KEY_ALBUM, album)
            if (albumArtist != null) {
                builder.putString(MediaMetadata.METADATA_KEY_ALBUM_ARTIST, albumArtist)
            }
            if (durationMs >= 0L) {
                builder.putLong(MediaMetadata.METADATA_KEY_DURATION, durationMs)
            }
            if (trackNumber > 0) {
                builder.putLong(MediaMetadata.METADATA_KEY_TRACK_NUMBER, trackNumber.toLong())
            }
            if (!artUri.isNullOrEmpty()) {
                builder.putString(MediaMetadata.METADATA_KEY_ALBUM_ART_URI, artUri)
            }
            if (artBytes != null && artBytes.isNotEmpty() && artBytes.size <= MAX_ARTWORK_BYTES) {
                val bitmap = decodeBoundedBitmap(artBytes)
                if (bitmap != null) {
                    builder.putBitmap(MediaMetadata.METADATA_KEY_ALBUM_ART, bitmap)
                }
            }
            mediaSession.setMetadata(builder.build())
        }
    }

    fun updatePlayback(stateCode: Int, positionMs: Long, speed: Float, actionsMask: Int) {
        synchronized(lock) {
            if (closed.get()) return
            // Report buffering as STATE_PLAYING at speed 0 so Android keeps the pause button and
            // routes play/pause and headset presses to onPause() while freezing the progress clock.
            val pbState = when (stateCode) {
                STATE_PLAYING, STATE_BUFFERING -> PlaybackState.STATE_PLAYING
                STATE_PAUSED -> PlaybackState.STATE_PAUSED
                else -> PlaybackState.STATE_STOPPED
            }
            val effectiveSpeed = if (stateCode == STATE_PLAYING && speed.isFinite() && speed > 0f) {
                speed
            } else {
                0f
            }
            lastPbState = pbState
            lastPositionMs = positionMs.coerceAtLeast(0L)
            lastEffectiveSpeed = effectiveSpeed
            lastUpdateElapsedMs = SystemClock.elapsedRealtime()
            lastActionsMask = actionsMask
            hasPlayback = true
            publishPlaybackStateLocked()
        }
    }

    @Suppress("DiscouragedApi")
    fun updateCustomActions(
        ids: IntArray,
        labels: Array<String>,
        iconNames: Array<String>,
        iconResIds: IntArray,
    ) {
        synchronized(lock) {
            if (closed.get()) return
            val count = minOf(ids.size, labels.size, iconNames.size, iconResIds.size)
            val resolved = ArrayList<CustomActionSpec>(count)
            val resources = appContext.resources
            val pkg = appContext.packageName
            for (i in 0 until count) {
                val label = labels[i]
                if (label.isEmpty()) continue
                val resId = if (iconResIds[i] != 0) {
                    iconResIds[i]
                } else {
                    val name = iconNames[i]
                    if (name.isEmpty()) 0 else resources.getIdentifier(name, "drawable", pkg)
                }
                if (resId == 0) continue
                val unsignedId = ids[i].toLong() and 0xFFFF_FFFFL
                val actionKey = "$CUSTOM_ACTION_PREFIX$unsignedId"
                resolved.add(CustomActionSpec(actionKey, label, resId))
            }
            customActionSpecs = resolved
            rebuildCustomActionsLocked()
            if (hasPlayback) {
                publishPlaybackStateLocked()
            }
        }
    }

    fun updateReservedSlots(reservePrevious: Boolean, reserveNext: Boolean) {
        synchronized(lock) {
            if (closed.get()) return
            this.reservePrevious = reservePrevious
            this.reserveNext = reserveNext
            val extras = Bundle(2)
            extras.putBoolean(EXTRA_RESERVE_PREVIOUS, reservePrevious)
            extras.putBoolean(EXTRA_RESERVE_NEXT, reserveNext)
            mediaSession.setExtras(extras)
            rebuildCustomActionsLocked()
            if (hasPlayback) {
                publishPlaybackStateLocked()
            }
        }
    }

    private fun rebuildCustomActionsLocked() {
        if (customActionSpecs.isEmpty()) {
            customActions = emptyList()
            return
        }
        val built = ArrayList<PlaybackState.CustomAction>(customActionSpecs.size)
        for (spec in customActionSpecs) {
            // Android SystemUI's MediaTimeoutListener ignores a PlaybackState update when
            // isPlaying(), actions, and customActions (including each custom action's extras)
            // all compare equal to the previous state. Mirror the reservation flags onto each
            // CustomAction's extras so toggling reserved slots alone triggers a panel refresh.
            val extras = Bundle(2)
            extras.putBoolean(EXTRA_RESERVE_PREVIOUS, reservePrevious)
            extras.putBoolean(EXTRA_RESERVE_NEXT, reserveNext)
            built.add(
                PlaybackState.CustomAction.Builder(spec.actionKey, spec.label, spec.iconResId)
                    .setExtras(extras)
                    .build(),
            )
        }
        customActions = built
    }

    private fun publishPlaybackStateLocked() {
        val builder = PlaybackState.Builder()
            .setActions(mapActions(lastActionsMask))
            .setState(lastPbState, lastPositionMs, lastEffectiveSpeed, lastUpdateElapsedMs)
        for (custom in customActions) {
            builder.addCustomAction(custom)
        }
        mediaSession.setPlaybackState(builder.build())
        mediaSession.isActive = lastPbState != PlaybackState.STATE_STOPPED
    }

    fun close() {
        synchronized(lock) {
            if (!closed.compareAndSet(false, true)) return
            activeTokenRef.compareAndSet(mediaSession.sessionToken, null)
            mediaSession.isActive = false
            mediaSession.setCallback(null)
            mediaSession.release()
        }
    }

    companion object {
        private const val MAX_ARTWORK_BYTES = 16 * 1024 * 1024
        private const val MAX_ARTWORK_SIDE = 1024

        private const val STATE_PLAYING = 1
        private const val STATE_PAUSED = 2
        private const val STATE_BUFFERING = 3

        private const val CMD_PLAY = 0
        private const val CMD_PAUSE = 1
        private const val CMD_STOP = 3
        private const val CMD_NEXT = 4
        private const val CMD_PREVIOUS = 5
        private const val CMD_SEEK_TO = 6
        private const val CMD_SKIP_FORWARD = 7
        private const val CMD_SKIP_BACKWARD = 8
        private const val CMD_CUSTOM = 9
        private const val CUSTOM_ACTION_PREFIX = "dev.rune.action."
        private const val EXTRA_RESERVE_PREVIOUS =
            "android.media.playback.ALWAYS_RESERVE_SPACE_FOR.ACTION_SKIP_TO_PREVIOUS"
        private const val EXTRA_RESERVE_NEXT =
            "android.media.playback.ALWAYS_RESERVE_SPACE_FOR.ACTION_SKIP_TO_NEXT"

        private const val BIT_PLAY = 1 shl 0
        private const val BIT_PAUSE = 1 shl 1
        private const val BIT_TOGGLE = 1 shl 2
        private const val BIT_STOP = 1 shl 3
        private const val BIT_NEXT = 1 shl 4
        private const val BIT_PREVIOUS = 1 shl 5
        private const val BIT_SEEK_TO = 1 shl 6
        private const val BIT_SKIP_FORWARD = 1 shl 7
        private const val BIT_SKIP_BACKWARD = 1 shl 8

        private val activeTokenRef = AtomicReference<MediaSession.Token?>(null)

        @JvmStatic
        fun activeToken(): MediaSession.Token? = activeTokenRef.get()

        @JvmStatic
        fun open(context: Context, tag: String, callbackHandle: Long): RuneMediaSession {
            val safeTag = tag.ifEmpty { "rune" }
            return RuneMediaSession(context, safeTag, callbackHandle)
        }

        private fun mapActions(mask: Int): Long {
            var actions = 0L
            if ((mask and BIT_PLAY) != 0) actions = actions or PlaybackState.ACTION_PLAY
            if ((mask and BIT_PAUSE) != 0) actions = actions or PlaybackState.ACTION_PAUSE
            if ((mask and BIT_TOGGLE) != 0) actions = actions or PlaybackState.ACTION_PLAY_PAUSE
            if ((mask and BIT_STOP) != 0) actions = actions or PlaybackState.ACTION_STOP
            if ((mask and BIT_NEXT) != 0) actions = actions or PlaybackState.ACTION_SKIP_TO_NEXT
            if ((mask and BIT_PREVIOUS) != 0) actions = actions or PlaybackState.ACTION_SKIP_TO_PREVIOUS
            if ((mask and BIT_SEEK_TO) != 0) actions = actions or PlaybackState.ACTION_SEEK_TO
            if ((mask and BIT_SKIP_FORWARD) != 0) actions = actions or PlaybackState.ACTION_FAST_FORWARD
            if ((mask and BIT_SKIP_BACKWARD) != 0) actions = actions or PlaybackState.ACTION_REWIND
            return actions
        }

        private fun decodeBoundedBitmap(bytes: ByteArray): Bitmap? {
            val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
            val width = bounds.outWidth
            val height = bounds.outHeight
            if (width <= 0 || height <= 0) return null
            var sample = 1
            while (width / sample > MAX_ARTWORK_SIDE || height / sample > MAX_ARTWORK_SIDE) {
                sample *= 2
            }
            val opts = BitmapFactory.Options().apply { inSampleSize = sample }
            return BitmapFactory.decodeByteArray(bytes, 0, bytes.size, opts)
        }

        @JvmStatic
        private external fun nativeOnCommand(handle: Long, commandCode: Int, valueMs: Long)
    }
}
