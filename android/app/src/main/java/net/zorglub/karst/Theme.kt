package net.zorglub.karst

import android.content.Context
import android.content.res.Configuration
import androidx.compose.foundation.Canvas
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.scale
import androidx.compose.ui.graphics.drawscope.translate
import androidx.compose.ui.graphics.vector.PathParser

/**
 * Two looks: slate and copper in the dark, limestone in the light. Which one follows the
 * phone until the switch on the home screen is used; then it is as chosen.
 */
object Theme {
    /** "", "light" or "dark": what the person chose with the switch. */
    var choice by mutableStateOf("")
        private set
    /** What the phone itself is set to. */
    var system by mutableStateOf(true)
    val dark: Boolean get() = choice == "dark" || (choice.isEmpty() && system)

    fun start(context: Context) {
        choice = context.getSharedPreferences("karst", Context.MODE_PRIVATE).getString("theme", "") ?: ""
        system = context.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK == Configuration.UI_MODE_NIGHT_YES
    }

    fun switch(context: Context) {
        choice = if (dark) "light" else "dark"
        context.getSharedPreferences("karst", Context.MODE_PRIVATE).edit().putString("theme", choice).apply()
    }
}

// The colours are read where they are drawn, so a screen follows the switch at once.
internal val Stone: Color get() = if (Theme.dark) Color(0xFF15191E) else Color(0xFFF3EFE6)
/** Cards and keys on [Stone]. */
internal val Panel: Color get() = if (Theme.dark) Color(0xFF212830) else Color(0xFFFFFDF8)
internal val Line: Color get() = if (Theme.dark) Color(0xFF303944) else Color(0xFFE6DFD0)
internal val Ink: Color get() = if (Theme.dark) Color.White else Color(0xFF25221B)
internal val StoneLight: Color get() = if (Theme.dark) Color(0xFF9AA7B5) else Color(0xFF6B6455)
internal val Accent: Color get() = if (Theme.dark) Color(0xFFE08A5E) else Color(0xFF964E2E)
internal val OnAccent: Color get() = if (Theme.dark) Color(0xFF2A1408) else Color(0xFFFFF5EE)
internal val Warn: Color get() = if (Theme.dark) Color(0xFFFFB4A1) else Color(0xFFB3261E)

// A session and a page of a service sit on a picture from elsewhere; their bars stay dark.
internal val Bar = Color(0xFF0E1115)
internal val BarPanel = Color(0xFF212830)
internal val BarOff = Color(0xFF5A6572)

/** The mark, in the colours of the look: the rock, and two computers joined. */
@Composable
fun Logo(modifier: Modifier = Modifier) {
    val rock = if (Theme.dark) Color(0xFFB85F38) else Color(0xFF964E2E)
    val light = if (Theme.dark) Color(0xFFE8EDF2) else Color(0xFF25221B)
    val screen = Stone
    Canvas(modifier) {
        // Drawn on the 88 by 70 grid of the logo file, which starts at 6, 14.
        val k = minOf(size.width / 88f, size.height / 70f)
        translate((size.width - 88f * k) / 2f, (size.height - 70f * k) / 2f) {
            scale(k, k, Offset.Zero) {
                translate(-6f, -14f) {
                    drawPath(PathParser().parsePathString("M10 82L34 30L45 43L59 16L90 82Z").toPath(), rock)
                    drawLine(light, Offset(26f, 63f), Offset(74f, 63f), strokeWidth = 7f)
                    for (x in listOf(8f, 64f)) {
                        drawRoundRect(light, Offset(x, 52f), Size(28f, 22f), CornerRadius(3f))
                        drawRoundRect(screen, Offset(x + 4f, 56f), Size(20f, 14f), CornerRadius(1f))
                        drawPath(PathParser().parsePathString("M${x + 10} 74H${x + 18}L${x + 21} 80H${x + 7}Z").toPath(), light)
                    }
                }
            }
        }
    }
}
