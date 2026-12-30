package net.zorglub.karst

import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.addPathNodes
import androidx.compose.ui.unit.dp

/**
 * Karst's own icons: one line weight, round ends, drawn on a 24 by 24 grid.
 * Each is a list of strokes; a stroke that starts with "fill:" is filled instead.
 */
object KarstIcons {
    private fun icon(name: String, vararg strokes: String): ImageVector {
        val b = ImageVector.Builder(name, 24.dp, 24.dp, 24f, 24f)
        for (s in strokes) {
            val filled = s.startsWith("fill:")
            b.addPath(
                pathData = addPathNodes(s.removePrefix("fill:")),
                fill = if (filled) SolidColor(Color.Black) else null,
                stroke = if (filled) null else SolidColor(Color.Black),
                strokeLineWidth = 1.9f,
                strokeLineCap = StrokeCap.Round,
                strokeLineJoin = StrokeJoin.Round,
            )
        }
        return b.build()
    }

    /** A computer: the screen from the app icon. */
    val Computer = icon("Computer", "M5 5 H19 A2 2 0 0 1 21 7 V14 A2 2 0 0 1 19 16 H5 A2 2 0 0 1 3 14 V7 A2 2 0 0 1 5 5 Z", "M9.5 20 L10.5 16 M14.5 20 L13.5 16 M7.5 20 H16.5")

    /** Leaving: an arrow out of the cave mouth. */
    val Leave = icon("Leave", "M3 20 V11 A6 6 0 0 1 13.2 6.8", "M9 15 H21 M17.5 11.5 L21 15 L17.5 18.5")

    val Keyboard = icon(
        "Keyboard",
        "M4.5 6 H19.5 A2.5 2.5 0 0 1 22 8.5 V15.5 A2.5 2.5 0 0 1 19.5 18 H4.5 A2.5 2.5 0 0 1 2 15.5 V8.5 A2.5 2.5 0 0 1 4.5 6 Z",
        "M6.5 10 H6.6 M10.2 10 H10.3 M13.8 10 H13.9 M17.4 10 H17.5 M8.5 14 H15.5",
    )

    /** Mouse mode: the finger steers the pointer. */
    val Pointer = icon("Pointer", "M6.5 3.5 V18 L10.3 14.6 L13 20.5 L15.2 19.5 L12.5 13.7 H17.6 Z")

    /** Touch mode: the screen is touched where the finger is. */
    val Touch = icon("Touch", "fill:M12 9.2 A2.8 2.8 0 1 1 12 14.8 A2.8 2.8 0 1 1 12 9.2 Z", "M12 5 A7 7 0 1 1 12 19 A7 7 0 1 1 12 5 Z", "M12 1.5 V2.2 M12 21.8 V22.5 M1.5 12 H2.2 M21.8 12 H22.5")

    /** Show the whole screen: the picture stretched to both edges. */
    val Whole = icon("Whole", "M5 5 H19 A2 2 0 0 1 21 7 V17 A2 2 0 0 1 19 19 H5 A2 2 0 0 1 3 17 V7 A2 2 0 0 1 5 5 Z", "M7 12 H17 M9.5 9.5 L7 12 L9.5 14.5 M14.5 9.5 L17 12 L14.5 14.5")

    val Down = icon("Down", "M6 9.5 L12 15.5 L18 9.5")
    val Up = icon("Up", "M6 14.5 L12 8.5 L18 14.5")
    val More = icon("More", "fill:M5 10.6 A1.4 1.4 0 1 1 5 13.4 A1.4 1.4 0 1 1 5 10.6 Z M12 10.6 A1.4 1.4 0 1 1 12 13.4 A1.4 1.4 0 1 1 12 10.6 Z M19 10.6 A1.4 1.4 0 1 1 19 13.4 A1.4 1.4 0 1 1 19 10.6 Z")
    val Add = icon("Add", "M12 5 V19 M5 12 H19")
    val Remove = icon("Remove", "M4.5 7 H19.5 M9.5 7 V4.5 H14.5 V7", "M6.5 7 L7.5 19.5 H16.5 L17.5 7", "M10.3 10.5 V16 M13.7 10.5 V16")

