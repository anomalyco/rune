package dev.rune

import android.Manifest
import android.app.Activity
import android.content.ContentUris
import android.content.Context
import android.content.pm.PackageManager
import android.os.Looper
import android.provider.CalendarContract
import java.io.ByteArrayOutputStream
import java.io.DataOutputStream
import java.time.Instant
import java.time.ZoneId
import java.time.ZoneOffset

/**
 * Process-wide, AndroidX-free helper for opt-in read-only system calendar access
 * (`rune::calendar`, gated behind `rune`'s `calendar` Cargo feature).
 *
 * Host apps that enable `calendar` must declare
 * `<uses-permission android:name="android.permission.READ_CALENDAR" />` in `AndroidManifest.xml`.
 * Rune never adds `READ_CALENDAR` automatically.
 *
 * Constructed lazily from [RuneView.getCalendar] only when `feature = "calendar"` is enabled and
 * cached by Rust so background worker threads can call [queryEvents] without touching the UI thread
 * or performing a background JNI `FindClass`.
 */
class RuneCalendar private constructor(private val appContext: Context) {

    private data class CalendarMeta(
        val displayName: String,
        val accessLevel: Int,
        val accountType: String,
        val ownerAccount: String,
        val name: String,
    )

    /**
     * Returns the current `READ_CALENDAR` status without prompting:
     * [ACCESS_NOT_DETERMINED], [ACCESS_ALLOWED], or [ACCESS_DENIED].
     */
    fun accessStatus(activity: Activity?): Int {
        if (hasReadPermission()) return ACCESS_ALLOWED
        if (!declaresReadPermission()) return ACCESS_DENIED
        val showRationale = try {
            activity != null &&
                !activity.isFinishing &&
                !activity.isDestroyed &&
                activity.shouldShowRequestPermissionRationale(READ_CALENDAR)
        } catch (_: RuntimeException) {
            false
        }
        return if (showRationale || wasPreviouslyRequested()) {
            ACCESS_DENIED
        } else {
            ACCESS_NOT_DETERMINED
        }
    }

    /**
     * Requests `READ_CALENDAR` on [activity]. Returns [ACCESS_PROMPTED] when the system permission
     * prompt was launched (result arrives via [RuneView.handleRequestPermissionsResult]), or an
     * immediate [ACCESS_ALLOWED] / [ACCESS_DENIED] / [ACCESS_NOT_DETERMINED] status otherwise.
     */
    fun requestAccess(activity: Activity): Int {
        if (hasReadPermission()) return ACCESS_ALLOWED
        if (!declaresReadPermission()) return ACCESS_DENIED
        if (activity.isFinishing || activity.isDestroyed) return accessStatus(null)
        val showRationale = try {
            activity.shouldShowRequestPermissionRationale(READ_CALENDAR)
        } catch (_: RuntimeException) {
            false
        }
        if (wasPreviouslyRequested() && !showRationale) {
            return ACCESS_DENIED
        }
        markRequested()
        return if (Looper.myLooper() == Looper.getMainLooper()) {
            try {
                activity.requestPermissions(
                    arrayOf(READ_CALENDAR),
                    RuneView.REQUEST_CODE_READ_CALENDAR,
                )
                ACCESS_PROMPTED
            } catch (_: RuntimeException) {
                ACCESS_DENIED
            }
        } else {
            try {
                activity.runOnUiThread {
                    if (!activity.isFinishing && !activity.isDestroyed) {
                        try {
                            activity.requestPermissions(
                                arrayOf(READ_CALENDAR),
                                RuneView.REQUEST_CODE_READ_CALENDAR,
                            )
                        } catch (_: RuntimeException) {
                            // Handled only when the host activity rejects the prompt.
                        }
                    }
                }
                ACCESS_PROMPTED
            } catch (_: RuntimeException) {
                ACCESS_DENIED
            }
        }
    }

