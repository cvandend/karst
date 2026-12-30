package net.zorglub.karst

import android.content.Context
import android.media.AudioAttributes
import android.os.Handler
import android.os.Looper
import org.json.JSONArray
import org.json.JSONObject
import org.webrtc.DataChannel
import org.webrtc.DefaultVideoDecoderFactory
import org.webrtc.DefaultVideoEncoderFactory
import org.webrtc.EglBase
import org.webrtc.IceCandidate
import org.webrtc.MediaConstraints
import org.webrtc.MediaStream
import org.webrtc.PeerConnection
import org.webrtc.PeerConnectionFactory
import org.webrtc.RtpReceiver
import org.webrtc.RtpTransceiver
import org.webrtc.SdpObserver
import org.webrtc.SessionDescription
import org.webrtc.VideoSink
import org.webrtc.VideoTrack
import org.webrtc.audio.JavaAudioDeviceModule
import java.nio.ByteBuffer

/**
 * Collects the addresses this device can be reached at, and says when the answer can go out.
 * The library reports that it is done before it has found any, so that report is not used:
 * the answer goes once no new address has come for a moment. With a relay on offer it waits a
 * little longer for the relayed address, the only one that works on many mobile networks.
 */
class Addresses(private val main: Handler, private val ready: () -> Unit) {
    private val found = ArrayList<IceCandidate>()
    private var relayOffered = false
    private var began = 0L
    private val check = Runnable { settle() }

    fun begin(relayOffered: Boolean) {
        this.relayOffered = relayOffered
        began = android.os.SystemClock.elapsedRealtime()
        main.postDelayed(check, QUIET)
        main.postDelayed({ ready() }, LONGEST)
    }

    fun add(candidate: IceCandidate) {
        synchronized(found) { found += candidate }
        main.removeCallbacks(check)
        main.postDelayed(check, QUIET)
    }

    fun all(): List<IceCandidate> = synchronized(found) { found.toList() }

    private fun settle() {
        val waited = android.os.SystemClock.elapsedRealtime() - began
        val list = all()
        val missing = list.isEmpty() || (relayOffered && list.none { " typ relay" in it.sdp })
        if (missing && waited < FOR_RELAY) main.postDelayed(check, FOR_RELAY - waited) else ready()
    }

    private companion object {
        const val QUIET = 350L
        const val FOR_RELAY = 3_000L
        const val LONGEST = 4_000L
    }
}

/** What libwebrtc needs once per app. */
object Rtc {
    val egl: EglBase by lazy { EglBase.create() }

    /**
     * The description with the addresses that were found. This library leaves them out of the
     * description it hands back, and without them the computer cannot reach a device that is
     * not on its own network.
     */
    fun withAddresses(sdp: String, found: List<IceCandidate>): String {
        if (found.isEmpty() || sdp.lines().any { it.startsWith("a=candidate:") }) return sdp
        val out = ArrayList<String>()
        var section = -1
        fun close() {
            if (section < 0) return
            found.filter { it.sdpMLineIndex == section }.forEach { out += "a=" + it.sdp.trim() }
            out += "a=end-of-candidates"
        }
        for (line in sdp.lines().map { it.trimEnd() }.filter { it.isNotEmpty() }) {
            if (line.startsWith("m=")) { close(); section++ }
            out += line
        }
        close()
        return out.joinToString("\r\n") + "\r\n"
    }
    private var factory: PeerConnectionFactory? = null

    // For tests, another setting can be tried without a new build: adb shell setprop debug.karst.trials "..."
    private fun trials(): String {
        val asked = runCatching { Runtime.getRuntime().exec(arrayOf("getprop", "debug.karst.trials")).inputStream.bufferedReader().readText().trim() }.getOrDefault("")
        return when (asked) {
            "" -> "WebRTC-ForcePlayoutDelay/min_ms:0,max_ms:0/WebRTC-EnableDtlsPqc/Enabled/"
            "none" -> ""
            else -> asked
        }
    }

