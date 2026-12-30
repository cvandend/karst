package net.zorglub.karst

import android.util.Base64
import java.io.BufferedInputStream
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.net.Socket
import java.security.MessageDigest
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors
import java.util.concurrent.Future
import java.util.concurrent.TimeUnit

/**
 * The door between the page on screen and the tunnel: a web proxy that only this phone can
 * reach, and of this phone only who knows its password. The page's browser is told to send
 * everything through it. A request for one of the computer's services goes into the tunnel;
 * any other address is fetched from the phone's own network, as a browser would.
 *
 * Other apps on the phone can connect to the port, so every request has to carry the password,
 * which is made anew each time and given to nobody but the page's browser.
 */
class Proxy(private val services: () -> List<Service>, private val tunnel: (waitMs: Long) -> Tunnel?) {
    val user = "karst"
    val secret: String = Crypto.nonce() + Crypto.nonce()
    /** Tells this proxy's question for the password apart from a website's. */
    val realm: String = "karst-" + Crypto.nonce()
    /**
     * An empty page this proxy answers itself. The viewer opens it first: the password is asked
     * for and given there, and the browser then sends it along with every later request. A
     * page's own background worker cannot be asked, so its requests would be refused otherwise.
     */
    val first = "http://karst.invalid/"

    private val server = ServerSocket(0, 64, InetAddress.getByAddress(byteArrayOf(127, 0, 0, 1)))
    val port: Int get() = server.localPort
    private val pool = Executors.newCachedThreadPool { r -> Thread(r, "karst-proxy").apply { isDaemon = true } }
    private val sockets = ConcurrentHashMap.newKeySet<Socket>()
    @Volatile private var open = true
    private val expected = "Basic " + Base64.encodeToString("$user:$secret".toByteArray(), Base64.NO_WRAP)

    fun start() {
        pool.execute {
            while (open) {
                val socket = try {
                    server.accept()
                } catch (e: IOException) {
                    break
                }
                runCatching { pool.execute { serve(socket) } }.onFailure { runCatching { socket.close() } }
            }
        }
    }

    fun close() {
        open = false
        runCatching { server.close() }
        sockets.forEach { runCatching { it.close() } }
        pool.shutdownNow()
    }

    /** The far end of a connection: a service through the tunnel, or an address on the phone's own network. */
    private interface Upstream {
        /** Bytes read, or -1 at the end. */
        fun read(buf: ByteArray): Int
        fun write(buf: ByteArray, offset: Int, length: Int)
        fun finish()
        fun close()
    }

    private class Through(private val conn: Tunnel.Conn) : Upstream {
        private var rest: ByteArray? = null
        private var at = 0
        override fun read(buf: ByteArray): Int {
            var have = rest
            if (have == null || at >= have.size) {
                have = conn.read() ?: return -1
                rest = have
                at = 0
            }
            val n = minOf(buf.size, have.size - at)
            System.arraycopy(have, at, buf, 0, n)
            at += n
            return n
        }
        override fun write(buf: ByteArray, offset: Int, length: Int) = conn.write(buf, offset, length)
        override fun finish() = conn.eof()
        override fun close() = conn.close()
    }

    private class Direct(private val socket: Socket, private val onClose: () -> Unit) : Upstream {
        private val input = socket.getInputStream()
        private val output = socket.getOutputStream()
        override fun read(buf: ByteArray): Int = input.read(buf)
        override fun write(buf: ByteArray, offset: Int, length: Int) = output.write(buf, offset, length)
        override fun finish() = socket.shutdownOutput()
        override fun close() {
            onClose()
            socket.close()
        }
    }

    private class Refused(val status: Int, val text: String) : Exception()

    private fun reach(host: String, port: Int): Upstream {
        val list = services()
        val service = list.firstOrNull { it.web && it.target == (host to port) }
        if (service != null) {
            val t = tunnel(12_000) ?: throw Refused(502, "Computer not connected.")
            return try {
                Through(t.open(service.id))
            } catch (e: IOException) {
                throw Refused(502, when (e.message) {
                    "unknown" -> "Service removed."
                    "busy" -> "Too many connections."
                    "closed" -> "Computer not connected."
                    else -> "Service unreachable."
                })
            }
        }
        // The same machine at another port is not on the list. It is not looked for on the
        // phone's own network either: there the address may belong to something else.
        if (list.any { it.target?.first == host }) throw Refused(403, "Not a listed service.")
        val socket = Socket()
        try {
            socket.connect(InetSocketAddress(host, port), 10_000)
            socket.tcpNoDelay = true
        } catch (e: Exception) {
            runCatching { socket.close() }
            throw Refused(502, "Address unreachable.")
        }
        sockets += socket
        return Direct(socket) { sockets -= socket }
    }