    /**
     * Queries `CalendarContract.Instances` for expanded event occurrences overlapping
     * `[startMs, endMs)` and returns a bounded big-endian binary payload decoded by Rust
     * (`crates/rune/src/calendar/plan.rs`).
     *
     * Intended to run on a background worker thread. All-day events are stored by Android as
     * UTC-midnight bounds, so the query window is widened by one day on each side, all-day bounds
     * are converted to local-time-zone midnights, and rows are filtered back to `[startMs, endMs)`.
     */
    fun queryEvents(startMs: Long, endMs: Long): ByteArray {
        if (!hasReadPermission()) {
            return encodeStatus(WIRE_PERMISSION_DENIED, null)
        }
        if (endMs <= startMs) {
            return encodeEmpty()
        }
        // `CalendarContract.Instances` URI matching uses `#` (non-negative digits only).
        val paddedStart = if (startMs <= DAY_MS) 0L else startMs - DAY_MS
        val paddedEnd = if (endMs > Long.MAX_VALUE - DAY_MS) Long.MAX_VALUE else endMs + DAY_MS
        if (paddedEnd <= 0L) {
            return encodeEmpty()
        }

        return try {
            val resolver = appContext.contentResolver
                ?: return encodeStatus(WIRE_ERROR, "ContentResolver unavailable")
            val calendars = loadCalendars()
            val zone = ZoneId.systemDefault()

            val uriBuilder = CalendarContract.Instances.CONTENT_URI.buildUpon()
            ContentUris.appendId(uriBuilder, paddedStart)
            ContentUris.appendId(uriBuilder, paddedEnd)

            val out = ByteArrayOutputStream(256)
            val data = DataOutputStream(out)
            data.writeByte(WIRE_VERSION)
            data.writeByte(WIRE_OK)
            data.writeInt(0) // Placeholder for event count; patched below.

            var count = 0
            val cursor = resolver.query(
                uriBuilder.build(),
                INSTANCE_PROJECTION,
                null,
                null,
                "${CalendarContract.Instances.BEGIN} ASC, ${CalendarContract.Instances.END} ASC",
            )
            cursor?.use { c ->
                while (c.moveToNext() && count < MAX_EVENTS) {
                    val eventId = c.getLong(COL_EVENT_ID)
                    val originalId = if (c.isNull(COL_ORIGINAL_ID)) "" else c.getString(COL_ORIGINAL_ID).orEmpty()
                    val stableId = if (originalId.isNotEmpty()) originalId else eventId.toString()

                    val allDay = !c.isNull(COL_ALL_DAY) && c.getInt(COL_ALL_DAY) != 0
                    val rawBegin = c.getLong(COL_BEGIN)
                    val rawEnd = c.getLong(COL_END)

                    val evStart: Long
                    val evEnd: Long
                    if (allDay) {
                        val startDate = Instant.ofEpochMilli(rawBegin).atZone(ZoneOffset.UTC).toLocalDate()
                        val rawEndDate = Instant.ofEpochMilli(rawEnd).atZone(ZoneOffset.UTC).toLocalDate()
                        val endDate = if (rawEndDate.isAfter(startDate)) rawEndDate else startDate.plusDays(1)
                        evStart = startDate.atStartOfDay(zone).toInstant().toEpochMilli()
                        evEnd = endDate.atStartOfDay(zone).toInstant().toEpochMilli()
                    } else {
                        evStart = rawBegin
                        evEnd = if (rawEnd >= rawBegin) rawEnd else rawBegin
                    }

                    if (!overlaps(evStart, evEnd, startMs, endMs)) {
                        continue
                    }

                    val hasOrigTime = !c.isNull(COL_ORIGINAL_INSTANCE_TIME)
                    val rrule = if (c.isNull(COL_RRULE)) "" else c.getString(COL_RRULE).orEmpty()
                    val rdate = if (c.isNull(COL_RDATE)) "" else c.getString(COL_RDATE).orEmpty()
                    val isRecurring = hasOrigTime || originalId.isNotEmpty() || rrule.isNotEmpty() || rdate.isNotEmpty()
                    val occurrenceMs: Long = if (!isRecurring) {
                        0L
                    } else if (hasOrigTime) {
                        val rawOrig = c.getLong(COL_ORIGINAL_INSTANCE_TIME)
                        val origAllDay = if (c.isNull(COL_ORIGINAL_ALL_DAY)) {
                            allDay
                        } else {
                            c.getInt(COL_ORIGINAL_ALL_DAY) != 0
                        }
                        if (origAllDay) {
                            Instant.ofEpochMilli(rawOrig)
                                .atZone(ZoneOffset.UTC)
                                .toLocalDate()
                                .atStartOfDay(zone)
                                .toInstant()
                                .toEpochMilli()
                        } else {
                            rawOrig
                        }
                    } else {
                        evStart
                    }

                    val title = if (c.isNull(COL_TITLE)) "" else c.getString(COL_TITLE).orEmpty()
                    val rawStatus = if (c.isNull(COL_STATUS)) -1 else c.getInt(COL_STATUS)
                    val calIdLong = if (c.isNull(COL_CALENDAR_ID)) -1L else c.getLong(COL_CALENDAR_ID)
                    val calId = if (calIdLong >= 0L) calIdLong.toString() else ""
                    val meta = calendars[calIdLong]
                    val calTitle = meta?.displayName
                        ?: if (c.isNull(COL_CAL_DISPLAY_NAME)) "" else c.getString(COL_CAL_DISPLAY_NAME).orEmpty()
                    val calAccess = meta?.accessLevel
                        ?: if (c.isNull(COL_CAL_ACCESS_LEVEL)) 0 else c.getInt(COL_CAL_ACCESS_LEVEL)
                    val calAccountType = meta?.accountType.orEmpty()
                    val calOwner = meta?.ownerAccount
                        ?: if (c.isNull(COL_OWNER_ACCOUNT)) "" else c.getString(COL_OWNER_ACCOUNT).orEmpty()
                    val calName = meta?.name.orEmpty()

                    val idBytes = stableId.toByteArray(Charsets.UTF_8)
                    val titleBytes = title.toByteArray(Charsets.UTF_8)
                    val calIdBytes = calId.toByteArray(Charsets.UTF_8)
                    val calTitleBytes = calTitle.toByteArray(Charsets.UTF_8)
                    val calAcctBytes = calAccountType.toByteArray(Charsets.UTF_8)
                    val calOwnerBytes = calOwner.toByteArray(Charsets.UTF_8)
                    val calNameBytes = calName.toByteArray(Charsets.UTF_8)

                    val recordSize = FIXED_RECORD_BYTES +
                        idBytes.size +
                        titleBytes.size +
                        calIdBytes.size +
                        calTitleBytes.size +
                        calAcctBytes.size +
                        calOwnerBytes.size +
                        calNameBytes.size
                    if (out.size() + recordSize > MAX_PAYLOAD_BYTES) {
                        break
                    }

                    writeBytes(data, idBytes)
                    data.writeByte(if (isRecurring) 1 else 0)
                    data.writeLong(occurrenceMs)
                    writeBytes(data, titleBytes)
                    data.writeLong(evStart)
                    data.writeLong(evEnd)
                    data.writeByte(if (allDay) 1 else 0)
                    data.writeInt(rawStatus)
                    writeBytes(data, calIdBytes)
                    writeBytes(data, calTitleBytes)
                    data.writeInt(calAccess)
                    writeBytes(data, calAcctBytes)
                    writeBytes(data, calOwnerBytes)
                    writeBytes(data, calNameBytes)
                    count += 1
                }
            }

            data.flush()
            val result = out.toByteArray()
            result[2] = ((count ushr 24) and 0xFF).toByte()
            result[3] = ((count ushr 16) and 0xFF).toByte()
            result[4] = ((count ushr 8) and 0xFF).toByte()
            result[5] = (count and 0xFF).toByte()
            result
        } catch (_: SecurityException) {
            encodeStatus(WIRE_PERMISSION_DENIED, null)
        } catch (e: RuntimeException) {
            encodeStatus(WIRE_ERROR, e.message ?: e.javaClass.simpleName)
        }
    }