    /** Actions: four tiles to pick from. */
    val Actions = icon(
        "Actions",
        "M5 4 H9 A1 1 0 0 1 10 5 V9 A1 1 0 0 1 9 10 H5 A1 1 0 0 1 4 9 V5 A1 1 0 0 1 5 4 Z",
        "M15 4 H19 A1 1 0 0 1 20 5 V9 A1 1 0 0 1 19 10 H15 A1 1 0 0 1 14 9 V5 A1 1 0 0 1 15 4 Z",
        "M5 14 H9 A1 1 0 0 1 10 15 V19 A1 1 0 0 1 9 20 H5 A1 1 0 0 1 4 19 V15 A1 1 0 0 1 5 14 Z",
        "M15 14 H19 A1 1 0 0 1 20 15 V19 A1 1 0 0 1 19 20 H15 A1 1 0 0 1 14 19 V15 A1 1 0 0 1 15 14 Z",
    )
    /** Session settings: three sliders. */
    val Sun = icon("Sun", "M12 8 A4 4 0 1 1 12 16 A4 4 0 1 1 12 8 Z", "M12 2.5 V4.5 M12 19.5 V21.5 M2.5 12 H4.5 M19.5 12 H21.5 M5.3 5.3 L6.7 6.7 M17.3 17.3 L18.7 18.7 M5.3 18.7 L6.7 17.3 M17.3 6.7 L18.7 5.3")
    val Moon = icon("Moon", "M20 14.5 A8 8 0 0 1 9.5 4 A8 8 0 1 0 20 14.5 Z")
    val Account = icon("Account", "M12 3 A9 9 0 1 1 12 21 A9 9 0 1 1 12 3 Z", "M12 6.8 A3.2 3.2 0 1 1 12 13.2 A3.2 3.2 0 1 1 12 6.8 Z", "M6.2 18.4 C7.4 16 9.5 15 12 15 C14.5 15 16.6 16 17.8 18.4")
    val Settings = icon(
        "Settings",
        "M4 7 H13 M17 7 H20 M4 12 H7 M11 12 H20 M4 17 H13 M17 17 H20",
        "M15 5 A2 2 0 1 1 15 9 A2 2 0 1 1 15 5 Z", "M9 10 A2 2 0 1 1 9 14 A2 2 0 1 1 9 10 Z", "M15 15 A2 2 0 1 1 15 19 A2 2 0 1 1 15 15 Z",
    )
    val Lock = icon("Lock", "M6.5 11 H17.5 A1.5 1.5 0 0 1 19 12.5 V18.5 A1.5 1.5 0 0 1 17.5 20 H6.5 A1.5 1.5 0 0 1 5 18.5 V12.5 A1.5 1.5 0 0 1 6.5 11 Z", "M8.5 11 V8 A3.5 3.5 0 0 1 15.5 8 V11", "M12 14.5 V16.5")
    val Restart = icon("Restart", "M19 12 A7 7 0 1 1 16.5 6.6", "M16.8 3 V6.8 H13")
    /** Ctrl + Alt + Del opens Windows' security screen: a shield with a keyhole. */
    val Keys = icon(
        "Keys",
        "M12 3 L19 5.8 V11.5 C19 16 16.2 19.4 12 21 C7.8 19.4 5 16 5 11.5 V5.8 Z",
        "fill:M12 9 A1.7 1.7 0 1 1 12 12.4 A1.7 1.7 0 1 1 12 9 Z",
        "M12 12 V15",
    )
    val Copy = icon(
        "Copy",
        "M9 8 H18 A1.5 1.5 0 0 1 19.5 9.5 V19 A1.5 1.5 0 0 1 18 20.5 H9 A1.5 1.5 0 0 1 7.5 19 V9.5 A1.5 1.5 0 0 1 9 8 Z",
        "M16.5 8 V5 A1.5 1.5 0 0 0 15 3.5 H6 A1.5 1.5 0 0 0 4.5 5 V14.5 A1.5 1.5 0 0 0 6 16 H7.5",
    )
    /** A clipboard with a few lines on it. */
    val Paste = icon(
        "Paste",
        "M8.5 5 H7 A1.5 1.5 0 0 0 5.5 6.5 V19 A1.5 1.5 0 0 0 7 20.5 H17 A1.5 1.5 0 0 0 18.5 19 V6.5 A1.5 1.5 0 0 0 17 5 H15.5",
        "M9.5 3.5 H14.5 V6.5 H9.5 Z", "M9 11.5 H15 M9 15.5 H13",
    )
    val Save = icon(
        "Save",
        "M5.5 4 H16 L20 8 V18.5 A1.5 1.5 0 0 1 18.5 20 H5.5 A1.5 1.5 0 0 1 4 18.5 V5.5 A1.5 1.5 0 0 1 5.5 4 Z",
        "M8 4 V9 H15 V4", "M7.5 20 V14 H16.5 V20",
    )
    /** Two windows, one behind the other. */
    val Apps = icon(
        "Apps",
        "M4.5 4.5 H14 A1.5 1.5 0 0 1 15.5 6 V13 A1.5 1.5 0 0 1 14 14.5 H4.5 A1.5 1.5 0 0 1 3 13 V6 A1.5 1.5 0 0 1 4.5 4.5 Z",
        "M18.5 9.5 H19.5 A1.5 1.5 0 0 1 21 11 V18 A1.5 1.5 0 0 1 19.5 19.5 H10 A1.5 1.5 0 0 1 8.5 18 V17.5",
    )
    val Window = icon("Window", "M5 4.5 H19 A2 2 0 0 1 21 6.5 V17.5 A2 2 0 0 1 19 19.5 H5 A2 2 0 0 1 3 17.5 V6.5 A2 2 0 0 1 5 4.5 Z", "M3 9 H21")
    val Screenshot = icon(
        "Screenshot",
        "M4 9 V6 A2 2 0 0 1 6 4 H9 M15 4 H18 A2 2 0 0 1 20 6 V9 M20 15 V18 A2 2 0 0 1 18 20 H15 M9 20 H6 A2 2 0 0 1 4 18 V15",
        "M12 9.5 A2.5 2.5 0 1 1 12 14.5 A2.5 2.5 0 1 1 12 9.5 Z",
    )

