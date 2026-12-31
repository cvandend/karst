package net.getkarst.app

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.graphics.Bitmap
import android.os.Build
import android.os.Handler
import android.os.Looper
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.google.zxing.BarcodeFormat
import com.google.zxing.EncodeHintType
import com.google.zxing.qrcode.QRCodeWriter
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.withTimeout
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import org.json.JSONArray
import org.json.JSONObject
import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.SecretKeySpec

/**
 * One device of a person passes their computers on to another of their devices.
 *
 * The device that has the computers shows a code: its own public key and a secret made for
 * this once. The other device reads the code (the camera, or pasted text), and the two talk
 * through the relay, every message sealed with that secret, so the relay can neither read
 * nor change them. The first device answers with its list of computers and a signed note,
 * "this device is mine too". A computer that knows the first device accepts that note the
 * first time the new device connects.
 */
object Share {
    /** How long the note may be used, in days. The computers refuse a longer one. */
    private const val DAYS = 30L
    private const val MARK: Byte = 1

    private const val CODE_MS = 15 * 60_000L
    private var secret: ByteArray? = null
    private var madeAt = 0L

    /** The secret of the code that is shown. It stays the same for a while, so that a code that was
     *  copied still works after the sheet was closed and opened again. */
    fun secret(): ByteArray {
        val now = android.os.SystemClock.elapsedRealtime()
        secret?.let { if (now - madeAt < CODE_MS) return it }
        madeAt = now
        return ByteArray(16).also { SecureRandom().nextBytes(it); secret = it }
    }

    /** The code has done its work; the next one is new. */
    fun used() { secret = null }

    /** The relay the two devices meet at: the one of this device's first computer. */
    fun relay(context: Context): String = Store(context).hosts().firstOrNull { isRelay(it.relay) }?.relay ?: ""

    fun code(secret: ByteArray, relay: String): String = Crypto.b64(Crypto.publicKey() + secret + byteArrayOf(SHARE_WITH_RELAY) + relay.toByteArray())

    /** The giving device's key and the secret, when [code] is a code of this kind. */
    fun parse(code: String): Triple<ByteArray, ByteArray, String>? {
        val raw = runCatching { Crypto.unb64(code.filterNot { it.isWhitespace() }) }.getOrNull() ?: return null
        if (raw.size < 82 || raw[0].toInt() != 4) return null
        // A code from an older Karst ends after the mark; the two then meet where they always did.
        val relay = when {
            raw.size == 82 && raw[81] == MARK -> LEGACY_RELAY
            raw.size > 82 && raw[81] == SHARE_WITH_RELAY -> String(raw.copyOfRange(82, raw.size))
            else -> return null
        }
        return Triple(raw.copyOfRange(0, 65), raw.copyOfRange(65, 81), relay)
    }

    /** The asking browser's key, the secret and the relay, when [code] is a browser's code. */
    fun parseAsk(code: String): Triple<ByteArray, ByteArray, String>? {
        val raw = runCatching { Crypto.unb64(code.filterNot { it.isWhitespace() }) }.getOrNull() ?: return null
        if (raw.size <= 82 || raw[0].toInt() != 4 || raw[81] != ASK_WITH_RELAY) return null
        val relay = String(raw.copyOfRange(82, raw.size))
        return if (isRelay(relay)) Triple(raw.copyOfRange(0, 65), raw.copyOfRange(65, 81), relay) else null
    }

    private fun key(secret: ByteArray) = SecretKeySpec(Crypto.sha256("karst1|share|".toByteArray() + secret), "AES")

    fun seal(secret: ByteArray, what: JSONObject): JSONObject {
        val nonce = ByteArray(12).also { SecureRandom().nextBytes(it) }
        val cipher = Cipher.getInstance("AES/GCM/NoPadding").apply { init(Cipher.ENCRYPT_MODE, key(secret), GCMParameterSpec(128, nonce)) }
        return JSONObject().put("n", Crypto.b64(nonce)).put("c", Crypto.b64(cipher.doFinal(what.toString().toByteArray())))
    }