    private fun loadCalendars(): Map<Long, CalendarMeta> {
        val map = HashMap<Long, CalendarMeta>()
        val resolver = appContext.contentResolver ?: return map
        val cursor = resolver.query(
            CalendarContract.Calendars.CONTENT_URI,
            CALENDAR_PROJECTION,
            null,
            null,
            null,
        )
        cursor?.use { c ->
            while (c.moveToNext()) {
                if (c.isNull(0)) continue
                val id = c.getLong(0)
                val displayName = if (c.isNull(1)) "" else c.getString(1).orEmpty()
                val accessLevel = if (c.isNull(2)) 0 else c.getInt(2)
                val accountType = if (c.isNull(3)) "" else c.getString(3).orEmpty()
                val ownerAccount = if (c.isNull(4)) "" else c.getString(4).orEmpty()
                val name = if (c.isNull(5)) "" else c.getString(5).orEmpty()
                map[id] = CalendarMeta(displayName, accessLevel, accountType, ownerAccount, name)
            }
        }
        return map
    }

    private fun hasReadPermission(): Boolean = try {
        appContext.checkSelfPermission(READ_CALENDAR) == PackageManager.PERMISSION_GRANTED
    } catch (_: RuntimeException) {
        false
    }

    private fun declaresReadPermission(): Boolean = try {
        @Suppress("DEPRECATION")
        val info = appContext.packageManager.getPackageInfo(
            appContext.packageName,
            PackageManager.GET_PERMISSIONS,
        )
        info.requestedPermissions?.any { it == READ_CALENDAR } == true
    } catch (_: Throwable) {
        false
    }

