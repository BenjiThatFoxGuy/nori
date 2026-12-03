package dev.nori.music

import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Test

/**
 * A profile that did not open stays closed to plain asks ([Nori.core]); a start from outside the app (a
 * media button, the car, a resume) has no Try again button, so it opens through [Nori.coreOnStart], which
 * tries again. Read from the source, like a lint: each such entry's body asks for the profile that way.
 */
class OutsideStartsTest {
    private val service = listOf(File("src/main/kotlin/dev/nori/music/playback/PlaybackService.kt"), File("android/core/src/main/kotlin/dev/nori/music/playback/PlaybackService.kt")).first { it.isFile }

    /** The text of the member [name] declares, up to the next member at its indent. */
    private fun body(lines: List<String>, name: String): String {
        val at = lines.indexOfFirst { Regex("""\bfun $name\(""").containsMatchIn(it) }
        check(at >= 0) { "$name not found" }
        val indent = lines[at].takeWhile { it == ' ' }.length
        val end = (at + 1 until lines.size).firstOrNull { i -> lines[i].isNotBlank() && lines[i].takeWhile { it == ' ' }.length <= indent && !lines[i].trim().startsWith("}") && !lines[i].trim().startsWith(")") } ?: lines.size
        return lines.subList(at, end).joinToString("\n")
    }

    @Test fun startsFromOutsideTheAppTryTheProfileAgain() {
        val lines = service.readLines()
        val plain = Regex("""\bnori\.(core|client)\b(?!Now|OnStart)|Nori\.get\(context\)\.core\b(?!Now|OnStart)""")
        val closed = listOf("onPlaybackResumption", "onGetLibraryRoot", "shouldStartForegroundService").filter { name ->
            val b = body(lines, name)
            plain.containsMatchIn(b) || !b.contains("OnStart()")
        }
        assertEquals(emptyList<String>(), closed)
    }
}
