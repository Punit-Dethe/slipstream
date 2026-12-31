package dev.cloudwind.app.ui

import android.content.SharedPreferences
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.platform.LocalContext
import dev.cloudwind.app.Settings

/** How the app looks. Light unless the user chose something else. */
enum class Appearance(val key: String, val title: String) {
    LIGHT("light", "Light"),
    DARK("dark", "Dark"),
    AUTOMATIC("automatic", "Automatic");

    companion object {
        fun of(key: String?): Appearance = entries.firstOrNull { it.key == key } ?: LIGHT
    }
}

/** Follows the choice in Settings, also while the screen is open. */
@Composable
fun rememberAppearance(): Appearance {
    val context = LocalContext.current
    val settings = remember { Settings(context) }
    var appearance by remember { mutableStateOf(settings.appearance) }
    DisposableEffect(settings) {
        val listener = SharedPreferences.OnSharedPreferenceChangeListener { _, _ -> appearance = settings.appearance }
        settings.addChangeListener(listener)
        onDispose { settings.removeChangeListener(listener) }
    }
    return appearance
}

@Composable
fun Appearance.isDark(): Boolean = when (this) {
    Appearance.LIGHT -> false
    Appearance.DARK -> true
    Appearance.AUTOMATIC -> isSystemInDarkTheme()
}
