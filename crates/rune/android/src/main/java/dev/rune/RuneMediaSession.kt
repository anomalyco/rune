package dev.rune

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.media.MediaMetadata
import android.media.session.MediaSession
import android.media.session.PlaybackState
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
 * Android's shade media panel can keep the old track until the app posts its `MediaStyle`
 * notification again, so re-post the notification (with `setOnlyAlertOnce(true)` /
 * `FLAG_ONLY_ALERT_ONCE`, and the new title and cover for Android before 11) after a track change.
 */
class RuneMediaSession private constructor(
    context: Context,
    tag: String,
    private val callbackHandle: Long,
) {
    private val lock = Any()
    private val closed = AtomicBoolean(false)
    private val mainHandler = Handler(Looper.getMainLooper())
    private val mediaSession = MediaSession(context.applicationContext, tag)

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
                // Android's media panel only resolves content://, file://, and android.resource://
                // URIs; pass remote cover art via artBytes (MediaArtwork::Bytes).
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
            val pbState = when (stateCode) {
                STATE_PLAYING -> PlaybackState.STATE_PLAYING
                STATE_PAUSED -> PlaybackState.STATE_PAUSED
                STATE_BUFFERING -> PlaybackState.STATE_BUFFERING
                else -> PlaybackState.STATE_STOPPED
            }
            val effectiveSpeed = if (pbState == PlaybackState.STATE_PLAYING && speed.isFinite() && speed > 0f) {
                speed
            } else {
                0f
            }
            val state = PlaybackState.Builder()
                .setActions(mapActions(actionsMask))
                .setState(pbState, positionMs.coerceAtLeast(0L), effectiveSpeed, SystemClock.elapsedRealtime())
                .build()
            mediaSession.setPlaybackState(state)
            mediaSession.isActive = pbState != PlaybackState.STATE_STOPPED
        }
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

        /**
         * Returns the active [MediaSession.Token] for an app-owned `MediaStyle` notification, or
         * `null` if no session is open. Android's shade media panel can keep the old track until
         * the app posts its `MediaStyle` notification again, so re-post it (with
         * `setOnlyAlertOnce(true)` / `FLAG_ONLY_ALERT_ONCE` and the new title and cover for
         * Android before 11) after track changes.
         */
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
