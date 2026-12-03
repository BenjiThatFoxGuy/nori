package dev.nori.music.downloads

import androidx.media3.exoplayer.offline.Download
import org.junit.Assert.assertEquals
import org.junit.Test

@androidx.media3.common.util.UnstableApi
class StopReasonTest {
    @Test fun aDownloadRunsOnlyWhileItsProfileIsInUse() {
        val away = Downloads.STOP_PROFILE_AWAY
        // (stop reason, held by the profile in use) -> the reason it gets, null: it keeps its own.
        val table = listOf(
            (away to true) to Download.STOP_REASON_NONE,
            (Download.STOP_REASON_NONE to false) to away,
            (Download.STOP_REASON_NONE to true) to null,
            (away to false) to null,
        )
        for ((given, now) in table) assertEquals("$given", now, stopReasonFor(given.first, given.second))
    }
}
