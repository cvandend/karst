package net.getkarst.app

import android.content.Context
import android.os.Build
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.withTimeout
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import org.json.JSONArray
import org.json.JSONObject
import java.math.BigInteger
import java.security.AlgorithmParameters
import java.security.KeyFactory
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.MessageDigest
import java.security.PrivateKey
import java.security.Signature
import java.security.interfaces.ECPublicKey
import java.security.spec.ECGenParameterSpec
import java.security.spec.ECParameterSpec
import java.security.spec.ECPoint
import java.security.spec.ECPublicKeySpec
import java.util.concurrent.TimeUnit
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec

/**
 * Everyone runs their own Karst Relay, and a computer's pairing code says where its relay is.
 * Computers that were paired before the codes said so are looked for at this address; it is
 * empty unless the app was built with one (karst.legacyRelay in a Gradle properties file).
 */
val LEGACY_RELAY: String = BuildConfig.LEGACY_RELAY

/** In a code, after the key and the secret: the relay's address follows. */
const val PAIR_WITH_RELAY: Byte = 2
const val SHARE_WITH_RELAY: Byte = 3
/** A browser's code: it asks a device that has the computers to pass them on. */
const val ASK_WITH_RELAY: Byte = 4

/** This phone's key lives in the Android Keystore and cannot be copied off the phone. */
object Crypto {
    private const val ALIAS = "karst-device"
    private const val FLAGS = Base64.URL_SAFE or Base64.NO_PADDING or Base64.NO_WRAP

    fun b64(b: ByteArray): String = Base64.encodeToString(b, FLAGS)
    fun unb64(s: String): ByteArray = Base64.decode(s.trim(), FLAGS)
    fun hex(b: ByteArray) = b.joinToString("") { "%02x".format(it) }
    fun sha256(b: ByteArray): ByteArray = MessageDigest.getInstance("SHA-256").digest(b)
    fun hostId(hostPub: ByteArray) = hex(sha256(hostPub)).substring(0, 32)
    fun nonce(): String = hex(ByteArray(16).also { java.security.SecureRandom().nextBytes(it) })

    private fun store(): KeyStore {
        val ks = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        if (!ks.containsAlias(ALIAS)) {
            KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, "AndroidKeyStore").apply {
                initialize(
                    KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_SIGN)
                        .setAlgorithmParameterSpec(ECGenParameterSpec("secp256r1"))
                        .setDigests(KeyProperties.DIGEST_SHA256)
                        .build()
                )
                generateKeyPair()
            }
        }
        return ks
    }

    private fun fixed(n: BigInteger): ByteArray {
        val raw = n.toByteArray()
        val out = ByteArray(32)
        val take = minOf(raw.size, 32)
        System.arraycopy(raw, raw.size - take, out, 32 - take, take)
        return out
    }

    /** Uncompressed point: 0x04, x, y. */
    fun publicKey(): ByteArray {
        val w = (store().getCertificate(ALIAS).publicKey as ECPublicKey).w
        return byteArrayOf(4) + fixed(w.affineX) + fixed(w.affineY)
    }

    fun sign(text: String): String {
        val der = Signature.getInstance("SHA256withECDSA").run {
            initSign(store().getKey(ALIAS, null) as PrivateKey)
            update(text.toByteArray())
            sign()
        }
        // Android gives a DER structure; the wire format is r and s, 32 bytes each.
        var i = 3
        val rLen = der[i].toInt(); i += 1
        val r = BigInteger(der.copyOfRange(i, i + rLen)); i += rLen + 1
        val sLen = der[i].toInt(); i += 1
        val s = BigInteger(der.copyOfRange(i, i + sLen))
        return b64(fixed(r) + fixed(s))
    }

    fun verify(pub: ByteArray, text: String, sig: String): Boolean = try {
        val raw = unb64(sig)
        require(pub.size == 65 && raw.size == 64)
        val params = AlgorithmParameters.getInstance("EC").run {
            init(ECGenParameterSpec("secp256r1"))
            getParameterSpec(ECParameterSpec::class.java)
        }
        val point = ECPoint(BigInteger(1, pub.copyOfRange(1, 33)), BigInteger(1, pub.copyOfRange(33, 65)))
        val key = KeyFactory.getInstance("EC").generatePublic(ECPublicKeySpec(point, params))
        val r = BigInteger(1, raw.copyOfRange(0, 32)).toByteArray()
        val s = BigInteger(1, raw.copyOfRange(32, 64)).toByteArray()
        val body = byteArrayOf(2, r.size.toByte()) + r + byteArrayOf(2, s.size.toByte()) + s
        val der = byteArrayOf(0x30, body.size.toByte()) + body
        Signature.getInstance("SHA256withECDSA").run {
            initVerify(key)
            update(text.toByteArray())
            verify(der)
        }
    } catch (e: Exception) {
        false
    }

    fun hmac(secret: ByteArray, text: String): ByteArray =
        Mac.getInstance("HmacSHA256").run { init(SecretKeySpec(secret, "HmacSHA256")); doFinal(text.toByteArray()) }
}

