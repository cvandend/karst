package net.zorglub.karst

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service as AndroidService
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import java.io.IOException
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit

/**
 * A port on this phone that leads to an SSH or TCP service of a computer: an SSH client on the
 * phone connects to 127.0.0.1 and comes out at the service. Every connection to the port is one
 * connection in the tunnel.
 *
 * Any app on this phone can connect to the port while it is open. What is behind it has to ask
 * who is there itself, as SSH does.
 */
class Forward(context: Context, val host: Host, val service: Service) {
    private val main = Handler(Looper.getMainLooper())
    private val keeper = TunnelKeeper(context.applicationContext, host) { main.post { Forwards.changed() } }
    private val server = listen()
    val port: Int get() = server.localPort
    private val pool = Executors.newCachedThreadPool { r -> Thread(r, "karst-forward").apply { isDaemon = true } }
    private val sockets = ConcurrentHashMap.newKeySet<Socket>()
    @Volatile private var open = true

    val phase: TunnelKeeper.Phase get() = keeper.phase
    val problem: String? get() = keeper.problem

    /** The same port every time where it is free, so that an SSH client knows the computer again. */
    private fun listen(): ServerSocket {
        val local = InetAddress.getByAddress(byteArrayOf(127, 0, 0, 1))
        val wanted = 20000 + ((host.id + "|" + service.id).hashCode().toLong() and 0x7fffffff).toInt() % 40000
        return try {
            ServerSocket(wanted, 16, local)
        } catch (e: IOException) {
            ServerSocket(0, 16, local)
        }
    }

    fun start() {
        keeper.start()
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

    fun retry() = keeper.retry()

    fun close() {
        open = false
        runCatching { server.close() }
        sockets.forEach { runCatching { it.close() } }
        pool.shutdownNow()
        keeper.close()
    }

    private fun serve(socket: Socket) {
        sockets.add(socket)
        var conn: Tunnel.Conn? = null
        try {
            socket.tcpNoDelay = true
            // A tunnel that gave up is tried again when someone knocks.
            if (keeper.phase == TunnelKeeper.Phase.FAILED) {
                main.post { keeper.retry() }
                Thread.sleep(200)
            }
            val tunnel = keeper.current(15_000) ?: return
            val through = tunnel.open(service.id)
            conn = through
            val out = socket.getOutputStream()
            val down = pool.submit {
                try {
                    while (true) {
                        val bytes = through.read() ?: break
                        out.write(bytes)
                        out.flush()
                    }
                    // The service is done. The app on the phone may still have something to send.
                    socket.shutdownOutput()
                } catch (e: Exception) {
                    runCatching { socket.close() }
                }
            }
            val input = socket.getInputStream()
            val buf = ByteArray(16000)
            while (true) {
                val n = input.read(buf)
                if (n < 0) break
                through.write(buf, 0, n)
            }
            through.eof()
            runCatching { down.get(15, TimeUnit.SECONDS) }
            down.cancel(true)
        } catch (e: Exception) {
            // Refused by the computer, ended by the other direction, or broken.
        } finally {
            runCatching { conn?.close() }
            runCatching { socket.close() }
            sockets.remove(socket)
        }
    }
}

/** The ports that are open. Used on the main thread. */
object Forwards {
    private val list = mutableListOf<Forward>()
    /** Counts every change, so that what is on screen follows. */
    var tick by mutableStateOf(0)
        private set

    fun changed() {
        tick++
    }

    fun all(): List<Forward> = list.toList()

    fun find(hostId: String, serviceId: String): Forward? = list.firstOrNull { it.host.id == hostId && it.service.id == serviceId }

    /** Opens the port for a service, or gives the one that is open. Null when the phone has no port to give. */
    fun open(context: Context, host: Host, service: Service): Forward? {
        find(host.id, service.id)?.let { return it }
        val forward = runCatching { Forward(context, host, service) }.getOrNull() ?: return null
        forward.start()
        list.add(forward)
        ForwardService.sync(context)
        changed()
        return forward
    }

    fun close(context: Context, forward: Forward) {
        if (!list.remove(forward)) return
        forward.close()
        ForwardService.sync(context)
        changed()
    }

    fun closeHost(context: Context, hostId: String) = list.filter { it.host.id == hostId }.forEach { close(context, it) }

    fun closeAll(context: Context) = list.toList().forEach { close(context, it) }
}

/**
 * Keeps the open ports working while another app is in front: the SSH client that uses them.
 * Android leaves an app alone that shows a notification for what it is doing.
 */
class ForwardService : AndroidService() {
    companion object {
        private const val CHANNEL = "forward"
        private const val STOP = "net.zorglub.karst.FORWARD_STOP"

        /** Starts, renews or ends the notification to match the open ports. */
        fun sync(context: Context) {
            val app = context.applicationContext
            val intent = Intent(app, ForwardService::class.java)
            if (Forwards.all().isEmpty()) {
                runCatching { app.stopService(intent) }
            } else {
                // Only an app in front may start this; a port is only ever opened from the screen.
                runCatching { if (Build.VERSION.SDK_INT >= 26) app.startForegroundService(intent) else app.startService(intent) }
            }
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == STOP) Forwards.closeAll(this)
        val open = Forwards.all()
        // Android wants the notification shown for every start, also one that ends at once.
        val notification = build(open)
        if (Build.VERSION.SDK_INT >= 29) {
            startForeground(2, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
        } else {
            startForeground(2, notification)
        }
        if (open.isEmpty()) stopSelf()
        return START_NOT_STICKY
    }

    private fun build(open: List<Forward>): Notification {
        val manager = getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(
            NotificationChannel(CHANNEL, "Port forwarding", NotificationManager.IMPORTANCE_LOW).apply { setShowBadge(false) },
        )
        val immutable = PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        val show = PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP), immutable)
        val stop = PendingIntent.getService(this, 2, Intent(this, ForwardService::class.java).setAction(STOP), immutable)
        return Notification.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.ic_stat_session)
            .setContentTitle("Port forwarding active")
            .setContentText(open.joinToString(", ") { "${it.service.name} 127.0.0.1:${it.port}" })
            .setContentIntent(show)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setCategory(Notification.CATEGORY_SERVICE)
            .apply { if (Build.VERSION.SDK_INT >= 31) setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE) }
            .addAction(Notification.Action.Builder(null, "Stop", stop).build())
            .build()
    }

    // Swiping Karst away closes the ports, and the notification goes with them.
    override fun onTaskRemoved(rootIntent: Intent?) {
        Forwards.closeAll(this)
        stopSelf()
    }
}
