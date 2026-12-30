package net.zorglub.karst

import android.content.Context
import android.os.Handler
import android.os.Looper
import org.json.JSONArray
import org.json.JSONObject
import org.webrtc.DataChannel
import org.webrtc.IceCandidate
import org.webrtc.MediaConstraints
import org.webrtc.MediaStream
import org.webrtc.PeerConnection
import org.webrtc.RtpReceiver
import org.webrtc.SdpObserver
import org.webrtc.SessionDescription
import java.io.IOException
import java.nio.ByteBuffer
import java.util.concurrent.Executors
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.locks.ReentrantReadWriteLock
import kotlin.concurrent.read
import kotlin.concurrent.write

/** Something on a computer's network that this phone may reach through that computer. */
data class Service(val id: String, val name: String, val url: String) {
    /** Where it is: the host name in small letters, and the port. Null when nothing can be made of the address. */
    val target: Pair<String, Int>? get() = serviceTarget(url)
    private val scheme: String get() = url.trim().substringBefore("://", "").lowercase()
    /** A page for the browser. Anything else (ssh, tcp) is reached through a port on this phone. */
    val web: Boolean get() = scheme == "http" || scheme == "https"
    val ssh: Boolean get() = scheme == "ssh"
    /** A shell on the computer itself, shown in Karst's own terminal. */
    val terminal: Boolean get() = url.trim().substringBefore(':').equals("terminal", ignoreCase = true)
    /** The user an ssh address names, if any. */
    val user: String? get() = if (ssh) runCatching { java.net.URI(url.trim()).userInfo }.getOrNull()?.takeIf { it.isNotEmpty() && ':' !in it } else null
}

fun serviceTarget(url: String): Pair<String, Int>? {
    val u = runCatching { java.net.URI(url.trim()) }.getOrNull() ?: return null
    val usual = when (u.scheme?.lowercase()) {
        "http" -> 80
        "https" -> 443
        "ssh" -> 22
        // A plain connection has no usual port: its address must name one.
        "tcp" -> 0
        else -> return null
    }
    val host = u.host?.removePrefix("[")?.removeSuffix("]")?.lowercase()?.takeIf { it.isNotEmpty() } ?: return null
    val port = if (u.port > 0) u.port else usual
    return if (port in 1..65535) host to port else null
}

/**
 * A connection to a computer that carries no picture, only data: through it the phone reaches
 * the services that computer offers. It is set up like a session, with its own signed request.
 *
 * Connections to a service travel on channels named "tcp". A channel carries one connection at
 * a time and is then used for the next one; it is never closed while the tunnel lasts. What is
 * said on a channel is in the computer's tunnel.rs: open, ok or err, bytes, eof, and an end
 * from each side.
 *
 * [onState] and [onServices] are called on the main thread. [open] is for other threads.
 */