/** A paired computer. [relay] is the address of the Karst Relay it waits at. */
/** [screen] is false for a computer that only passes services on (Karst on Linux, Home Assistant). */
data class Host(val id: String, val name: String, val pub: String, val relay: String = LEGACY_RELAY, val screen: Boolean = true)

class Store(context: Context) {
    private val prefs = context.getSharedPreferences("karst", Context.MODE_PRIVATE)

    /** The computers whose rows are shown in the list. A computer starts closed. */
    fun expanded(): Set<String> = prefs.getStringSet("expanded", emptySet())?.toSet() ?: emptySet()
    fun setExpanded(ids: Set<String>) = prefs.edit().putStringSet("expanded", ids.toSet()).apply()

    fun hosts(): List<Host> {
        val arr = JSONArray(prefs.getString("hosts", "[]"))
        return (0 until arr.length()).map { arr.getJSONObject(it) }.map { Host(it.getString("id"), it.getString("name"), it.getString("pub"), it.optString("relay").ifEmpty { LEGACY_RELAY }, it.optBoolean("screen", true)) }
    }

    private fun save(list: List<Host>) {
        val arr = JSONArray()
        list.forEach { arr.put(JSONObject().put("id", it.id).put("name", it.name).put("pub", it.pub).put("relay", it.relay).put("screen", it.screen)) }
        prefs.edit().putString("hosts", arr.toString()).apply()
    }

    fun add(host: Host) = save(hosts().filter { it.id != host.id } + host)
    /** The order of the list, as the person arranged it. A computer that is not named stays last. */
    fun reorder(ids: List<String>) = save(hosts().sortedBy { h -> ids.indexOf(h.id).let { if (it < 0) Int.MAX_VALUE else it } })
    fun remove(host: Host) {
        save(hosts().filter { it.id != host.id })
        prefs.edit().remove("services.${host.id}").apply()
    }

    /** What a computer offers on its network, as it last said. */
    fun services(hostId: String): List<Service> {
        val arr = runCatching { JSONArray(prefs.getString("services.$hostId", "[]")) }.getOrDefault(JSONArray())
        return (0 until arr.length()).mapNotNull { arr.optJSONObject(it) }.map { Service(it.optString("id"), it.optString("name"), it.optString("url")) }
    }

    fun setServices(hostId: String, list: List<Service>) {
        if (list == services(hostId)) return
        val arr = JSONArray()
        list.forEach { arr.put(JSONObject().put("id", it.id).put("name", it.name).put("url", it.url)) }
        prefs.edit().putString("services.$hostId", arr.toString()).apply()
    }

    /** A computer says with its services whether it has a screen to show. */
    fun setScreen(hostId: String, screen: Boolean) {
        val list = hosts()
        if (list.any { it.id == hostId && it.screen != screen }) save(list.map { if (it.id == hostId) it.copy(screen = screen) else it })
    }

    /** A computer says in every session which relay it waits at; the phone keeps up with it. */
    fun setRelay(hostId: String, relay: String) {
        val list = hosts()
        if (relay.isNotEmpty() && list.any { it.id == hostId && it.relay != relay }) save(list.map { if (it.id == hostId) it.copy(relay = relay) else it })
    }

    // The address of a computer's network card, as the computer told it in a session. With
    // it another computer on the same network can wake this one when it sleeps.
    fun macs(hostId: String): List<String> = (prefs.getString("macs.$hostId", "") ?: "").split(",").filter { it.isNotEmpty() }
    // Which network a computer said it is on. Only one on the same network can wake it.
    fun net(hostId: String): String = prefs.getString("net.$hostId", "") ?: ""
    fun setNet(hostId: String, net: String) {
        if (net != net(hostId)) prefs.edit().putString("net.$hostId", net).apply()
    }
    fun setMacs(hostId: String, macs: List<String>) {
        if (macs != macs(hostId)) prefs.edit().putString("macs.$hostId", macs.joinToString(",")).apply()
    }

    /** The note another device of the same person signed for this one, until it runs out. */
    var vouch: JSONObject?
        get() = prefs.getString("vouch", null)?.let { runCatching { JSONObject(it) }.getOrNull() }?.takeIf { it.optLong("exp") > System.currentTimeMillis() / 1000 }
        set(v) = prefs.edit().putString("vouch", v?.toString()).apply()

