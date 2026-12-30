package net.zorglub.karst

import android.annotation.SuppressLint
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.os.Handler
import android.os.Looper
import android.text.InputType
import android.util.Base64
import android.view.ViewGroup
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.webkit.JavascriptInterface
import android.webkit.WebView
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.util.concurrent.Executors

/**
 * The page that draws the terminal. Its keyboard is asked for plain keys: a keyboard that
 * guesses words holds letters back and sends them again, which a shell cannot use.
 */
private class TermView(context: Context) : WebView(context) {
    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection? {
        val connection = super.onCreateInputConnection(outAttrs)
        outAttrs.inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        outAttrs.imeOptions = outAttrs.imeOptions or EditorInfo.IME_FLAG_NO_EXTRACT_UI or EditorInfo.IME_FLAG_NO_FULLSCREEN
        return connection
    }
}

/**
 * The line between the terminal's page and the terminal on the computer. The terminal itself
 * stays on the computer: after a break this line is made again and shows where it stood.
 */
internal class TerminalLink(
    private val context: Context,
    private val keeper: TunnelKeeper,
    private val serviceId: String,
    private val onState: (ended: Boolean, problem: String?) -> Unit,
    private val onOpen: () -> Unit,
) {
    private val main = Handler(Looper.getMainLooper())
    private val typing = Executors.newSingleThreadExecutor()
    var page: WebView? = null
    @Volatile private var conn: Tunnel.Conn? = null
    @Volatile private var cols = 80
    @Volatile private var rows = 24
    @Volatile private var closed = false
    @Volatile private var running = false

    private fun script(code: String) = main.post { if (!closed) page?.evaluateJavascript(code, null) }

    @JavascriptInterface
    fun ready(c: Int, r: Int) {
        cols = c
        rows = r
        start()
    }

    @JavascriptInterface
    fun keys(text: String) {
        val bytes = runCatching { Base64.decode(text, Base64.DEFAULT) }.getOrNull() ?: return
        typing.execute { runCatching { conn?.write(bytes, 0, bytes.size) } }
    }

    @JavascriptInterface
    fun size(c: Int, r: Int) {
        cols = c
        rows = r
        typing.execute { runCatching { conn?.say(JSONObject().put("t", "size").put("cols", c).put("rows", r)) } }
    }

    @JavascriptInterface
    fun paste(): String {
        val clip = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        return runCatching { clip.primaryClip?.getItemAt(0)?.coerceToText(context)?.toString() }.getOrNull() ?: ""
    }

    /** A web address from the terminal, opened in the phone's browser. Nothing but web addresses. */
    @JavascriptInterface
    fun open(address: String) {
        val uri = runCatching { android.net.Uri.parse(address.trim()) }.getOrNull() ?: return
        if (uri.scheme?.lowercase() !in listOf("http", "https")) return
        main.post { runCatching { context.startActivity(android.content.Intent(android.content.Intent.ACTION_VIEW, uri).addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK)) } }
    }

    @JavascriptInterface
    fun copy(text: String) {
        val clip = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        main.post { runCatching { clip.setPrimaryClip(ClipData.newPlainText("Karst", text)) } }
    }

    /** Ends the terminal on the computer for good. */
    fun kill() = typing.execute { runCatching { conn?.say(JSONObject().put("t", "kill")) } }

    @Synchronized
    fun start() {
        if (running || closed) return
        running = true
        onState(false, null)
        Thread({ run() }, "karst-terminal").start()
    }

    private fun run() {
        try {
            while (!closed) {
                val tunnel = keeper.current(15_000)
                if (tunnel == null) {
                    Thread.sleep(300)
                    continue
                }
                val c = try {
                    tunnel.open(serviceId, JSONObject().put("cols", cols).put("rows", rows))
                } catch (e: IOException) {
                    when (e.message) {
                        // The tunnel went away under it: the next one is waited for.
                        "closed" -> {
                            Thread.sleep(300)
                            continue
                        }
                        "nobody" -> return onState(true, "No user signed in.")
                        "busy" -> return onState(true, "Too many terminals.")
                        "unknown" -> return onState(true, "Service removed.")
                        else -> return onState(true, "Terminal not started.")
                    }
                }
                conn = c
                // The page may have found its size while the computer was asked.
                runCatching { c.say(JSONObject().put("t", "size").put("cols", cols).put("rows", rows)) }
                // The computer sends what was on the screen: this page starts clean.
                script("fresh(${c.os == "windows"})")
                onOpen()
                var ended = false
                while (!closed) {
                    val first = c.read()
                    if (first == null) {
                        ended = true
                        break
                    }
                    val all = ByteArrayOutputStream(first.size)
                    all.write(first)
                    while (all.size() < 48_000) {
                        val more = c.read(2) ?: break
                        if (more.isEmpty()) break
                        all.write(more)
                    }
                    script("feed('${Base64.encodeToString(all.toByteArray(), Base64.NO_WRAP)}')")
                }
                conn = null
                c.close()
                // The end of the bytes with the tunnel still standing: the program has ended.
                if (ended && tunnel.state == Tunnel.State.CONNECTED) return onState(true, null)
            }
        } catch (e: InterruptedException) {
            // Closed.
        } finally {
            running = false
        }
    }

    fun close() {
        closed = true
        typing.execute { runCatching { conn?.close() } }
        typing.shutdown()
    }
}