class Tunnel(
    context: Context,
    private val host: Host,
    private val onState: (State, String?) -> Unit,
    private val onServices: (List<Service>) -> Unit = {},
) {
    enum class State { CONNECTING, CONNECTED, ENDED }

    companion object {
        const val OFFLINE = "Computer offline."
        const val LOST = "Connection lost."
        /** No more than this waits to leave the phone on one channel. */
        private const val MOST_BUFFERED = 1L shl 20
        /** A page that takes nothing while this much has arrived for it loses that connection. */
        private const val MOST_WAITING = 16L shl 20
        private val END = ByteArray(0)
        /** For the few things that must not be done on a thread of the library. */
        private val worker = Executors.newSingleThreadExecutor { r -> Thread(r, "karst-tunnel").apply { isDaemon = true } }
    }

    private val context = context.applicationContext
    private val main = Handler(Looper.getMainLooper())
    private val hostPub = Crypto.unb64(host.pub)
    private val nc = "pq." + Crypto.nonce()
    private var nh = ""
    private var relay: Relay? = null
    private var pc: PeerConnection? = null
    private var control: DataChannel? = null
    @Volatile var state = State.CONNECTING
        private set
    private var asked = false
    private var answered = false

    // The library's objects are gone once the tunnel has ended, and using one then brings the
    // app down. Every use from outside the library's own threads goes through this gate.
    private val gate = ReentrantReadWriteLock()
    private var alive = true
    private fun <T> native(block: () -> T): T = gate.read {
        if (!alive) throw IOException("closed")
        block()
    }

    private val free = ArrayDeque<Pipe>()
    private val pipes = ArrayList<Pipe>()

    private val timeout = Runnable { if (state == State.CONNECTING) end("No answer from computer.") }
    private val lost = Runnable { end(LOST) }

    fun start() {
        main.postDelayed(timeout, 20_000)
        relay = Relay(host.relay, host.id, { ev -> main.post { onRelay(ev) } }, {
            main.post { if (state == State.CONNECTING && !answered) end("Relay unreachable.") }
        })
    }

    fun close() = main.post { end(null) }.let {}

    private fun onRelay(ev: JSONObject) {
        if (state != State.CONNECTING) return
        when (ev.optString("t")) {
            "hello" -> if (!ev.optBoolean("online")) end(OFFLINE) else if (!asked) {
                asked = true
                val ask = JSONObject().put("t", "tunnel").put("pub", Crypto.b64(Crypto.publicKey())).put("nc", nc)
                    .put("sig", Crypto.sign("karst1|tunnel|${host.id}|$nc"))
                Store(context).vouch?.let { ask.put("vouch", it) }
                relay?.send(ask)
            }
            "offline" -> end(OFFLINE)
            "account" -> end(Account.text(ev.optString("why")))
            "msg" -> {
                val d = ev.optJSONObject("d") ?: return
                when (d.optString("t")) {
                    "offer" -> onOffer(d)
                    "error" -> end(
                        when (d.optString("code")) {
                            "unknown-device" -> "Device not paired."
                            "busy" -> "Computer busy."
                            else -> "Connection failed."
                        }
                    )
                }
            }
        }
    }

    private fun onOffer(d: JSONObject) {
        if (pc != null) return
        val sdp = d.optString("sdp")
        nh = d.optString("nh")
        val text = "karst1|offer|$nc|$nh|${Crypto.hex(Crypto.sha256(sdp.toByteArray()))}" + if (d.optBoolean("pq")) "|pq" else ""
        if (!Crypto.verify(hostPub, text, d.optString("sig"))) return end("Computer identity not confirmed.")
        val servers = iceServers(d.optJSONArray("ice"))
        val relayOffered = servers.any { s -> s.urls.any { it.startsWith("turn") } }
        val config = PeerConnection.RTCConfiguration(servers).apply {
            sdpSemantics = PeerConnection.SdpSemantics.UNIFIED_PLAN
        }
        val conn = Rtc.factory(context).createPeerConnection(config, Observer()) ?: return end("Connection failed.")
        pc = conn
        conn.setRemoteDescription(object : Sdp() {
            override fun onSetSuccess() {
                conn.createAnswer(object : Sdp() {
                    override fun onCreateSuccess(desc: SessionDescription) {
                        conn.setLocalDescription(object : Sdp() {
                            // The answer goes out once the addresses have been collected (see Addresses).
                            override fun onSetSuccess() {
                                main.post { addresses.begin(relayOffered) }
                            }
                        }, desc)
                    }
                }, MediaConstraints())
            }
        }, SessionDescription(SessionDescription.Type.OFFER, sdp))
    }

    private fun iceServers(arr: JSONArray?): List<PeerConnection.IceServer> {
        val out = ArrayList<PeerConnection.IceServer>()
        for (i in 0 until (arr?.length() ?: 0)) {
            val s = arr!!.getJSONObject(i)
            val urls = when (val u = s.opt("urls")) {
                is JSONArray -> (0 until u.length()).map { u.getString(it) }
                is String -> listOf(u)
                else -> emptyList()
            }
            if (urls.isEmpty()) continue
            out += PeerConnection.IceServer.builder(urls).setUsername(s.optString("username")).setPassword(s.optString("credential")).createIceServer()
        }
        return out
    }

    private val addresses = Addresses(main) { sendAnswer() }

    private fun sendAnswer() {
        if (answered || state != State.CONNECTING) return
        val sdp = Rtc.withAddresses(pc?.localDescription?.description ?: return, addresses.all())
        answered = true
        val text = "karst1|answer|$nh|$nc|${Crypto.hex(Crypto.sha256(sdp.toByteArray()))}"
        relay?.send(JSONObject().put("t", "answer").put("sdp", sdp).put("sig", Crypto.sign(text)))
    }

    /** Asks the computer for its list again. */
    fun refresh() {
        val ch = control ?: return
        runCatching { native { if (ch.state() == DataChannel.State.OPEN) ch.send(text(JSONObject().put("t", "ls"))) } }
    }

    private fun text(msg: JSONObject) = DataChannel.Buffer(ByteBuffer.wrap(msg.toString().toByteArray()), false)

    private fun end(reason: String?) {
        if (state == State.ENDED) return
        val ch = control
        if (ch != null) runCatching { native { if (ch.state() == DataChannel.State.OPEN) ch.send(text(JSONObject().put("t", "bye"))) } }
        state = State.ENDED
        main.removeCallbacks(timeout)
        main.removeCallbacks(lost)
        runCatching { relay?.send(JSONObject().put("t", "bye")) }
        relay?.close()
        relay = null
        // From here on nothing outside the library touches its objects any more.
        gate.write { alive = false }
        val gone = synchronized(pipes) { pipes.toList() }
        gone.forEach { it.die() }
        val conn = pc
        pc = null
        control = null
        // Closing can take a moment, so it stays off the main thread.
        Thread {
            Thread.sleep(200)
            gone.forEach { p -> runCatching { p.ch.unregisterObserver(); p.ch.dispose() } }
            runCatching { ch?.unregisterObserver(); ch?.dispose() }
            runCatching { conn?.dispose() }
        }.start()
        onState(State.ENDED, reason)
    }

    // ── Connections to a service ──────────────────────────────────────────────

    /**
     * Opens a connection to one of the computer's services. It waits for the computer's word and
     * must not be called on the main thread. An IOException says why not: "unknown",
     * "unreachable", "busy", or that the tunnel is gone.
     */
    fun open(serviceId: String, with: JSONObject? = null): Conn {
        if (state != State.CONNECTED) throw IOException("closed")
        val pipe = synchronized(free) { free.removeLastOrNull() } ?: newPipe()
        return pipe.begin(serviceId, with)
    }

    private fun newPipe(): Pipe {
        val ch = native {
            val conn = pc ?: throw IOException("closed")
            conn.createDataChannel("tcp", DataChannel.Init()) ?: throw IOException("closed")
        }
        val pipe = Pipe(ch)
        synchronized(pipes) { pipes += pipe }
        native { ch.registerObserver(pipe) }
        // It may have opened before anyone was listening.
        pipe.onStateChange()
        pipe.awaitOpen()
        return pipe
    }

    private enum class Phase { NEW, IDLE, OPENING, OPEN, REFUSED, ENDING, DEAD }

    /** One channel, and what it is doing right now. */
    private inner class Pipe(val ch: DataChannel) : DataChannel.Observer {
        // Two locks. [lock] guards the phase and is also taken by the library's thread, so nothing
        // of the library is ever called while it is held. [sending] keeps what is sent in order
        // and is never taken by the library's thread.
        val lock = Object()
        val sending = Any()
        var phase = Phase.NEW
        var conn: Conn? = null
        var refusal = ""

        fun awaitOpen() = synchronized(lock) {
            val until = System.nanoTime() + 10_000_000_000L
            while (phase == Phase.NEW) {
                val left = (until - System.nanoTime()) / 1_000_000
                if (left <= 0) break
                lock.wait(left)
            }
            if (phase != Phase.IDLE) {
                if (phase == Phase.NEW) phase = Phase.DEAD
                throw IOException("closed")
            }
        }

        fun send(msg: JSONObject): Boolean = runCatching { native { ch.send(text(msg)) } }.getOrDefault(false)

        fun begin(id: String, with: JSONObject? = null): Conn {
            val c = Conn(this)
            synchronized(sending) {
                synchronized(lock) {
                    if (phase != Phase.IDLE) throw IOException("closed")
                    phase = Phase.OPENING
                    conn = c
                }
                // What a terminal is asked besides: its size.
                val ask = JSONObject()
                with?.let { w -> w.keys().forEach { k -> ask.put(k, w.get(k)) } }
                if (!send(ask.put("t", "open").put("id", id))) {
                    die()
                    throw IOException("closed")
                }
            }
            val outcome = synchronized(lock) {
                // The computer gives a service ten seconds to answer.
                val until = System.nanoTime() + 15_000_000_000L
                while (phase == Phase.OPENING && conn === c) {
                    val left = (until - System.nanoTime()) / 1_000_000
                    if (left <= 0) break
                    lock.wait(left)
                }
                if (conn !== c) Phase.DEAD else phase
            }
            return when (outcome) {
                Phase.OPEN -> c
                Phase.REFUSED -> {
                    val why = refusal
                    c.close()
                    throw IOException(why.ifEmpty { "unreachable" })
                }
                Phase.OPENING -> {
                    c.close()
                    throw IOException("unreachable")
                }
                else -> throw IOException("closed")
            }
        }

        fun die() {
            synchronized(lock) {
                phase = Phase.DEAD
                conn?.finish()
                conn = null
                lock.notifyAll()
            }
        }

        override fun onBufferedAmountChange(previous: Long) {}

        override fun onStateChange() {
            val now = runCatching { native { ch.state() } }.getOrNull()
            when (now) {
                DataChannel.State.OPEN -> synchronized(lock) {
                    if (phase == Phase.NEW) {
                        phase = Phase.IDLE
                        lock.notifyAll()
                    }
                }
                DataChannel.State.CLOSING, DataChannel.State.CLOSED -> die()
                else -> {}
            }
        }

        override fun onMessage(buffer: DataChannel.Buffer) {
            val bytes = ByteArray(buffer.data.remaining()).also { buffer.data.get(it) }
            if (buffer.binary) {
                // Bytes count only for the connection that is open. What trails in after this
                // phone said "end" belongs to the one before, and is dropped.
                val c = synchronized(lock) { if (phase == Phase.OPEN) conn else null } ?: return
                c.push(bytes)
                return
            }
            val msg = runCatching { JSONObject(String(bytes)) }.getOrNull() ?: return
            var back = false
            synchronized(lock) {
                when (msg.optString("t")) {
                    "ok" -> if (phase == Phase.OPENING) {
                        conn?.os = msg.optString("os")
                        phase = Phase.OPEN
                        lock.notifyAll()
                    }
                    "err" -> if (phase == Phase.OPENING) {
                        phase = Phase.REFUSED
                        refusal = msg.optString("code")
                        lock.notifyAll()
                    }
                    "eof" -> if (phase == Phase.OPEN) conn?.finish()
                    // The computer has nothing more of the old connection: the channel is free.
                    "end" -> if (phase == Phase.ENDING) {
                        phase = Phase.IDLE
                        conn = null
                        back = true
                    }
                }
            }
            if (back) synchronized(free) { free.addLast(this) }
        }
    }

    /** One connection to a service. Reading and writing may be done by two threads. */
    inner class Conn internal constructor(private val pipe: Any) {
        /** The computer's system, as it names it ("windows", "macos", "linux"); a terminal says it. */
        @Volatile var os: String = ""
        private val incoming = LinkedBlockingQueue<ByteArray>()
        private val waiting = AtomicLong()
        private val mine get() = pipe as Pipe

        internal fun push(bytes: ByteArray) {
            incoming.put(bytes)
            // Nobody takes it: this connection is given up, so that the others go on.
            if (waiting.addAndGet(bytes.size.toLong()) > MOST_WAITING) worker.execute { close() }
        }

        /** Nothing more will come. */
        internal fun finish() {
            incoming.put(END)
        }

        /**
         * The next bytes from the service. Null at the end; an empty array when nothing came
         * within [waitMs] (0 waits for as long as it takes).
         */
        fun read(waitMs: Long = 0): ByteArray? {
            val next = if (waitMs > 0) incoming.poll(waitMs, TimeUnit.MILLISECONDS) ?: return ByteArray(0) else incoming.take()
            if (next === END) {
                incoming.put(END)
                return null
            }
            waiting.addAndGet(-next.size.toLong())
            return next
        }

        private fun open() = synchronized(mine.lock) { mine.conn === this && mine.phase == Phase.OPEN }

        /** Sends bytes to the service. It waits while the phone cannot get them out fast enough. */
        fun write(bytes: ByteArray, offset: Int, length: Int) {
            var at = offset
            val stop = offset + length
            while (at < stop) {
                while (native { mine.ch.bufferedAmount() } > MOST_BUFFERED) {
                    if (!open()) throw IOException("closed")
                    Thread.sleep(5)
                }
                val n = minOf(16000, stop - at)
                synchronized(mine.sending) {
                    if (!open()) throw IOException("closed")
                    if (!native { mine.ch.send(DataChannel.Buffer(ByteBuffer.wrap(bytes, at, n), true)) }) throw IOException("closed")
                }
                at += n
            }
        }

        /** A word to the computer about this connection, beside its bytes (a terminal's size). */
        fun say(msg: JSONObject) {
            synchronized(mine.sending) {
                if (open()) mine.send(msg)
            }
        }

        /** This phone has sent all it will; the service may still answer. */
        fun eof() {
            synchronized(mine.sending) {
                if (open()) mine.send(JSONObject().put("t", "eof"))
            }
        }

        /** Ends the connection. The channel is free again once the computer has said so too. */
        fun close() {
            val p = mine
            synchronized(p.sending) {
                val tell = synchronized(p.lock) {
                    if (p.conn === this && (p.phase == Phase.OPENING || p.phase == Phase.OPEN || p.phase == Phase.REFUSED)) {
                        p.phase = Phase.ENDING
                        true
                    } else false
                }
                if (tell && !p.send(JSONObject().put("t", "end"))) p.die()
            }
            finish()
        }
    }

    // ── What the library reports ──────────────────────────────────────────────

    private inner class Observer : PeerConnection.Observer {
        override fun onIceGatheringChange(s: PeerConnection.IceGatheringState) {}

        override fun onConnectionChange(s: PeerConnection.PeerConnectionState) {
            main.post {
                when (s) {
                    PeerConnection.PeerConnectionState.CONNECTED -> if (state == State.CONNECTING) {
                        state = State.CONNECTED
                        main.removeCallbacks(timeout)
                        // From here on the tunnel runs directly; the relay is no longer needed.
                        relay?.close()
                        relay = null
                        onState(State.CONNECTED, null)
                    } else {
                        main.removeCallbacks(lost)
                    }
                    PeerConnection.PeerConnectionState.DISCONNECTED -> if (state == State.CONNECTED) {
                        main.removeCallbacks(lost)
                        main.postDelayed(lost, 6000)
                    }
                    PeerConnection.PeerConnectionState.FAILED -> end(if (state == State.CONNECTED) LOST else "Connection failed.")
                    PeerConnection.PeerConnectionState.CLOSED -> end(null)
                    else -> {}
                }
            }
        }

        override fun onDataChannel(ch: DataChannel) {
            // The computer opens one channel: on it it says what it offers.
            if (ch.label() != "svc") return
            ch.registerObserver(object : DataChannel.Observer {
                override fun onBufferedAmountChange(previous: Long) {}
                override fun onStateChange() {}
                override fun onMessage(buffer: DataChannel.Buffer) {
                    val bytes = ByteArray(buffer.data.remaining()).also { buffer.data.get(it) }
                    val msg = runCatching { JSONObject(String(bytes)) }.getOrNull() ?: return
                    if (msg.optString("t") != "svcs") return
                    val arr = msg.optJSONArray("list") ?: JSONArray()
                    val list = (0 until arr.length()).mapNotNull { arr.optJSONObject(it) }
                        .map { Service(it.optString("id"), it.optString("name"), it.optString("url")) }
                        .filter { it.id.isNotEmpty() && it.name.isNotEmpty() && (it.target != null || it.terminal) }
                        .take(50)
                    main.post {
                        if (state == State.ENDED) return@post
                        Store(context).setServices(host.id, list)
                        if (msg.has("screen")) Store(context).setScreen(host.id, msg.optBoolean("screen", true))
                        onServices(list)
                    }
                }
            })
            main.post { if (state == State.ENDED) runCatching { ch.dispose() } else control = ch }
        }

        override fun onSignalingChange(s: PeerConnection.SignalingState) {}
        override fun onIceConnectionChange(s: PeerConnection.IceConnectionState) {}
        override fun onIceConnectionReceivingChange(receiving: Boolean) {}
        override fun onIceCandidate(candidate: IceCandidate) = addresses.add(candidate)
        override fun onIceCandidatesRemoved(candidates: Array<out IceCandidate>) {}
        override fun onAddStream(stream: MediaStream) {}
        override fun onRemoveStream(stream: MediaStream) {}
        override fun onRenegotiationNeeded() {}
        override fun onAddTrack(receiver: RtpReceiver, streams: Array<out MediaStream>) {}
    }

    private open inner class Sdp : SdpObserver {
        override fun onCreateSuccess(desc: SessionDescription) {}
        override fun onSetSuccess() {}
        override fun onCreateFailure(error: String) = main.post { end("Connection failed.") }.let {}
        override fun onSetFailure(error: String) = main.post { end("Connection failed.") }.let {}
    }
}