    fun open(secret: ByteArray, sealed: JSONObject): JSONObject? = runCatching {
        val cipher = Cipher.getInstance("AES/GCM/NoPadding").apply {
            init(Cipher.DECRYPT_MODE, key(secret), GCMParameterSpec(128, Crypto.unb64(sealed.getString("n"))))
        }
        JSONObject(String(cipher.doFinal(Crypto.unb64(sealed.getString("c")))))
    }.getOrNull()

    /** A device's name as the computers will list it. */
    fun tidy(name: String): String = name.filterNot { it.isISOControl() }.take(60).ifBlank { "Device" }

    /** The signed note for the device with [pub], and the computers of this one. */
    fun bundle(context: Context, pub: String, name: String): JSONObject {
        val store = Store(context)
        val exp = System.currentTimeMillis() / 1000 + DAYS * 86400
        val hosts = JSONArray()
        store.hosts().forEach { h ->
            hosts.put(JSONObject().put("id", h.id).put("name", h.name).put("pub", h.pub).put("relay", h.relay).put("screen", h.screen).put("macs", JSONArray(store.macs(h.id))).put("net", store.net(h.id)))
        }
        val note = JSONObject().put("by", Crypto.b64(Crypto.publicKey())).put("name", name).put("exp", exp)
            .put("sig", Crypto.sign("karst1|vouch|$pub|$exp|$name"))
        return JSONObject().put("hosts", hosts).put("vouch", note)
    }
}

/**
 * The giving side: waits at the relay, under this device's own key, for the other device. Android
 * cuts the connection of an app that is not on screen, so it is made again until [close].
 */
class ShareOffer(private val context: Context, private val secret: ByteArray, private val relay: String, private val onAdded: (String) -> Unit, private val onOnline: (Boolean) -> Unit) {
    private val main = Handler(Looper.getMainLooper())
    private val pub = Crypto.publicKey()
    private val id = Crypto.hostId(pub)
    private var closed = false
    @Volatile private var socket: WebSocket? = null
    private val again = Runnable { start() }

    /** Connects, or connects anew: a connection from before a pause may be dead without saying so. */
    fun start() {
        if (closed) return
        main.removeCallbacks(again)
        val old = socket
        socket = null
        old?.close(1000, null)
        socket = Relay.http.newWebSocket(
            relayRequest(relay, "host", id),
            object : WebSocketListener() {
                override fun onMessage(webSocket: WebSocket, text: String) {
                    val msg = runCatching { JSONObject(text) }.getOrNull() ?: return
                    when (msg.optString("t")) {
                        "ready" -> main.post { if (!closed) onOnline(true) }
                        "challenge" -> webSocket.send(
                            JSONObject().put("t", "auth").put("pub", Crypto.b64(pub))
                                .put("sig", Crypto.sign("karst1|host-auth|$id|${msg.optString("nonce")}")).toString(),
                        )
                        "msg" -> {
                            val d = msg.optJSONObject("d") ?: return
                            if (d.optString("t") != "join") return
                            // Only the device that read the code can have sealed this.
                            val ask = Share.open(secret, d) ?: return
                            val theirs = ask.optString("pub")
                            if (runCatching { Crypto.unb64(theirs).size }.getOrNull() != 65) return
                            val name = Share.tidy(ask.optString("name"))
                            val answer = Share.seal(secret, Share.bundle(context, theirs, name)).put("t", "joined")
                            webSocket.send(JSONObject().put("t", "msg").put("to", msg.optString("from")).put("d", answer).toString())
                            main.post { if (!closed) onAdded(name) }
                        }
                    }
                }

                override fun onClosed(webSocket: WebSocket, code: Int, reason: String) = lost(webSocket)
                override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) = lost(webSocket)
            },
        )
    }

    private fun lost(which: WebSocket) {
        main.post {
            if (closed || which !== socket) return@post
            onOnline(false)
            main.removeCallbacks(again)
            main.postDelayed(again, 3000)
        }
    }

    fun close() {
        closed = true
        main.removeCallbacks(again)
        socket?.close(1000, null)
    }
}