    fun factory(context: Context): PeerConnectionFactory = factory ?: run {
        PeerConnectionFactory.initialize(PeerConnectionFactory.InitializationOptions.builder(context.applicationContext)
            // A picture of a screen is shown the moment it arrives. The library would hold it
            // back to play smoothly, as for a film, and that is felt as a delay on every tap.
            .setFieldTrials(trials())
            .createInitializationOptions())
        // The computer's sound is played like music: in stereo, at the media volume. The
        // library's own choice is that of a phone call.
        val sound = JavaAudioDeviceModule.builder(context.applicationContext)
            .setUseStereoOutput(true)
            .setAudioAttributes(AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).setContentType(AudioAttributes.CONTENT_TYPE_MUSIC).build())
            .createAudioDeviceModule()
        PeerConnectionFactory.builder()
            .setAudioDeviceModule(sound)
            .setVideoDecoderFactory(DefaultVideoDecoderFactory(egl.eglBaseContext))
            .setVideoEncoderFactory(DefaultVideoEncoderFactory(egl.eglBaseContext, false, false))
            .createPeerConnectionFactory()
            .also { factory = it; sound.release() }
    }
}

/**
 * One remote session with a computer. Callbacks arrive on the main thread.
 *
 * The relay only carries the set-up messages. The phone signs its hello and its answer, and it
 * checks the computer's signature on the offer, so the relay cannot put itself in the middle.
 */