/**
 * Keeps a tunnel to one computer for as long as a service is on screen: a tunnel that is lost is
 * made again. [onChange] is called on the main thread whenever [phase] or [problem] changed.
 */
class TunnelKeeper(private val context: Context, private val host: Host, private val onChange: () -> Unit) {
    enum class Phase { CONNECTING, CONNECTED, FAILED }

    private val main = Handler(Looper.getMainLooper())
    private val lock = Object()
    @Volatile var phase = Phase.CONNECTING
        private set
    @Volatile var problem: String? = null
        private set
    /** True once a tunnel has stood: from then on a loss is a break, not a failed start. */
    @Volatile var stood = false
        private set
    @Volatile private var tunnel: Tunnel? = null
    private var closed = false
    private var tries = 0

    fun start() = connect()

    /** Another go after a failure, asked for by the person. */
    fun retry() {
        if (closed || phase != Phase.FAILED) return
        tries = 0
        connect()
    }

    private fun set(to: Phase, why: String?) {
        synchronized(lock) {
            phase = to
            problem = why
            lock.notifyAll()
        }
        onChange()
    }

    private fun connect() {
        if (closed) return
        set(Phase.CONNECTING, null)
        var mine: Tunnel? = null
        mine = Tunnel(context, host, { state, reason ->
            if (closed || tunnel !== mine) return@Tunnel
            when (state) {
                Tunnel.State.CONNECTED -> {
                    stood = true
                    tries = 0
                    set(Phase.CONNECTED, null)
                }
                Tunnel.State.ENDED -> {
                    tunnel = null
                    // A tunnel that stood and broke is made again, a few times. One that never
                    // stood is for the person to try again.
                    if (stood && reason != null && tries < 5) {
                        tries++
                        set(Phase.CONNECTING, null)
                        main.postDelayed({ if (!closed && tunnel == null && phase == Phase.CONNECTING) connect() }, 1500)
                    } else {
                        set(Phase.FAILED, reason ?: Tunnel.LOST)
                    }
                }
                else -> {}
            }
        })
        tunnel = mine
        mine.start()
    }