    private fun serve(client: Socket) {
        sockets += client
        var up: Upstream? = null
        try {
            client.tcpNoDelay = true
            val input = BufferedInputStream(client.getInputStream(), 16384)
            val out = client.getOutputStream()
            val head = readHead { input.read() }?.let { String(it, Charsets.ISO_8859_1) } ?: return
            val lines = head.trimEnd('\r', '\n').split("\r\n")
            val first = lines[0].split(" ")
            if (first.size != 3) return answer(out, 400, "Bad request.")
            val method = first[0]
            val target = first[1]
            val headers = lines.drop(1)
            val given = headers.firstOrNull { it.startsWith("proxy-authorization:", ignoreCase = true) }?.substringAfter(':')?.trim() ?: ""
            if (!MessageDigest.isEqual(given.toByteArray(), expected.toByteArray())) {
                out.write("HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"$realm\"\r\nContent-Type: text/plain\r\nContent-Length: 29\r\nConnection: close\r\n\r\nKarst proxy: no password sent".toByteArray())
                out.flush()
                return
            }
            try {
                if (method.equals("CONNECT", ignoreCase = true)) {
                    // A secure site, or a WebSocket: the bytes pass through untouched.
                    val (host, port) = hostPort(target, 443) ?: return answer(out, 400, "Bad request.")
                    up = reach(host, port)
                    out.write("HTTP/1.1 200 Connection established\r\n\r\n".toByteArray())
                    out.flush()
                    relay(client, input, out, up, plain = false)
                } else {
                    // A plain page: one request, one connection to the far end.
                    if (!target.startsWith("http://", ignoreCase = true)) return answer(out, 400, "Bad request.")
                    val after = target.substring(7)
                    val cut = after.indexOfFirst { it == '/' || it == '?' || it == '#' }.let { if (it < 0) after.length else it }
                    val (host, port) = hostPort(after.substring(0, cut).substringAfterLast('@'), 80) ?: return answer(out, 400, "Bad request.")
                    val path = after.substring(cut).substringBefore('#').let { if (it.startsWith("/")) it else "/$it" }
                    if (host == "karst.invalid") {
                        out.write("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".toByteArray())
                        out.flush()
                        return
                    }
                    // A site behind a reverse proxy often sends its visitors to its plain address,
                    // not knowing that it is served securely. When only the secure address of that
                    // machine is on the list, the page is sent there, as the reverse proxy would.
                    val listed = services().filter { it.web }.mapNotNull { it.target }
                    if (port == 80 && (host to 80) !in listed && (host to 443) in listed) {
                        val name = if (':' in host) "[$host]" else host
                        out.write("HTTP/1.1 307 Temporary Redirect\r\nLocation: https://$name$path\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".toByteArray(Charsets.ISO_8859_1))
                        out.flush()
                        return
                    }
                    up = reach(host, port)
                    val kept = headers.filter { h ->
                        val name = h.substringBefore(':').trim().lowercase()
                        name.isNotEmpty() && name != "proxy-authorization" && name != "proxy-connection" && name != "connection" && name != "keep-alive"
                    }
                    val send = (listOf("$method $path HTTP/1.1") + kept + listOf("Connection: close", "", "")).joinToString("\r\n").toByteArray(Charsets.ISO_8859_1)
                    up.write(send, 0, send.size)
                    relay(client, input, out, up, plain = true)
                }
            } catch (e: Refused) {
                answer(out, e.status, e.text)
            }
        } catch (e: Exception) {
            // A connection that broke: there is nobody to tell.
        } finally {
            runCatching { up?.close() }
            runCatching { client.close() }
            sockets -= client
        }
    }

