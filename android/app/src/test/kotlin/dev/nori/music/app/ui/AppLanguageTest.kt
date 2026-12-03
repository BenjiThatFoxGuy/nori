package dev.nori.music.app.ui

import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Test

/**
 * The screens speak the app's language, which may not be the phone's: their words come from the localized
 * resources (`LocalResources`, [Say]), never from a context's own, which are the phone's (the activity's
 * `LocalContext`, the application's). Read from the source, like a lint.
 */
class AppLanguageTest {
    private val app = listOf(File("src/main/kotlin/dev/nori/music/app"), File("android/app/src/main/kotlin/dev/nori/music/app")).first { it.isDirectory }

    @Test fun screensReadWordsInTheAppsLanguage() {
        val phones = Regex("""\b(context|ctx|app|application|getApplication<\w+>\(\))\.(getString|getText|getQuantityString|resources)\b""")
        val found = listOf("ui", "vm").flatMap { dir ->
            File(app, dir).walk().filter { it.extension == "kt" }.flatMap { f ->
                f.readLines().mapIndexedNotNull { i, line -> "${f.name}:${i + 1}".takeIf { phones.containsMatchIn(line.substringBefore("//")) } }
            }
        }
        assertEquals(emptyList<String>(), found)
    }
}
