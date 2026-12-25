package net.zorglub.karst

import android.content.Context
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
import java.nio.ByteBuffer

/** What libwebrtc needs once per app. */
object Rtc {
    val egl: EglBase by lazy { EglBase.create() }
    private var factory: PeerConnectionFactory? = null

    fun factory(context: Context): PeerConnectionFactory = factory ?: run {
        PeerConnectionFactory.initialize(PeerConnectionFactory.InitializationOptions.builder(context.applicationContext).createInitializationOptions())
        PeerConnectionFactory.builder()
            .setVideoDecoderFactory(DefaultVideoDecoderFactory(egl.eglBaseContext))
            .setVideoEncoderFactory(DefaultVideoEncoderFactory(egl.eglBaseContext, false, false))
            .createPeerConnectionFactory()
            .also { factory = it }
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
    }

    private val main = Handler(Looper.getMainLooper())
    private val hostPub = Crypto.unb64(host.pub)
    private val nc = Crypto.nonce()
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
            "msg" -> {
                val d = ev.getJSONObject("d")
                when (d.optString("t")) {
                    "offer" -> onOffer(d)
                    "error" -> end(
                        when (d.optString("code")) {
                            "unknown-device" -> "${host.name} no longer knows this phone. Please remove it and pair again."
                            else -> "${host.name} couldn't start the session: ${d.optString("detail")}"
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
        val text = "karst1|offer|$nc|$nh|${Crypto.hex(Crypto.sha256(sdp.toByteArray()))}"
        if (!Crypto.verify(hostPub, text, d.optString("sig"))) return end("The computer's identity could not be confirmed.")

        val config = PeerConnection.RTCConfiguration(iceServers(d.optJSONArray("ice"))).apply {
            sdpSemantics = PeerConnection.SdpSemantics.UNIFIED_PLAN
        }
        val conn = Rtc.factory(context).createPeerConnection(config, Observer()) ?: return end("The connection could not be created.")
        pc = conn
        conn.setRemoteDescription(object : Sdp() {
            override fun onSetSuccess() {
                conn.createAnswer(object : Sdp() {
                    override fun onCreateSuccess(desc: SessionDescription) {
                        conn.setLocalDescription(object : Sdp() {
                            // The answer goes out once every address has been collected (see
                            // Observer.onIceGatheringChange), or after four seconds with what we have.
                            override fun onSetSuccess() {
                                main.postDelayed({ sendAnswer() }, 1_200)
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
        val sdp = pc?.localDescription?.description ?: return
        if (answered || state != State.CONNECTING) return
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
        val conn = pc
        pc = null
        channel = null
        files = null
        // Closing can take a moment, so it stays off the main thread.
        Thread { Thread.sleep(200); runCatching { conn?.dispose() } }.start()
        onState(State.ENDED, reason)
    }

    private inner class Observer : PeerConnection.Observer {
        override fun onIceGatheringChange(s: PeerConnection.IceGatheringState) {
            if (s == PeerConnection.IceGatheringState.COMPLETE) main.post { sendAnswer() }
        }

        override fun onConnectionChange(s: PeerConnection.PeerConnectionState) {
            main.post {
                when (s) {
                    PeerConnection.PeerConnectionState.CONNECTED -> if (state == State.CONNECTING) {
                        state = State.CONNECTED
                        // From here on the session runs directly; the relay is no longer needed.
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
        override fun onIceCandidate(candidate: IceCandidate) {}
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