    /** Passes bytes both ways until both sides are done, or one of them breaks. */
    private fun relay(client: Socket, input: InputStream, out: OutputStream, up: Upstream, plain: Boolean) {
        val down: Future<*> = pool.submit {
            try {
                if (plain) passHead(up, out)
                val buf = ByteArray(16384)
                while (true) {
                    val n = up.read(buf)
                    if (n < 0) break
                    out.write(buf, 0, n)
                }
                out.flush()
                // The far end is done. A plain request is over with that; on a passage the page may still have something to send.
                if (plain) client.close() else {
                    client.shutdownOutput()
                    client.soTimeout = 15_000
                }
            } catch (e: Exception) {
                runCatching { client.close() }
            }
        }
        try {
            val buf = ByteArray(16000)
            while (true) {
                val n = input.read(buf)
                if (n < 0) break
                up.write(buf, 0, n)
            }
            // The page is done sending. On a passage the far end may still answer for a while.
            if (!plain) {
                up.finish()
                runCatching { down.get(15, TimeUnit.SECONDS) }
            }
        } catch (e: Exception) {
            // Ended by the other direction, or broken.
        } finally {
            runCatching { up.close() }
            runCatching { client.close() }
            down.cancel(true)
        }
    }

    /**
     * The first lines of the answer go to the page with one change: the connection is said to
     * end with this answer. So the page's browser never sends a second request down it, which
     * could be meant for another address.
     */
    private fun passHead(up: Upstream, out: OutputStream) {
        val one = ByteArray(1)
        while (true) {
            val raw = readHead(whole = false) { if (up.read(one) < 0) -1 else one[0].toInt() and 0xff } ?: return
            if (!raw.endsWith("\r\n\r\n")) {
                // Not an answer as it should be: it passes as it is.
                out.write(raw)
                return
            }
            val lines = String(raw, Charsets.ISO_8859_1).trimEnd('\r', '\n').split("\r\n")
            val status = lines[0].split(" ").getOrNull(1)?.toIntOrNull() ?: 0
            // "Go on" and its like come before the real answer and pass unchanged.
            if (status in 100..199 && status != 101) {
                out.write(raw)
                out.flush()
                continue
            }
            val kept = lines.drop(1).filter { h ->
                val name = h.substringBefore(':').trim().lowercase()
                name != "connection" && name != "keep-alive" && name != "proxy-connection"
            }
            out.write((listOf(lines[0]) + kept + listOf("Connection: close", "", "")).joinToString("\r\n").toByteArray(Charsets.ISO_8859_1))
            return
        }
    }

    private fun ByteArray.endsWith(tail: String): Boolean =
        size >= tail.length && tail.indices.all { this[size - tail.length + it] == tail[it].code.toByte() }

    /**
     * Reads up to and with the empty line that ends a request's or an answer's first lines.
     * Null when the stream ended before anything came. When the lines never end within 64 kB:
     * null if [whole] is asked for, else what was read.
     */
    private fun readHead(whole: Boolean = true, next: () -> Int): ByteArray? {
        val got = ByteArrayOutputStream(1024)
        var run = 0
        while (got.size() < 65536) {
            val b = next()
            if (b < 0) return if (whole || got.size() == 0) null else got.toByteArray()
            got.write(b)
            // \r\n\r\n
            run = if ((run % 2 == 0 && b == 13) || (run % 2 == 1 && b == 10)) run + 1 else if (b == 13) 1 else 0
            if (run == 4) return got.toByteArray()
        }
        return if (whole) null else got.toByteArray()
    }

    private fun hostPort(text: String, usual: Int): Pair<String, Int>? {
        val host: String
        val port: String
        if (text.startsWith("[")) {
            val close = text.indexOf(']')
            if (close < 0) return null
            host = text.substring(1, close)
            port = text.substring(close + 1).removePrefix(":")
        } else {
            host = text.substringBefore(':')
            port = text.substringAfter(':', "")
        }
        val number = if (port.isEmpty()) usual else port.toIntOrNull() ?: return null
        if (host.isEmpty() || number !in 1..65535) return null
        return host.lowercase() to number
    }

    private fun answer(out: OutputStream, status: Int, text: String) {
        // A small page in Karst's own colours, readable on a phone.
        val body = "<!doctype html><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><body style=\"margin:0;padding:32px 24px;background:#242219;color:#fff;font:17px sans-serif\">$text</body>".toByteArray()
        val what = when (status) {
            400 -> "Bad Request"
            403 -> "Forbidden"
            else -> "Bad Gateway"
        }
        out.write("HTTP/1.1 $status $what\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: ${body.size}\r\nConnection: close\r\n\r\n".toByteArray())
        out.write(body)
        out.flush()
    }
}