/** The receiving side: takes over the computers of the device that made [code]. */
suspend fun joinShare(context: Context, code: String): List<Host> {
    val (giver, secret, meetAt) = Share.parse(code) ?: throw KarstException("That doesn't look like a code from Karst.")
    if (!isRelay(meetAt)) throw KarstException("This code comes from an older Karst. Please update Karst on your other device first.")
    val events = Channel<JSONObject>(Channel.UNLIMITED)
    val closed = CompletableDeferred<Unit>()
    val relay = Relay(meetAt, Crypto.hostId(giver), { events.trySend(it) }, { closed.complete(Unit); events.close() })
    val waiting = "Open “Add another device” on your other device and keep it open, then tap “Pair” again."
    try {
        return withTimeout(15_000) {
            var sent = false
            for (ev in events) {
                when (ev.optString("t")) {
                    "hello" -> if (ev.optBoolean("online") && !sent) {
                        sent = true
                        val me = JSONObject().put("pub", Crypto.b64(Crypto.publicKey())).put("name", Share.tidy(Build.MODEL))
                        relay.send(Share.seal(secret, me).put("t", "join"))
                    } else if (!sent) {
                        throw KarstException(waiting)
                    }
                    "offline" -> throw KarstException(waiting)
                    "account" -> throw KarstException(Account.text(ev.optString("why")))
                    "msg" -> {
                        val d = ev.getJSONObject("d")
                        val got = (if (d.optString("t") == "joined") Share.open(secret, d) else null)
                            ?: throw KarstException("Your other device's answer could not be trusted.")
                        val store = Store(context)
                        val list = got.optJSONArray("hosts") ?: JSONArray()
                        val hosts = (0 until list.length()).map { list.getJSONObject(it) }.map { h ->
                            val host = Host(h.getString("id"), h.getString("name"), h.getString("pub"), h.optString("relay").takeIf(::isRelay) ?: meetAt, h.optBoolean("screen", true))
                            // Only a computer whose key belongs to its name on the relay is taken.
                            if (Crypto.hostId(Crypto.unb64(host.pub)) != host.id) throw KarstException("Your other device's answer could not be trusted.")
                            store.add(host)
                            h.optJSONArray("macs")?.let { m -> store.setMacs(host.id, (0 until m.length()).map { i -> m.optString(i) }.filter { it.isNotEmpty() }) }
                            store.setNet(host.id, h.optString("net"))
                            host
                        }
                        got.optJSONObject("vouch")?.let { store.vouch = it }
                        return@withTimeout hosts
                    }
                }
            }
            throw KarstException("We couldn't reach the server. Please check your connection.")
        }
    } catch (e: kotlinx.coroutines.TimeoutCancellationException) {
        throw KarstException("Your other device didn't answer in time.")
    } finally {
        relay.close()
    }
}

/**
 * One sealed question to the browser that shows [code], and its sealed answer. The browser
 * waits at the relay under its own key, the way a computer does.
 */
private suspend fun askBrowser(code: String, type: String, what: JSONObject, answerType: String): JSONObject {
    val (asker, secret, meetAt) = Share.parseAsk(code) ?: throw KarstException("That doesn't look like a code from Karst.")
    val events = Channel<JSONObject>(Channel.UNLIMITED)
    val relay = Relay(meetAt, Crypto.hostId(asker), { events.trySend(it) }, { events.close() })
    val waiting = "The browser isn't showing this code any more. Please open “Add computer” there again."
    try {
        return withTimeout(15_000) {
            var sent = false
            for (ev in events) {
                when (ev.optString("t")) {
                    "hello" -> if (ev.optBoolean("online") && !sent) {
                        sent = true
                        relay.send(Share.seal(secret, what).put("t", type))
                    } else if (!sent) {
                        throw KarstException(waiting)
                    }
                    "offline" -> throw KarstException(waiting)
                    "account" -> throw KarstException(Account.text(ev.optString("why")))
                    "msg" -> {
                        val d = ev.getJSONObject("d")
                        return@withTimeout (if (d.optString("t") == answerType) Share.open(secret, d) else null)
                            ?: throw KarstException("The browser's answer could not be trusted.")
                    }
                }
            }
            throw KarstException("We couldn't reach the server. Please check your connection.")
        }
    } catch (e: kotlinx.coroutines.TimeoutCancellationException) {
        throw KarstException("The browser didn't answer in time.")
    } finally {
        relay.close()
    }
}