    /** The tunnel, once it stands. Waits up to [waitMs] while one is being made; null when there is none. */
    fun current(waitMs: Long): Tunnel? {
        val until = System.nanoTime() + waitMs * 1_000_000
        synchronized(lock) {
            while (phase == Phase.CONNECTING) {
                val left = (until - System.nanoTime()) / 1_000_000
                if (left <= 0) return null
                lock.wait(left)
            }
            return if (phase == Phase.CONNECTED) tunnel else null
        }
    }

    fun close() {
        closed = true
        main.removeCallbacksAndMessages(null)
        tunnel?.close()
        tunnel = null
        synchronized(lock) {
            phase = Phase.FAILED
            lock.notifyAll()
        }
    }
}

/**
 * Whether a computer is connected to its relay right now. Only the relay is asked: the
 * computer itself hears nothing of it. Null when the relay could not say.
 */
suspend fun isOnline(host: Host): Boolean? {
    val answer = kotlinx.coroutines.CompletableDeferred<Boolean?>()
    val relay = Relay(host.relay, host.id, { ev ->
        when (ev.optString("t")) {
            "hello" -> answer.complete(ev.optBoolean("online"))
            "offline" -> answer.complete(false)
            "account" -> answer.complete(null)
        }
    }, { answer.complete(null) })
    return try {
        kotlinx.coroutines.withTimeoutOrNull(8_000) { answer.await() }
    } finally {
        relay.close()
    }
}

/** Asks a computer what it offers, and hangs up. Null when it could not be asked. */
suspend fun fetchServices(context: Context, host: Host): List<Service>? {
    val answer = kotlinx.coroutines.CompletableDeferred<List<Service>?>()
    val tunnel = Tunnel(context, host, { state, _ -> if (state == Tunnel.State.ENDED) answer.complete(null) }, { answer.complete(it) })
    tunnel.start()
    return try {
        kotlinx.coroutines.withTimeoutOrNull(25_000) { answer.await() }
    } finally {
        tunnel.close()
    }
}