    private fun wasPreviouslyRequested(): Boolean = try {
        appContext.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .getBoolean(PREF_REQUESTED, false)
    } catch (_: RuntimeException) {
        false
    }

    private fun markRequested() {
        try {
            appContext.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
                .edit()
                .putBoolean(PREF_REQUESTED, true)
                .apply()
        } catch (_: RuntimeException) {
            // Best-effort persistence only.
        }
    }

    companion object {
        const val ACCESS_NOT_DETERMINED: Int = 0
        const val ACCESS_ALLOWED: Int = 1
        const val ACCESS_DENIED: Int = 2
        const val ACCESS_PROMPTED: Int = 3

        private const val READ_CALENDAR: String = Manifest.permission.READ_CALENDAR
        private const val PREFS_NAME: String = "dev.rune.calendar"
        private const val PREF_REQUESTED: String = "read_calendar_requested"

        private const val WIRE_VERSION: Int = 1
        private const val WIRE_OK: Int = 0
        private const val WIRE_PERMISSION_DENIED: Int = 1
        private const val WIRE_ERROR: Int = 2

        private const val DAY_MS: Long = 86_400_000L
        private const val MAX_EVENTS: Int = 10_000
        private const val MAX_PAYLOAD_BYTES: Int = 16 * 1024 * 1024
        // 7 length-prefixed strings (7 * 4) + hasOcc (1) + occ (8) + start (8) + end (8) +
        // allDay (1) + status (4) + calAccess (4).
        private const val FIXED_RECORD_BYTES: Int = 62

        private val CALENDAR_PROJECTION = arrayOf(
            CalendarContract.Calendars._ID,
            CalendarContract.Calendars.CALENDAR_DISPLAY_NAME,
            CalendarContract.Calendars.CALENDAR_ACCESS_LEVEL,
            CalendarContract.Calendars.ACCOUNT_TYPE,
            CalendarContract.Calendars.OWNER_ACCOUNT,
            CalendarContract.Calendars.NAME,
        )

        private val INSTANCE_PROJECTION = arrayOf(
            CalendarContract.Instances.EVENT_ID,
            CalendarContract.Instances.ORIGINAL_ID,
            CalendarContract.Instances.ORIGINAL_INSTANCE_TIME,
            CalendarContract.Instances.ORIGINAL_ALL_DAY,
            CalendarContract.Instances.RRULE,
            CalendarContract.Instances.RDATE,
            CalendarContract.Instances.TITLE,
            CalendarContract.Instances.BEGIN,
            CalendarContract.Instances.END,
            CalendarContract.Instances.ALL_DAY,
            CalendarContract.Instances.STATUS,
            CalendarContract.Instances.CALENDAR_ID,
            CalendarContract.Instances.CALENDAR_DISPLAY_NAME,
            CalendarContract.Instances.CALENDAR_ACCESS_LEVEL,
            CalendarContract.Instances.OWNER_ACCOUNT,
        )

        private const val COL_EVENT_ID = 0
        private const val COL_ORIGINAL_ID = 1
        private const val COL_ORIGINAL_INSTANCE_TIME = 2
        private const val COL_ORIGINAL_ALL_DAY = 3
        private const val COL_RRULE = 4
        private const val COL_RDATE = 5
        private const val COL_TITLE = 6
        private const val COL_BEGIN = 7
        private const val COL_END = 8
        private const val COL_ALL_DAY = 9
        private const val COL_STATUS = 10
        private const val COL_CALENDAR_ID = 11
        private const val COL_CAL_DISPLAY_NAME = 12
        private const val COL_CAL_ACCESS_LEVEL = 13
        private const val COL_OWNER_ACCOUNT = 14

        @Volatile
        private var instance: RuneCalendar? = null

        /** Returns the process-wide [RuneCalendar] bound to `context.applicationContext`. */
        fun getOrCreate(context: Context): RuneCalendar {
            instance?.let { return it }
            return synchronized(this) {
                instance ?: RuneCalendar(context.applicationContext).also { instance = it }
            }
        }

        /**
         * Returns `true` when [permissions] / [grantResults] from
         * `Activity.onRequestPermissionsResult` grants `READ_CALENDAR`.
         */
        fun isReadCalendarGranted(
            permissions: Array<out String>,
            grantResults: IntArray,
        ): Boolean {
            val count = minOf(permissions.size, grantResults.size)
            for (i in 0 until count) {
                if (permissions[i] == READ_CALENDAR) {
                    return grantResults[i] == PackageManager.PERMISSION_GRANTED
                }
            }
            return false
        }

        private fun overlaps(evStart: Long, evEnd: Long, startMs: Long, endMs: Long): Boolean {
            if (evEnd <= evStart) return evStart >= startMs && evStart < endMs
            return evStart < endMs && evEnd > startMs
        }

        private fun writeBytes(out: DataOutputStream, bytes: ByteArray) {
            out.writeInt(bytes.size)
            out.write(bytes)
        }

        private fun encodeEmpty(): ByteArray = byteArrayOf(
            WIRE_VERSION.toByte(),
            WIRE_OK.toByte(),
            0,
            0,
            0,
            0,
        )

        private fun encodeStatus(status: Int, message: String?): ByteArray {
            if (status != WIRE_ERROR) {
                return byteArrayOf(WIRE_VERSION.toByte(), status.toByte())
            }
            val msgBytes = (message ?: "").toByteArray(Charsets.UTF_8)
            val out = ByteArrayOutputStream(6 + msgBytes.size)
            val data = DataOutputStream(out)
            data.writeByte(WIRE_VERSION)
            data.writeByte(WIRE_ERROR)
            writeBytes(data, msgBytes)
            data.flush()
            return out.toByteArray()
        }
    }
}