/** A terminal on a computer: its shell, kept there, shown and typed into here. */
@SuppressLint("SetJavaScriptEnabled")
@Composable
fun TerminalScreen(host: Host, service: Service, locked: Boolean, onExit: () -> Unit) {
    val context = LocalContext.current
    var phase by remember { mutableStateOf(TunnelKeeper.Phase.CONNECTING) }
    var problem by remember { mutableStateOf<String?>(null) }
    var ended by remember { mutableStateOf(false) }
    var why by remember { mutableStateOf<String?>(null) }
    var shown by remember { mutableStateOf(false) }
    var ending by remember { mutableStateOf(false) }
    val main = remember { Handler(Looper.getMainLooper()) }

    val keeper = remember {
        var k: TunnelKeeper? = null
        k = TunnelKeeper(context.applicationContext, host) {
            k?.let { phase = it.phase; problem = it.problem }
        }
        k
    }
    val link = remember {
        TerminalLink(context.applicationContext, keeper, service.id, { e, p ->
            main.post {
                ended = e
                why = p
            }
        }, { main.post { shown = true } })
    }
    val web = remember {
        TermView(context).apply {
            layoutParams = ViewGroup.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)
            settings.javaScriptEnabled = true
            settings.allowFileAccess = false
            settings.allowContentAccess = false
            settings.setSupportZoom(false)
            // The phone's font size setting would make the letters wider than the columns they are counted in.
            settings.textZoom = 100
            // Keeps the size of the letters the person chose.
            settings.domStorageEnabled = true
            setBackgroundColor(0xFF0E1115.toInt())
            isFocusable = true
            isFocusableInTouchMode = true
            // Only Karst's own page is ever shown here; it talks to nothing but this app.
            addJavascriptInterface(link, "KarstApp")
            link.page = this
        }
    }
    DisposableEffect(Unit) {
        keeper.start()
        web.loadUrl("file:///android_asset/term/index.html")
        onDispose {
            link.close()
            keeper.close()
            (web.parent as? ViewGroup)?.removeView(web)
            web.destroy()
        }
    }
    // Full screen: the bar and the phone's own bars make room for the terminal. An icon in the
    // top right corner brings them back.
    var full by remember { mutableStateOf(false) }
    val window = remember { generateSequence(context) { (it as? android.content.ContextWrapper)?.baseContext }.filterIsInstance<android.app.Activity>().firstOrNull()?.window }
    DisposableEffect(full) {
        val bars = window?.let { androidx.core.view.WindowCompat.getInsetsController(it, it.decorView) }
        if (full) {
            bars?.systemBarsBehavior = androidx.core.view.WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            bars?.hide(androidx.core.view.WindowInsetsCompat.Type.systemBars())
        }
        onDispose { if (full) bars?.show(androidx.core.view.WindowInsetsCompat.Type.systemBars()) }
    }
    BackHandler(enabled = !locked) { if (full) full = false else onExit() }

    Box(Modifier.fillMaxSize().background(Bar).safeDrawingPadding()) {
    Column(Modifier.fillMaxSize()) {
        if (!full) Row(Modifier.fillMaxWidth().height(52.dp), verticalAlignment = Alignment.CenterVertically) {
            IconButton(onClick = onExit) { Icon(KarstIcons.Close, "Close", tint = Color.White) }
            Column(Modifier.weight(1f).padding(horizontal = 4.dp)) {
                Text(service.name, color = Color.White, fontSize = 16.sp, fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = TextOverflow.Ellipsis)
                Text(host.name, color = StoneLight, fontSize = 12.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
            }
            val live = shown && !ended && phase == TunnelKeeper.Phase.CONNECTED
            IconButton(enabled = live, onClick = { ending = true }) { Icon(KarstIcons.Stop, "End terminal", tint = if (live) Color.White else BarOff) }
            IconButton(onClick = { full = true }) { Icon(KarstIcons.FullScreen, "Full screen", tint = Color.White) }
        }
        if (shown && !ended && phase != TunnelKeeper.Phase.CONNECTED) {
            Row(Modifier.fillMaxWidth().background(BarPanel).padding(start = 16.dp, end = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                Text(
                    if (phase == TunnelKeeper.Phase.CONNECTING) "Connection lost. Reconnecting…" else problem ?: Tunnel.LOST,
                    color = Color.White, fontSize = 14.sp, modifier = Modifier.weight(1f).padding(vertical = 12.dp),
                )
                if (phase == TunnelKeeper.Phase.FAILED) TextButton(onClick = { keeper.retry() }) { Text("Retry") }
            }
        }
        if (ended) {
            Row(Modifier.fillMaxWidth().background(BarPanel).padding(start = 16.dp, end = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                Text(why ?: "Terminal ended.", color = Color.White, fontSize = 14.sp, modifier = Modifier.weight(1f).padding(vertical = 12.dp))
                TextButton(onClick = { link.start() }) { Text(if (why == null) "Start again" else "Retry") }
            }
        }
        Box(Modifier.weight(1f).fillMaxWidth().background(Bar), contentAlignment = Alignment.Center) {
            if (!locked) AndroidView(factory = { (web.parent as? ViewGroup)?.removeView(web); web }, modifier = Modifier.fillMaxSize())
            if (!shown && !ended) {
                if (phase == TunnelKeeper.Phase.FAILED) {
                    Column(Modifier.fillMaxSize().background(Bar), horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = androidx.compose.foundation.layout.Arrangement.Center) {
                        Text(problem ?: Tunnel.LOST, color = Color.White, fontSize = 16.sp)
                        OutlinedButton(onClick = { keeper.retry() }, modifier = Modifier.padding(top = 16.dp)) { Text("Retry") }
                    }
                } else {
                    Column(Modifier.fillMaxSize().background(Bar), horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = androidx.compose.foundation.layout.Arrangement.Center) {
                        CircularProgressIndicator(Modifier.size(32.dp), strokeWidth = 3.dp)
                        Text("Connecting…", color = StoneLight, fontSize = 16.sp, modifier = Modifier.padding(top = 16.dp))
                    }
                }
            }
        }
    }
        if (full) Box(
            Modifier.align(Alignment.TopEnd).padding(6.dp).size(40.dp)
                .background(Color.Black.copy(alpha = 0.55f), androidx.compose.foundation.shape.RoundedCornerShape(20.dp))
                .clickable(role = androidx.compose.ui.semantics.Role.Button) { full = false },
            contentAlignment = Alignment.Center,
        ) {
            Icon(KarstIcons.LeaveFullScreen, "Leave full screen", tint = Color.White, modifier = Modifier.size(22.dp))
        }
    }

    if (ending) {
        AlertDialog(
            onDismissRequest = { ending = false },
            title = { Text("End terminal?") },
            text = { Text("Running programs stop.") },
            confirmButton = { TextButton(onClick = { ending = false; link.kill() }) { Text("End") } },
            dismissButton = { TextButton(onClick = { ending = false }) { Text("Cancel") } },
        )
    }
}