    /** The Windows key: a flag of four panes, seen a little from the side. */
    val Windows = icon("Windows", "fill:M3 6.2 L10.4 5.1 V11.3 H3 Z", "fill:M11.8 4.9 L21 3.5 V11.3 H11.8 Z", "fill:M3 12.7 H10.4 V18.9 L3 17.8 Z", "fill:M11.8 12.7 H21 V20.5 L11.8 19.1 Z")

    val Check = icon("Check", "M5 12.5 L10 17.5 L19 7")
    val Backspace = icon("Backspace", "M9 5.5 H19 A2 2 0 0 1 21 7.5 V16.5 A2 2 0 0 1 19 18.5 H9 L3 12 Z", "M11.5 9.5 L16.5 14.5 M16.5 9.5 L11.5 14.5")
    /** A fingertip: ridges around a core. */
    val Fingerprint = icon(
        "Fingerprint",
        "M5 9.5 A8 8 0 0 1 19 9.5",
        "M4.5 14 A7.6 7.6 0 0 1 12 7.5 A7.5 7.5 0 0 1 19.5 15 V16.5",
        "M7.5 19 A14 14 0 0 0 8.5 14.5 A3.5 3.5 0 0 1 15.5 14.5 A16 16 0 0 1 14.8 20",
        "M12 14.5 A18 18 0 0 1 11 20.5",
    )

    val ArrowUp = icon("ArrowUp", "M12 19 V5 M6.5 10.5 L12 5 L17.5 10.5")
    val ArrowDown = icon("ArrowDown", "M12 5 V19 M6.5 13.5 L12 19 L17.5 13.5")
    val ChevronDown = icon("ChevronDown", "M6.5 9.5 L12 15 L17.5 9.5")
    val ChevronRight = icon("ChevronRight", "M9.5 6.5 L15 12 L9.5 17.5")
    val ArrowLeft = icon("ArrowLeft", "M19 12 H5 M10.5 6.5 L5 12 L10.5 17.5")
    val ArrowRight = icon("ArrowRight", "M5 12 H19 M13.5 6.5 L19 12 L13.5 17.5")