    var touchMode: Boolean
        get() = prefs.getBoolean("touch", false)
        set(v) = prefs.edit().putBoolean("touch", v).apply()

    /** The picture quality asked of the computer: auto, sharp or fast. */
    var quality: String
        get() = prefs.getString("quality", "auto") ?: "auto"
        set(v) = prefs.edit().putString("quality", v).apply()

    var hideWallpaper: Boolean
        get() = prefs.getBoolean("hideWallpaper", false)
        set(v) = prefs.edit().putBoolean("hideWallpaper", v).apply()

    /** Text copied on the phone or on the computer is offered to the other one. */
    var sound: Boolean
        get() = prefs.getBoolean("sound", true)
        set(v) = prefs.edit().putBoolean("sound", v).apply()

    var shareClipboard: Boolean
        get() = prefs.getBoolean("shareClipboard", true)
        set(v) = prefs.edit().putBoolean("shareClipboard", v).apply()

    /** Whether Android has been asked once to let Karst show its notification. */
    var askedToNotify: Boolean
        get() = prefs.getBoolean("askedToNotify", false)
        set(v) = prefs.edit().putBoolean("askedToNotify", v).apply()

    /** How the computer's files are sorted: name, date or size, with a minus in front for the other way round. */
    var fileSort: String
        get() = prefs.getString("fileSort", "name") ?: "name"
        set(v) = prefs.edit().putString("fileSort", v).apply()

    /** The folder on a computer that files were last sent to. Empty before the first time. */
    fun sendFolder(hostId: String): String = prefs.getString("sendFolder.$hostId", "") ?: ""
    fun setSendFolder(hostId: String, path: String) = prefs.edit().putString("sendFolder.$hostId", path).apply()

    /** The folder on a computer that files were last got from. */
    fun getFolder(hostId: String): String = prefs.getString("getFolder.$hostId", "") ?: ""
    fun setGetFolder(hostId: String, path: String) = prefs.edit().putString("getFolder.$hostId", path).apply()
}

/** The connection to Karst Relay, which passes messages between this phone and one computer. */
class Relay(private val relay: String, hostId: String, private val onEvent: (JSONObject) -> Unit, private val onClosed: () -> Unit) {
    companion object {
        val http: OkHttpClient = OkHttpClient.Builder().pingInterval(20, TimeUnit.SECONDS).build()
    }

    // A hosted relay first wants this phone's account token. Whoever opened the relay hears
    // of the computer only once the relay has taken it, or hears why it did not.
    private var held: JSONObject? = null
    private var site = ""
    private var authed = false
    private var asking = false
    private var retried = false
    @Volatile private var shut = false
    private var renew: java.util.concurrent.ScheduledFuture<*>? = null

    private val socket: WebSocket = http.newWebSocket(
        relayRequest(relay, "client", hostId),
        object : WebSocketListener() {
            override fun onMessage(webSocket: WebSocket, text: String) {
                val ev = runCatching { JSONObject(text) }.getOrNull() ?: return
                synchronized(this@Relay) {
                    when {
                        ev.optString("t") == "hello" && ev.has("account") && !authed -> {
                            held = ev
                            if (!asking) account(webSocket, ev.optString("account"), 120)
                        }
                        ev.optString("t") == "account" -> {
                            asking = false
                            val why = ev.optString("why")
                            if (ev.optBoolean("ok")) {
                                authed = true
                                retried = false
                                // A fresh token goes in a while before this one runs out.
                                renew?.cancel(false)
                                val wait = (ev.optLong("until") - System.currentTimeMillis() / 1000 - 300).coerceAtLeast(5)
                                renew = Account.worker.schedule({ synchronized(this@Relay) { if (!shut) account(webSocket, site, 3600) } }, wait, TimeUnit.SECONDS)
                                held?.let(onEvent)
                                held = null
                            } else if (authed && !retried && (why == "expired" || why == "missing")) {
                                retried = true
                                account(webSocket, site, 3600)
                            } else {
                                onEvent(JSONObject().put("t", "account").put("ok", false).put("why", why))
                            }
                        }
                        else -> {
                            if (ev.optString("t") == "hello") Account.notAsked(relay)
                            onEvent(ev)
                        }
                    }
                }
            }

            override fun onClosed(webSocket: WebSocket, code: Int, reason: String) { renew?.cancel(false); onClosed() }
            override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) { renew?.cancel(false); onClosed() }
        },
    )

    private fun account(webSocket: WebSocket, at: String, minValid: Long) {
        site = at
        asking = true
        Account.worker.execute {
            val (token, why) = Account.token(at, relay, minValid)
            if (shut) return@execute
            if (token != null) {
                webSocket.send(JSONObject().put("t", "account").put("token", token).toString())
            } else {
                synchronized(this) { asking = false }
                onEvent(JSONObject().put("t", "account").put("ok", false).put("why", why))
            }
        }
    }

    fun send(d: JSONObject) {
        socket.send(JSONObject().put("t", "msg").put("d", d).toString())
    }

    fun close() {
        shut = true
        renew?.cancel(false)
        socket.close(1000, null)
    }
}