class Session(
    private val context: Context,
    private val host: Host,
    private val sink: VideoSink,
    private val onState: (State, String?) -> Unit,
    private val onMessage: (JSONObject) -> Unit,
    // What arrives on the "files" channel. It is called on libwebrtc's own thread and in order,
    // because file data must not wait for the main thread.
    private val onFile: (binary: Boolean, bytes: ByteArray) -> Unit = { _, _ -> },
    // The computer is asleep and another one on its network has been asked to wake it.
    private val onWaking: () -> Unit = {},
) {
    enum class State { CONNECTING, CONNECTED, ENDED }

    companion object {
        const val LOST = "The connection was lost."
        /** How the message ends when the computer has taken this phone off its list. */
        const val UNPAIRED = " no longer knows this phone. Please remove it and pair again."
    }

    private val main = Handler(Looper.getMainLooper())
    private val hostPub = Crypto.unb64(host.pub)
    // "pq." asks the computer for the post-quantum key exchange. An older one reads a nonce as before.
    private val nc = "pq." + Crypto.nonce()

    /** True once the computer has confirmed, signed, that it allows only the post-quantum key exchange. */
    @Volatile var quantumSafe = false
        private set
    private var nh = ""
    private var relay: Relay? = null
    private var pc: PeerConnection? = null
    private var channel: DataChannel? = null
    @Volatile private var files: DataChannel? = null
    private var track: VideoTrack? = null
    private var state = State.CONNECTING
    private var helloSent = false
    private var answered = false
    private var waking = false
    private var wakers = 0
    private val helpers = mutableListOf<Relay>()
    // How long this phone holds a picture before it shows it, told to the computer once a
    // second: it adds this to its own figures, so that a slow session can be explained.
    private var before = emptyMap<String, Double>()
    // An echo: how long a message takes to the computer, which is what a tap takes too.
    private var pingSent = 0 to 0L
    private var tap = 0
    private val measure = object : Runnable {
        override fun run() {
            val conn = pc ?: return
            conn.getStats { report ->
                val m = report.statsMap.values.firstOrNull { it.type == "inbound-rtp" && it.members["kind"] == "video" }?.members ?: return@getStats
                val number = { k: String -> (m[k] as? Number)?.toDouble() ?: 0.0 }
                // Sums since the session began; the difference to a second ago is what counts.
                val now = listOf("totalProcessingDelay", "jitterBufferDelay", "jitterBufferTargetDelay", "jitterBufferMinimumDelay", "jitterBufferEmittedCount", "totalDecodeTime", "totalAssemblyTime", "framesAssembledFromMultiplePackets", "framesDecoded", "framesDropped", "framesReceived").associateWith(number)
                val decoder = m["decoderImplementation"] as? String ?: ""
                main.post {
                    val was = before
                    before = now
                    val grew = { k: String -> (now[k] ?: 0.0) - (was[k] ?: 0.0) }
                    // Milliseconds for each picture: a sum of seconds over a number of pictures.
                    val each = { sum: String, count: String -> if (grew(count) > 0) (grew(sum) / grew(count) * 1000).toInt().coerceIn(0, 600_000) else 0 }
                    if (grew("framesDecoded") > 0 && was.isNotEmpty() && state == State.CONNECTED) {
                        val held = if ((now["totalProcessingDelay"] ?: 0.0) > 0) each("totalProcessingDelay", "framesDecoded") else each("jitterBufferDelay", "jitterBufferEmittedCount") + each("totalDecodeTime", "framesDecoded")
                        send(JSONObject().put("t", "ph").put("held", held).put("tap", tap)
                            // In parts, for the computer's log.
                            .put("buf", each("jitterBufferDelay", "jitterBufferEmittedCount"))
                            .put("want", each("jitterBufferTargetDelay", "jitterBufferEmittedCount"))
                            .put("least", each("jitterBufferMinimumDelay", "jitterBufferEmittedCount"))
                            .put("dec", each("totalDecodeTime", "framesDecoded"))
                            .put("asm", each("totalAssemblyTime", "framesAssembledFromMultiplePackets"))
                            .put("n", grew("framesDecoded").toInt())
                            .put("drop", grew("framesDropped").toInt())
                            .put("by", decoder))
                    }
                }
            }
            pingSent = (pingSent.first + 1) to android.os.SystemClock.elapsedRealtime()
            send(JSONObject().put("t", "ping").put("n", pingSent.first))
            main.postDelayed(this, 1000)
        }
    }
    private val timeout = Runnable {
        if (state == State.CONNECTING) end(if (waking) "${host.name} didn't wake up." else "The computer didn't answer in time.")
    }

    fun start() {
        main.postDelayed(timeout, 30_000)
        openRelay(true)
    }

    /**
     * A sleeping computer cannot be reached, but its network card still listens for one special
     * packet. Every other paired computer that is online is asked to send it; the one on the
     * same network gets through. False when there is nobody to ask.
     */
    private fun wake(): Boolean {
        if (waking) return true
        val store = Store(context)
        val macs = store.macs(host.id)
        val net = store.net(host.id)
        // Only a computer on the same network can do it, so the others are left alone.
        val others = store.hosts().filter { it.id != host.id && net.isNotEmpty() && store.net(it.id) == net }
        if (macs.isEmpty() || others.isEmpty()) return false
        waking = true
        onWaking()
        // Waking up and finding the network again takes a computer a while.
        main.removeCallbacks(timeout)
        main.postDelayed(timeout, 75_000)
        val pub = Crypto.b64(Crypto.publicKey())
        others.forEach { other ->
            val nonce = Crypto.nonce()
            var relay: Relay? = null
            relay = Relay(other.relay, other.id, { ev ->
                main.post {
                    if (ev.optString("t") != "hello" || state != State.CONNECTING) return@post
                    if (!ev.optBoolean("online")) {
                        relay?.close()
                        return@post
                    }
                    wakers++
                    val sig = Crypto.sign("karst1|wake|${other.id}|$nonce|${macs.joinToString(",")}")
                    // Twice, a few seconds apart: the first packet may come too early for a computer that is just falling asleep.
                    val ask = JSONObject().put("t", "wake").put("pub", pub).put("nc", nonce).put("macs", JSONArray(macs)).put("net", net).put("sig", sig)
                    relay?.send(ask)
                    main.postDelayed({ if (state == State.CONNECTING && !helloSent) relay?.send(ask) }, 8000)
                    main.postDelayed({ relay?.close() }, 12_000)
                }
            }, {})
            helpers += relay
        }
        main.postDelayed({
            if (state == State.CONNECTING && waking && wakers == 0) end("${host.name} isn't online, and no other computer on its network is online to wake it.")
        }, 8000)
        return true
    }

    // Right after Karst comes back to the front, Android may not have given it the network
    // back yet. One more try a moment later saves the person a needless "Try again".
    private fun openRelay(again: Boolean) {
        relay = Relay(host.relay, host.id, { ev -> main.post { onRelay(ev) } }, {
            main.post {
                if (state != State.CONNECTING || answered) return@post
                if (waking && !helloSent) main.postDelayed({ if (state == State.CONNECTING) openRelay(false) }, 2000)
                else if (again && !helloSent) main.postDelayed({ if (state == State.CONNECTING) openRelay(false) }, 1500)
                else end("We couldn't reach the server. Please check your connection.")
            }
        })
    }

    private fun onRelay(ev: JSONObject) {
        if (state != State.CONNECTING) return
        when (ev.optString("t")) {
            "hello" -> if (!ev.optBoolean("online")) {
                if (!wake()) end("${host.name} isn't online right now.")
            } else if (!helloSent) {
                helloSent = true
                val pub = Crypto.b64(Crypto.publicKey())
                val hello = JSONObject().put("t", "hello").put("pub", pub).put("nc", nc).put("sig", Crypto.sign("karst1|hello|${host.id}|$nc"))
                // A computer that has not seen this device yet takes it on another device's word.
                Store(context).vouch?.let { hello.put("vouch", it) }
                relay?.send(hello)
            }
            "offline" -> if (!wake()) end("${host.name} isn't online right now.")
            "account" -> end(Account.text(ev.optString("why")))
            "msg" -> {
                val d = ev.getJSONObject("d")
                when (d.optString("t")) {
                    "offer" -> onOffer(d)
                    "error" -> end(
                        when (d.optString("code")) {
                            "unknown-device" -> host.name + UNPAIRED
                            "no-screen" -> "${host.name} has no screen. It only offers services."
                            else -> "${host.name} couldn't start the session: ${d.optString("detail")}"
                        }
                    )
                }
            }
        }
    }

    private val addresses = Addresses(main) { sendAnswer() }

    private fun onOffer(d: JSONObject) {
        if (pc != null) return
        val sdp = d.optString("sdp")
        nh = d.optString("nh")
        val safe = d.optBoolean("pq")
        val text = "karst1|offer|$nc|$nh|${Crypto.hex(Crypto.sha256(sdp.toByteArray()))}" + if (safe) "|pq" else ""
        if (!Crypto.verify(hostPub, text, d.optString("sig"))) return end("The computer's identity could not be confirmed.")
        quantumSafe = safe

        val servers = iceServers(d.optJSONArray("ice"))
        val relayOffered = servers.any { s -> s.urls.any { it.startsWith("turn") } }
        val config = PeerConnection.RTCConfiguration(servers).apply {
            sdpSemantics = PeerConnection.SdpSemantics.UNIFIED_PLAN
        }
        val conn = Rtc.factory(context).createPeerConnection(config, Observer()) ?: return end("The connection could not be created.")
        pc = conn
        conn.setRemoteDescription(object : Sdp() {
            override fun onSetSuccess() {
                conn.createAnswer(object : Sdp() {
                    override fun onCreateSuccess(made: SessionDescription) {
                        // Sound is taken in stereo only when the answer says so.
                        val stereo = made.description.lines().joinToString("\r\n") {
                            if (it.startsWith("a=fmtp:") && "useinbandfec" in it && "stereo=1" !in it) "${it.trimEnd()};stereo=1" else it.trimEnd()
                        }
                        val desc = SessionDescription(made.type, stereo)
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

    private fun sendAnswer() {
        val made = pc?.localDescription?.description ?: return
        if (answered || state != State.CONNECTING) return
        val sdp = Rtc.withAddresses(made, addresses.all())
        answered = true
        val text = "karst1|answer|$nh|$nc|${Crypto.hex(Crypto.sha256(sdp.toByteArray()))}"
        relay?.send(JSONObject().put("t", "answer").put("sdp", sdp).put("sig", Crypto.sign(text)))
    }

    fun send(msg: JSONObject) {
        val ch = channel ?: return
        if (ch.state() == DataChannel.State.OPEN) ch.send(DataChannel.Buffer(ByteBuffer.wrap(msg.toString().toByteArray()), false))
    }

    /** A message on the "files" channel. False when it could not be sent. */
    fun sendFile(msg: JSONObject): Boolean = sendFile(ByteBuffer.wrap(msg.toString().toByteArray()), false)

    fun sendFile(data: ByteBuffer, binary: Boolean): Boolean {
        val ch = files ?: return false
        return runCatching { ch.state() == DataChannel.State.OPEN && ch.send(DataChannel.Buffer(data, binary)) }.getOrDefault(false)
    }

    /** How many bytes of file data still wait to leave the phone. */
    fun fileBacklog(): Long = runCatching { files?.bufferedAmount() }.getOrNull() ?: 0

    fun close() = end(null)

    // A connection that has gone quiet rarely comes back; waiting half a minute for the final
    // word would leave a frozen picture on screen all that time.
    private val lost = Runnable { end(LOST) }

    private fun end(reason: String?) {
        if (state == State.ENDED) return
        state = State.ENDED
        main.removeCallbacksAndMessages(null)
        // Tell the computer at once, over whichever path is open.
        runCatching { relay?.send(JSONObject().put("t", "bye")) }
        runCatching { send(JSONObject().put("t", "bye")) }
        relay?.close()
        relay = null
        helpers.forEach { it.close() }
        helpers.clear()
        runCatching { track?.removeSink(sink) }
        main.removeCallbacks(measure)
        val conn = pc
        pc = null
        channel = null
        files = null
        // Closing can take a moment, so it stays off the main thread.
        Thread { Thread.sleep(200); runCatching { conn?.dispose() } }.start()
        onState(State.ENDED, reason)
    }

    private inner class Observer : PeerConnection.Observer {
        override fun onIceGatheringChange(s: PeerConnection.IceGatheringState) {}

        override fun onConnectionChange(s: PeerConnection.PeerConnectionState) {
            main.post {
                when (s) {
                    PeerConnection.PeerConnectionState.CONNECTED -> if (state == State.CONNECTING) {
                        state = State.CONNECTED
                        // From here on the session runs directly; the relay is no longer needed.
                        relay?.close()
                        relay = null
                        onState(State.CONNECTED, null)
                        main.postDelayed(measure, 1000)
                    } else {
                        main.removeCallbacks(lost)
                    }
                    PeerConnection.PeerConnectionState.DISCONNECTED -> if (state == State.CONNECTED) {
                        main.removeCallbacks(lost)
                        main.postDelayed(lost, 6000)
                    }
                    PeerConnection.PeerConnectionState.FAILED -> end(if (state == State.CONNECTED) LOST else "We couldn't connect to ${host.name}.")
                    PeerConnection.PeerConnectionState.CLOSED -> end(null)
                    else -> {}
                }
            }
        }

        override fun onTrack(transceiver: RtpTransceiver) {
            val t = transceiver.receiver.track() as? VideoTrack ?: return
            main.post { track = t; t.addSink(sink) }
        }

        override fun onDataChannel(ch: DataChannel) {
            // The computer opens two channels, and each is known by its name.
            if (ch.label() == "files") {
                files = ch
                ch.registerObserver(object : DataChannel.Observer {
                    override fun onBufferedAmountChange(previous: Long) {}
                    override fun onStateChange() {}
                    override fun onMessage(buffer: DataChannel.Buffer) {
                        val bytes = ByteArray(buffer.data.remaining()).also { buffer.data.get(it) }
                        if (state != State.ENDED) onFile(buffer.binary, bytes)
                    }
                })
                return
            }
            if (ch.label() != "input") return
            channel = ch
            ch.registerObserver(object : DataChannel.Observer {
                override fun onBufferedAmountChange(previous: Long) {}
                override fun onStateChange() {}
                override fun onMessage(buffer: DataChannel.Buffer) {
                    val bytes = ByteArray(buffer.data.remaining()).also { buffer.data.get(it) }
                    val msg = runCatching { JSONObject(String(bytes)) }.getOrNull() ?: return
                    main.post {
                        if (state == State.ENDED) return@post
                        if (msg.optString("t") == "pong") {
                            if (msg.optInt("n") == pingSent.first) tap = ((android.os.SystemClock.elapsedRealtime() - pingSent.second) / 2).toInt()
                            return@post
                        }
                        // Kept for the day this computer sleeps and has to be woken.
                        if (msg.optString("t") == "scr") Store(context).run { setNet(host.id, msg.optString("net")); msg.optString("relay").takeIf(::isRelay)?.let { setRelay(host.id, it) } }
                        msg.optJSONArray("mac")?.let { a -> Store(context).setMacs(host.id, (0 until a.length()).map { i -> a.optString(i) }.filter { m -> m.isNotEmpty() }) }
                        onMessage(msg)
                    }
                }
            })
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
        override fun onCreateFailure(error: String) = main.post { end("The session could not be set up.") }.let {}
        override fun onSetFailure(error: String) = main.post { end("The session could not be set up.") }.let {}
    }
}