    private const val SCREEN = "M5 3 H19 A2 2 0 0 1 21 5 V11 A2 2 0 0 1 19 13 H5 A2 2 0 0 1 3 11 V5 A2 2 0 0 1 5 3 Z"

    /** Send to remote: an arrow up into its screen. */
    val SendFile = icon("SendFile", SCREEN, "M12 21.5 V16.5 M8.5 20 L12 16.5 L15.5 20")

    /** Get from remote: an arrow down out of its screen. */
    val GetFile = icon("GetFile", SCREEN, "M12 16.5 V21.5 M8.5 18 L12 21.5 L15.5 18")

    val Folder = icon("Folder", "M3 7.5 A1.5 1.5 0 0 1 4.5 6 H9 L11 8 H19.5 A1.5 1.5 0 0 1 21 9.5 V17.5 A1.5 1.5 0 0 1 19.5 19 H4.5 A1.5 1.5 0 0 1 3 17.5 Z")

    /** A sheet of paper with a folded corner. */
    val File = icon("File", "M7.5 3.5 H13.5 L18 8 V19 A1.5 1.5 0 0 1 16.5 20.5 H7.5 A1.5 1.5 0 0 1 6 19 V5 A1.5 1.5 0 0 1 7.5 3.5 Z", "M13.5 3.5 V8 H18")

    /** A disk drive, seen from the front. */
    val Drive = icon("Drive", "M4 14 H20 V18 A1.5 1.5 0 0 1 18.5 19.5 H5.5 A1.5 1.5 0 0 1 4 18 Z", "M4 14 L6.3 5.6 A1.5 1.5 0 0 1 7.8 4.5 H16.2 A1.5 1.5 0 0 1 17.7 5.6 L20 14", "M16.5 16.8 H16.6")
    val Search = icon("Search", "M10.5 4 A6.5 6.5 0 1 1 10.5 17 A6.5 6.5 0 1 1 10.5 4 Z", "M15.3 15.3 L20 20")

    /** Sorting: lines from long to short, and the way they run. */
    val Sort = icon("Sort", "M4 7 H13 M4 12 H10 M4 17 H7", "M17.5 6 V18 M14.5 15 L17.5 18 L20.5 15")
    val Close = icon("Close", "M6 6 L18 18 M18 6 L6 18")
    val LeaveFullScreen = icon("LeaveFullScreen", "M9 4 V9 H4 M15 4 V9 H20 M4 15 H9 V20 M20 15 H15 V20")
    val FullScreen = icon("FullScreen", "M4 9 V4 H9 M15 4 H20 V9 M20 15 V20 H15 M9 20 H4 V15")

    /** A service on a computer's network: a globe. */
    /** A computer without a screen: a box that passes services on. */
    val Gateway = icon("Gateway", "M5 4.5 H19 A2 2 0 0 1 21 6.5 V9.5 A2 2 0 0 1 19 11.5 H5 A2 2 0 0 1 3 9.5 V6.5 A2 2 0 0 1 5 4.5 Z", "M5 12.5 H19 A2 2 0 0 1 21 14.5 V17.5 A2 2 0 0 1 19 19.5 H5 A2 2 0 0 1 3 17.5 V14.5 A2 2 0 0 1 5 12.5 Z", "M6.5 8 H7.5 M6.5 16 H7.5")

    /** A service for an SSH client or another app: a prompt in a window. */
    val Terminal = icon("Terminal", "M5 4.5 H19 A2 2 0 0 1 21 6.5 V17.5 A2 2 0 0 1 19 19.5 H5 A2 2 0 0 1 3 17.5 V6.5 A2 2 0 0 1 5 4.5 Z", "M7 9.5 L10 12 L7 14.5 M12.5 15 H16.5")

    val Prompt = icon("Prompt", "M5 7 L11 12 L5 17 M13 17.5 H19.5")
    val Stop = icon("Stop", "M7 7 H17 V17 H7 Z")
    val Web = icon("Web", "M12 3.5 A8.5 8.5 0 1 1 12 20.5 A8.5 8.5 0 1 1 12 3.5 Z", "M3.5 12 H20.5", "M12 3.5 C8.6 7.2 8.6 16.8 12 20.5 C15.4 16.8 15.4 7.2 12 3.5")
}
