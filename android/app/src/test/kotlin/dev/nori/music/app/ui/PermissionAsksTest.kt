package dev.nori.music.app.ui

import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Test

/**
 * Android may make the activity anew behind a permission dialog; the answer then reaches the new screen. What
 * a permission's answer goes on with, set before asking, is saved state (`rememberSaveable`), never `remember`,
 * which the new screen starts without. Read from the source, like a lint: state a screen sets right before it
 * asks, and the answer reads.
 */
class PermissionAsksTest {
    private val ui = listOf(File("src/main/kotlin/dev/nori/music/app/ui"), File("android/app/src/main/kotlin/dev/nori/music/app/ui")).first { it.isDirectory }

    /** The text of the braces opening at [open]. */
    private fun block(text: String, open: Int): String {
        var depth = 0
        for (i in open until text.length) {
            when (text[i]) {
                '{' -> depth++
                '}' -> if (--depth == 0) return text.substring(open, i + 1)
            }
        }
        return text.substring(open)
    }

    /** The text from the brace that opens the block holding [at], up to [at]. */
    private fun before(text: String, at: Int): String {
        var depth = 0
        for (i in at - 1 downTo 0) {
            when (text[i]) {
                '}' -> depth++
                '{' -> if (depth-- == 0) return text.substring(i, at)
            }
        }
        return text.substring(0, at)
    }

    @Test fun whatAPermissionsAnswerGoesOnWithOutlivesTheActivity() {
        val asks = Regex("""val (\w+) = [\w.]*rememberLauncherForActivityResult\([\w.]*RequestPermission\(\)\)\s*\{""")
        val forgotten = ui.walk().filter { it.extension == "kt" }.flatMap { f ->
            val text = f.readText()
            val plain = Regex("""var (\w+) by remember\b""").findAll(text).map { it.groupValues[1] }.toSet()
            asks.findAll(text).flatMap { ask ->
                val answer = block(text, ask.range.last)
                // Set just before asking, and read by the answer.
                Regex("""\b${ask.groupValues[1]}\.launch\(""").findAll(text).flatMap { launch ->
                    Regex("""\b(\w+)\s*=[^=]""").findAll(before(text, launch.range.first)).map { it.groupValues[1] }
                }.filter { it in plain && Regex("""\b$it\b(?!\s*=[^=])""").containsMatchIn(answer) }.distinct().map { "${f.name}: $it" }
            }
        }.toList()
        assertEquals(emptyList<String>(), forgotten)
    }

    @Test fun aClientCertificateIsReadOffTheMainThread() {
        val import = File(ui, "../vm/SettingsViewModel.kt").readLines().first { "fun importClientCert(" in it }
        assertEquals(true, import.contains("suspend fun") && import.contains("withContext(kotlinx.coroutines.Dispatchers.IO)"))
    }
}
