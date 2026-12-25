package net.zorglub.karst

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.os.SystemClock

/**
 * Keeps a session open while Karst is not in front.
 *
 * Android cuts the network of an app in the background after a few seconds. An app that shows
 * a notification for what it is doing is left alone, so the session, and a file on its way,
 * carry on while another app is used.
 */
class KeepAlive : Service() {
    companion object {
        private const val CHANNEL = "open"
        private const val DISCONNECT = "net.zorglub.karst.DISCONNECT"

        /** What "Disconnect" in the notification does; set by the session on screen. */
        var onDisconnect: (() -> Unit)? = null

        private var running: KeepAlive? = null

        /**
         * Shows the file that is on its way in the notification, or takes it out again with a
         * null [name]. While a file is on its way the phone is kept awake, screen off or not.
         */
        fun progress(name: String?, index: Int = 0, total: Int = 0, percent: Int = 0) {
            running?.show(name, index, total, percent)
        }

        // Only an app in front may start this, so a start that Android refuses is let go: the
        // session then simply behaves as it did before.
        fun start(context: Context, computer: String) {
            val intent = Intent(context, KeepAlive::class.java).putExtra("computer", computer)
            runCatching { if (Build.VERSION.SDK_INT >= 26) context.startForegroundService(intent) else context.startService(intent) }
        }

        fun stop(context: Context) {
            runCatching { context.stopService(Intent(context, KeepAlive::class.java)) }
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == DISCONNECT) {
            onDisconnect?.invoke()
            stopSelf()
            return START_NOT_STICKY
        }
        computer = intent?.getStringExtra("computer") ?: "your computer"
        running = this
        val notification = build(null, 0, 0, 0)
        if (Build.VERSION.SDK_INT >= 29) {
            startForeground(1, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
        } else {
            startForeground(1, notification)
        }
        return START_NOT_STICKY
    }

    private var computer = "your computer"
    private var shown: String? = null
    private var shownAt = 0L
    private var awake: PowerManager.WakeLock? = null

    private fun show(name: String?, index: Int, total: Int, percent: Int) {
        // Android drops updates that come too quickly, so one a second is plenty.
        val what = if (name == null) null else "$name $index"
        val now = SystemClock.elapsedRealtime()
        if (what == shown && (name == null || now - shownAt < 1000)) return
        shown = what
        shownAt = now
        if (name != null && awake == null) {
            awake = runCatching {
                getSystemService(PowerManager::class.java).newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "karst:transfer").apply { acquire(60 * 60_000L) }
            }.getOrNull()
        }
        if (name == null) rest()
        runCatching { getSystemService(NotificationManager::class.java).notify(1, build(name, index, total, percent)) }
    }

    private fun rest() {
        runCatching { awake?.release() }
        awake = null
    }

    override fun onDestroy() {
        if (running === this) running = null
        rest()
        super.onDestroy()
    }

    private fun build(file: String?, index: Int, total: Int, percent: Int): Notification {
        val manager = getSystemService(NotificationManager::class.java)
        // It makes no sound, but it is not a "silent" one either: some phones keep the icons of
        // those out of the status bar.
        manager.deleteNotificationChannel("session")
        manager.createNotificationChannel(
            NotificationChannel(CHANNEL, "Open session", NotificationManager.IMPORTANCE_DEFAULT).apply {
                setSound(null, null)
                enableVibration(false)
                setShowBadge(false)
            },
        )
        val immutable = PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        val open = PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP), immutable)
        val end = PendingIntent.getService(this, 1, Intent(this, KeepAlive::class.java).setAction(DISCONNECT), immutable)
        return Notification.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.ic_stat_session)
            .setContentTitle("You're connected to $computer")
            .setContentText(
                when {
                    file == null -> "Tap to go back to the session."
                    total > 1 -> "$file, $index of $total, $percent%"
                    else -> "$file, $percent%"
                },
            )
            .apply { if (file != null) setProgress(100, percent, false) }
            .setContentIntent(open)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setCategory(Notification.CATEGORY_SERVICE)
            // Shown at once: Android would otherwise hold it back for ten seconds.
            .apply { if (Build.VERSION.SDK_INT >= 31) setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE) }
            .addAction(Notification.Action.Builder(null, "Disconnect", end).build())
            .build()
    }

    // Swiping Karst away ends the session, and the notification goes with it.
    override fun onTaskRemoved(rootIntent: Intent?) {
        onDisconnect?.invoke()
        stopSelf()
    }
}
