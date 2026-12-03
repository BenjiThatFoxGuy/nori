package dev.nori.music.app.ui

import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Test

/**
 * The login form outlives the screen being made anew behind a picker or a permission: what was typed, the sheet
 * open, and the dialog holding the form. The certificate sheet's password is never in saved state. Read from the
 * source, like a lint.
 */
class LoginFormKeptTest {
    private val ui = listOf(File("src/main/kotlin/dev/nori/music/app/ui"), File("android/app/src/main/kotlin/dev/nori/music/app/ui")).first { it.isDirectory }

    /** How [name] is held in [file]: the line declaring it. */
    private fun held(file: String, name: String): String = File(ui, file).readLines().first { Regex("""var $name by """).containsMatchIn(it) }

    @Test fun theFormAndWhatHoldsItOpenAreSaved() {
        val plain = listOf(
            "LoginScreen.kt" to "p", "LoginScreen.kt" to "headers", "LoginScreen.kt" to "certSheet", "LoginScreen.kt" to "proxySheet",
            "LoginScreen.kt" to "adding", "LoginScreen.kt" to "signingIn", "SettingsScreen.kt" to "editing", "SettingsScreen.kt" to "group",
            "Profiles.kt" to "adding", "Welcome.kt" to "connecting",
        ).filterNot { (file, name) -> "rememberSaveable" in held(file, name) }
        assertEquals(emptyList<Pair<String, String>>(), plain)
    }

    @Test fun theCertificatesPasswordIsNotSaved() {
        val sheet = File(ui, "LoginScreen.kt").readText().substringAfter("private fun CertSheet(").substringBefore("\n}\n")
        val password = sheet.lines().first { "var password by" in it }
        assertEquals(false, "rememberSaveable" in password)
    }
}