/** What the browser that shows [code] calls itself. */
suspend fun askingBrowser(code: String): String = Share.tidy(askBrowser(code, "who", JSONObject(), "me").optString("name"))

/** Passes this device's computers on to the browser that shows [code]. */
suspend fun grantBrowser(context: Context, code: String, name: String) {
    val (asker, _, _) = Share.parseAsk(code) ?: throw KarstException("That doesn't look like a code from Karst.")
    askBrowser(code, "grant", Share.bundle(context, Crypto.b64(asker), name), "granted")
}

private fun qr(text: String): Bitmap {
    val size = 720
    val bits = QRCodeWriter().encode(text, BarcodeFormat.QR_CODE, size, size, mapOf(EncodeHintType.MARGIN to 2))
    val pixels = IntArray(size * size) { if (bits[it % size, it / size]) 0xFF000000.toInt() else 0xFFFFFFFF.toInt() }
    return Bitmap.createBitmap(pixels, size, size, Bitmap.Config.ARGB_8888)
}

/** The content of the bottom sheet that shows the code to the other device. */
@Composable
fun ShareSheet() {
    val context = LocalContext.current
    val secret = remember { Share.secret() }
    val meetAt = remember { Share.relay(context) }
    val code = remember { Share.code(secret, meetAt) }
    val picture = remember { qr("karst:$code").asImageBitmap() }
    var added by remember { mutableStateOf<String?>(null) }
    var lost by remember { mutableStateOf(false) }
    var copied by remember { mutableStateOf(false) }
    val lifecycle = androidx.compose.ui.platform.LocalLifecycleOwner.current.lifecycle
    DisposableEffect(Unit) {
        val offer = ShareOffer(context, secret, meetAt, onAdded = { added = it; Share.used() }, onOnline = { lost = !it })
        // Called at once, and again each time Karst comes back on screen.
        val watcher = androidx.lifecycle.LifecycleEventObserver { _, event -> if (event == androidx.lifecycle.Lifecycle.Event.ON_START) offer.start() }
        lifecycle.addObserver(watcher)
        onDispose { lifecycle.removeObserver(watcher); offer.close() }
    }
    Column(
        Modifier.fillMaxWidth().navigationBarsPadding().padding(horizontal = 24.dp).padding(bottom = 24.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Text("Add another device", fontSize = 22.sp, fontWeight = FontWeight.SemiBold, modifier = Modifier.fillMaxWidth())
        Text(
            "Open Karst on your other device, tap “Add a computer” and scan this code. Keep this open until it is added.",
            fontSize = 15.sp, lineHeight = 21.sp, modifier = Modifier.fillMaxWidth().padding(top = 8.dp, bottom = 16.dp),
        )
        Image(picture, "The code for your other device", Modifier.size(240.dp).background(Color.White, RoundedCornerShape(12.dp)).padding(6.dp))
        Row(Modifier.fillMaxWidth().padding(top = 12.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(
                when {
                    added != null -> "$added can now reach your computers."
                    lost -> "We couldn't reach the server. Please check your connection."
                    copied -> "The code is copied. Come back here before you tap “Pair” there."
                    else -> "Waiting for your other device…"
                },
                color = if (added != null) Accent else StoneLight, fontSize = 15.sp, lineHeight = 21.sp, textAlign = TextAlign.Start,
                modifier = Modifier.weight(1f),
            )
            IconButton(onClick = {
                (context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager).setPrimaryClip(ClipData.newPlainText("Karst", code))
                copied = true
            }) { Icon(KarstIcons.Copy, "Copy the code", tint = Ink) }
        }
    }
}