/** Where a computer, or a phone that wants to reach it, connects to at a relay. */
/**
 * The request that opens the connection to a relay. A relay that asks for a key has it after
 * a # in its address; it is sent along, and never as part of the address itself.
 */
fun relayRequest(relay: String, side: String, hostId: String): Request {
    val address = relay.substringBefore('#')
    val key = relay.substringAfter('#', "")
    // An address nothing can be made of still has to give a request, which then simply fails.
    val request = Request.Builder().url("${address.ifEmpty { "wss://relay.invalid" }}/v1/$side/$hostId")
    if (key.isNotEmpty()) request.header("Authorization", "Bearer $key")
    return request.build()
}

/** True for the address of a relay as a code may carry it. */
fun isRelay(text: String) = (text.startsWith("wss://") || text.startsWith("ws://")) && text.length in 8..200 && text.none { it.isWhitespace() || it.isISOControl() }

class KarstException(message: String) : Exception(message)

/** Pairs this phone with the computer that made [code]. */
suspend fun pair(code: String): Host {
    val raw = try {
        Crypto.unb64(code.filterNot { it.isWhitespace() })
    } catch (e: Exception) {
        throw KarstException("That doesn't look like a pairing code.")
    }
    // A code from before the relay's address was part of it is 81 bytes and nothing more.
    val relayAt = if (raw.size > 82 && raw[81] == PAIR_WITH_RELAY) String(raw.copyOfRange(82, raw.size)) else LEGACY_RELAY
    val plain = raw.size == 65 + 16 || (raw.size > 82 && raw[81] == PAIR_WITH_RELAY)
    if (!plain || raw[0].toInt() != 4) throw KarstException("That doesn't look like a pairing code.")
    if (!isRelay(relayAt)) throw KarstException("This code comes from an older Karst. Please update Karst on the computer and make a new code.")
    val hostPub = raw.copyOfRange(0, 65)
    val secret = raw.copyOfRange(65, 81)
    val hostId = Crypto.hostId(hostPub)
    val myPub = Crypto.b64(Crypto.publicKey())

    val events = Channel<JSONObject>(Channel.UNLIMITED)
    val closed = CompletableDeferred<Unit>()
    val relay = Relay(relayAt, hostId, { events.trySend(it) }, { closed.complete(Unit); events.close() })
    try {
        return withTimeout(15_000) {
            var sent = false
            for (ev in events) {
                when (ev.optString("t")) {
                    "hello" -> if (ev.optBoolean("online") && !sent) {
                        sent = true
                        val mac = Crypto.hmac(secret, "karst1|pair|$hostId|$myPub")
                        relay.send(JSONObject().put("t", "pair").put("pub", myPub).put("name", Build.MODEL).put("mac", Crypto.b64(mac)))
                    } else if (!sent) {
                        throw KarstException("The computer isn't online. Please check that Karst is running on it.")
                    }
                    "offline" -> throw KarstException("The computer isn't online. Please check that Karst is running on it.")
                    "account" -> throw KarstException(Account.text(ev.optString("why")))
                    "msg" -> {
                        val d = ev.getJSONObject("d")
                        if (d.optString("t") == "paired") {
                            val expect = Crypto.hmac(secret, "karst1|paired|$hostId|$myPub")
                            if (!MessageDigest.isEqual(expect, Crypto.unb64(d.optString("mac")))) {
                                throw KarstException("The computer's answer could not be trusted.")
                            }
                            return@withTimeout Host(hostId, d.optString("name", "Computer"), Crypto.b64(hostPub), relayAt, d.optBoolean("screen", true))
                        }
                        throw KarstException("The computer didn't accept this code. Please make a new one and try again.")
                    }
                }
            }
            throw KarstException("We couldn't reach the server. Please check your connection.")
        }
    } catch (e: kotlinx.coroutines.TimeoutCancellationException) {
        throw KarstException("The computer didn't answer in time.")
    } finally {
        relay.close()
    }
}
