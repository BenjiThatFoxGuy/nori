package dev.nori.music

import dev.nori.music.ffi.settings.Language
import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Test

class AppLanguageTest {
    @Test fun theSettingIsResolvedAgainstThePhonesFirstLanguage() {
        val asked = mutableListOf<Pair<Language, String>>()
        val resolve = { language: Language, phone: String -> asked += language to phone; "es" }
        assertEquals("es", AppLanguage.tagOf(Language.SPANISH, "pl-PL", "en-US", resolve))
        assertEquals("es", AppLanguage.tagOf(Language.SYSTEM, null, "en-US", resolve))
        assertEquals(listOf(Language.SPANISH to "pl-PL", Language.SYSTEM to "en-US"), asked)
    }

    /**
     * Words said outside a screen (notifications, the car, widgets, a jam's, the route picker) come from the app's
     * language ([AppLanguage.words], or resources handed in), never from a context's own, which are the phone's.
     * Read from the source, like a lint.
     */
    @Test fun wordsOutsideTheScreensAreInTheAppsLanguage() {
        val core = listOf(File("src/main/kotlin"), File("android/core/src/main/kotlin")).first { it.isDirectory }
        val widgets = File(core, "../../../../app/src/main/kotlin/dev/nori/music/app/widget")
        val phones = Regex("""(?<![\w.])getString\(R\.|\b(context|this)\.(getString|getText|getQuantityString)\(|\b(context|this)\.resources\.(getString|getText|getQuantityString)\(""")
        val found = (core.walk() + widgets.walk()).filter { it.extension == "kt" && it.name != "Failures.kt" }.flatMap { f ->
            f.readLines().mapIndexedNotNull { i, line -> "${f.name}:${i + 1}".takeIf { phones.containsMatchIn(line.substringBefore("//")) } }
        }.toList()
        assertEquals(emptyList<String>(), found)
    }
}
