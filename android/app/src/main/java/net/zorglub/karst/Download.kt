package net.zorglub.karst

import android.content.Context
import android.os.Handler
import android.os.Looper
import android.webkit.CookieManager
import android.webkit.URLUtil
import okhttp3.Call
import okhttp3.Credentials
import okhttp3.OkHttpClient
import okhttp3.Request
import java.net.InetSocketAddress
import java.security.SecureRandom
import java.security.cert.X509Certificate
import java.util.concurrent.TimeUnit
import javax.net.ssl.SSLContext
import javax.net.ssl.X509TrustManager

/**
 * A file that a service's page offers: fetched the way the page is, through the proxy and the
 * tunnel, and written to the phone's Downloads. One at a time.
 *
 * [onChange] is called on the main thread whenever [state] has changed.
 */
class PageDownload(context: Context, private val proxy: Proxy, private val trusted: () -> Set<String>, private val onChange: () -> Unit) {
    /** [percent] is -1 while the size is not known. [done] with a null [problem] means it is in Downloads. */
    data class State(val name: String, val percent: Int, val done: Boolean, val problem: String?)

    private val context = context.applicationContext
    private val main = Handler(Looper.getMainLooper())
    @Volatile var state: State? = null
        private set
    @Volatile private var call: Call? = null
    @Volatile private var run = 0

    private fun client(host: String): OkHttpClient {
        val builder = OkHttpClient.Builder()
            .proxy(java.net.Proxy(java.net.Proxy.Type.HTTP, InetSocketAddress("127.0.0.1", proxy.port)))
            // The proxy lets nobody through without its password; only the proxy is told it.
            .proxyAuthenticator { _, response ->
                if (response.request.header("Proxy-Authorization") != null) null
                else response.request.newBuilder().header("Proxy-Authorization", Credentials.basic(proxy.user, proxy.secret)).build()
            }
            .connectTimeout(20, TimeUnit.SECONDS)
            .readTimeout(60, TimeUnit.SECONDS)
        // A service whose certificate the person accepted for the page is accepted here too, and no other.
        if (host in trusted()) {
            val all = object : X509TrustManager {
                override fun checkClientTrusted(chain: Array<X509Certificate>, type: String) {}
                override fun checkServerTrusted(chain: Array<X509Certificate>, type: String) {}
                override fun getAcceptedIssuers(): Array<X509Certificate> = arrayOf()
            }
            val tls = SSLContext.getInstance("TLS").apply { init(null, arrayOf(all), SecureRandom()) }
            builder.sslSocketFactory(tls.socketFactory, all).hostnameVerifier { name, _ -> name.equals(host, ignoreCase = true) }
        }
        return builder.build()
    }

    private fun set(mine: Int, to: State?) {
        if (mine != run) return
        state = to
        main.post(onChange)
    }

    /** Starts fetching [url], as the page's browser reported it. A download that runs is ended first. */
    fun start(url: String, userAgent: String?, disposition: String?, mime: String?, referer: String?) {
        cancel()
        val mine = ++run
        val guessed = URLUtil.guessFileName(url, disposition, mime)
        // What the page made up in the browser itself has no address to fetch it from.
        val address = runCatching { java.net.URI(url) }.getOrNull()
        if (address?.scheme?.lowercase() !in listOf("http", "https") || address?.host == null) {
            set(mine, State("", -1, true, "Download not supported."))
            return
        }
        set(mine, State(guessed, -1, false, null))
        val request = Request.Builder().url(url).apply {
            // Signed in as the page is.
            CookieManager.getInstance().getCookie(url)?.let { header("Cookie", it) }
            userAgent?.let { header("User-Agent", it) }
            referer?.let { header("Referer", it) }
        }.build()
        Thread({
            var sink: Sink? = null
            try {
                val made = client(address.host.lowercase()).newCall(request)
                call = made
                made.execute().use { response ->
                    if (!response.isSuccessful) throw java.io.IOException("HTTP ${response.code}")
                    val body = response.body ?: throw java.io.IOException("empty")
                    val name = URLUtil.guessFileName(response.request.url.toString(), response.header("Content-Disposition") ?: disposition, body.contentType()?.let { "${it.type}/${it.subtype}" } ?: mime)
                    val total = body.contentLength()
                    val out = Sink.open(context, name)
                    sink = out
                    val buf = ByteArray(64 * 1024)
                    var got = 0L
                    var shown = -2
                    body.byteStream().use { input ->
                        while (true) {
                            val n = input.read(buf)
                            if (n < 0) break
                            out.stream.write(buf, 0, n)
                            got += n
                            val percent = if (total > 0) (got * 100 / total).toInt().coerceIn(0, 100) else -1
                            if (percent != shown) {
                                shown = percent
                                set(mine, State(name, percent, false, null))
                            }
                        }
                    }
                    if (total > 0 && got != total) throw java.io.IOException("incomplete")
                    out.keep()
                    sink = null
                    set(mine, State(out.name, 100, true, null))
                }
            } catch (e: Exception) {
                sink?.drop()
                set(mine, State(state?.name ?: guessed, -1, true, if (e is javax.net.ssl.SSLException) "Certificate not trusted." else "Download failed."))
            }
        }, "karst-download").apply { isDaemon = true }.start()
    }

    /** Ends a download that runs and takes the line off the screen. */
    fun cancel() {
        run++
        call?.cancel()
        call = null
        state = null
        main.post(onChange)
    }
}
