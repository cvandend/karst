package net.zorglub.karst

import android.app.DownloadManager
import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.webkit.MimeTypeMap
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.TextButton
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.delay
import org.json.JSONObject
import java.io.File
import java.io.IOException
import java.io.OutputStream
import java.nio.ByteBuffer
import java.text.DateFormat
import java.util.Date
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit

/** One file or folder on the computer. */
internal data class Entry(val name: String, val path: String, val dir: Boolean, val size: Long, val time: Long)

/** The most file data in one message. */
private const val CHUNK = 16_000

/** Sending waits while more than this is still on its way out, so the picture keeps its share. */
private const val BACKLOG = 256 * 1024L

private const val STOPPED = "The transfer was stopped."
private const val LATE = "The computer didn't answer in time."
private const val LOCKED = "The computer is locked. Please unlock it first."
private const val NOBODY = "Nobody is signed in on the computer."

/** A transfer that did not work out, with the sentence that tells the user why. */
private class Fail(message: String, val byHost: Boolean = false) : Exception(message)

/**
 * The files of one session: the listings for the browser, and the transfers, which run one after
 * another on a thread of their own. It belongs to the session and not to a sheet, so closing a
 * sheet stops nothing. What the screen shows is in [now] and [notice].
 */
internal class Transfers(private val context: Context) {
    class Progress(val name: String, val index: Int, val total: Int, val percent: Int, val batch: Int)

    private sealed class Job {
        class Get(val files: List<Entry>) : Job()
        class Put(val files: List<Uri>, val dir: String, val dirName: String) : Job()
    }

    @Volatile var session: Session? = null

    /** The file that is on its way, or null when nothing is. */
    var now by mutableStateOf<Progress?>(null)
        private set

    /** One sentence about how the last transfers went. */
    var notice by mutableStateOf<String?>(null)

    private val main = Handler(Looper.getMainLooper())
    private val jobs = LinkedBlockingQueue<Job>()
    private val inbox = LinkedBlockingQueue<Any>()
    private var worker: Thread? = null
    @Volatile private var closed = false
    @Volatile private var lastId = 0
    @Volatile private var activeId = 0
    @Volatile private var listId = 0
    private var onListing: ((JSONObject) -> Unit)? = null

    // Transfers that were asked for together are a batch. Stop names the batch it was pressed
    // for, so a press that comes just as one ends cannot hit the next.
    @Volatile private var batch = 0
    @Volatile private var stoppedBatch = -1

    @Synchronized private fun newId(): Int = ++lastId

    // ── From the screen (main thread) ──

    /** Asks for a folder, or with [query] for what is found below it. The answer comes in parts. */
    fun list(path: String, query: String, onPart: (JSONObject) -> Unit) {
        val id = newId()
        listId = id
        onListing = onPart
        main.removeCallbacks(listLate)
        val msg = JSONObject().put("t", "ls").put("id", id).put("p", path)
        if (query.isNotEmpty()) msg.put("q", query)
        if (session?.sendFile(msg) == true) {
            main.postDelayed(listLate, 30_000)
        } else {
            main.post { listed(JSONObject().put("t", "err").put("id", id).put("code", "failed")) }
        }
    }

    private val listLate = Runnable { listed(JSONObject().put("t", "err").put("id", listId).put("code", "late")) }

    private fun listed(msg: JSONObject) {
        if (closed || listId == 0 || msg.optInt("id") != listId) return
        main.removeCallbacks(listLate)
        if (msg.optString("t") == "ls" && msg.optBoolean("more")) main.postDelayed(listLate, 30_000) else listId = 0
        onListing?.invoke(msg)
    }

    fun get(files: List<Entry>) = add(Job.Get(files))

    fun put(files: List<Uri>, dir: String, dirName: String) = add(Job.Put(files, dir, dirName))

    private fun add(job: Job) {
        if (closed) return
        notice = null
        jobs.put(job)
        if (worker == null) worker = Thread({ work() }, "karst-files").also { it.start() }
    }

    /** Stops the file that is on its way and the ones that wait behind it. */
    fun stop() {
        val p = now ?: return
        jobs.clear()
        stoppedBatch = p.batch
    }

    /** The session is over: nothing more is sent, and a half-written file is removed. */
    fun close() {
        if (closed) return
        closed = true
        main.removeCallbacks(listLate)
        jobs.clear()
        activeId.let { if (it != 0) session?.sendFile(JSONObject().put("t", "stop").put("id", it)) }
        worker?.interrupt()
        now = null
    }

    // ── From the computer (libwebrtc's thread) ──

    fun incoming(binary: Boolean, bytes: ByteArray) {
        if (closed) return
        if (binary) {
            // File data goes straight to the thread that writes it. What belongs to a transfer
            // that was stopped is dropped here.
            if (bytes.size >= 4 && ByteBuffer.wrap(bytes).int == activeId && activeId != 0) inbox.put(bytes)
            return
        }
        val msg = runCatching { JSONObject(String(bytes)) }.getOrNull() ?: return
        val id = msg.optInt("id")
        if (id != 0 && id == activeId) inbox.put(msg)
        else if (id != 0 && id == listId) main.post { listed(msg) }
    }

    // ── The transfers (their own thread) ──

    private fun work() {
        try {
            while (!closed) run(jobs.take())
        } catch (e: InterruptedException) {
            // The session has ended.
        }
    }

    private fun run(job: Job) {
        val mine = ++batch
        val total = when (job) { is Job.Get -> job.files.size; is Job.Put -> job.files.size }
        var name = ""
        var error: String? = null
        for (i in 0 until total) {
            try {
                if (stoppedBatch == mine) throw Fail(STOPPED)
                name = when (job) {
                    is Job.Get -> getOne(job.files[i], i + 1, total, mine)
                    is Job.Put -> putOne(job.files[i], job.dir, i + 1, total, mine)
                }
            } catch (e: Fail) {
                error = e.message
                break
            } catch (e: InterruptedException) {
                throw e
            } catch (e: Exception) {
                // Whatever else goes wrong with one file must not take the app down with it.
                error = "The file couldn't be transferred. Please try again."
                break
            }
        }
        if (closed) return
        val text = error ?: when (job) {
            is Job.Get -> if (total == 1) "$name is in your Downloads." else "$total files are in your Downloads."
            is Job.Put -> if (total == 1) "$name was sent to ${job.dirName}." else "$total files were sent to ${job.dirName}."
        }
        main.post { if (!closed) { now = null; notice = text } }
    }

    private var shown = -1

    private fun progress(name: String, index: Int, total: Int, done: Long, size: Long, batch: Int) {
        val percent = if (size <= 0) 0 else (done * 100 / size).toInt().coerceIn(0, 100)
        if (percent == shown) return
        shown = percent
        main.post { if (!closed) now = Progress(name, index, total, percent, batch) }
    }

    /** The next message of the transfer that is running. */
    private fun await(mine: Int, ms: Long = 30_000): Any {
        val until = System.currentTimeMillis() + ms
        while (true) {
            if (closed) throw InterruptedException()
            if (stoppedBatch == mine) throw Fail(STOPPED)
            val m = inbox.poll(200, TimeUnit.MILLISECONDS)
            if (m != null) return m
            if (System.currentTimeMillis() > until) throw Fail(LATE)
        }
    }

    private fun begin(): Int {
        val id = newId()
        inbox.clear()
        activeId = id
        shown = -1
        return id
    }

    private fun say(msg: JSONObject) {
        if (session?.sendFile(msg) != true) throw Fail("The file couldn't be transferred. Please try again.")
    }

    /** Leaves a transfer that went wrong: the computer is told, unless it said so itself. */
    private fun leave(id: Int, e: Exception) {
        activeId = 0
        if (e !is Fail || !e.byHost) session?.sendFile(JSONObject().put("t", "stop").put("id", id))
    }

    private fun refused(msg: JSONObject, name: String, sending: Boolean) = Fail(
        when (msg.optString("code")) {
            "locked" -> LOCKED
            "nobody" -> NOBODY
            "denied" -> if (sending) "You don't have access to this folder." else "You don't have access to $name."
            "gone" -> if (sending) "This folder is no longer there." else "$name is no longer there."
            "full" -> "The computer's disk is full."
            else -> "$name couldn't be transferred. Please try again."
        },
        byHost = true,
    )

    private fun getOne(file: Entry, index: Int, total: Int, mine: Int): String {
        val id = begin()
        var sink: Sink? = null
        try {
            progress(file.name, index, total, 0, 0, mine)
            say(JSONObject().put("t", "get").put("id", id).put("p", file.path))
            var size = -1L
            var got = 0L
            while (true) {
                val m = await(mine)
                if (m is ByteArray) {
                    val out = sink ?: continue
                    try {
                        out.stream.write(m, 4, m.size - 4)
                    } catch (e: IOException) {
                        throw Fail("${file.name} couldn't be saved on your phone.")
                    }
                    got += m.size - 4
                    progress(file.name, index, total, got, size, mine)
                } else if (m is JSONObject) {
                    when (m.optString("t")) {
                        "get" -> {
                            size = m.optLong("size")
                            sink = runCatching { Sink.open(context, file.name) }.getOrNull() ?: throw Fail("${file.name} couldn't be saved on your phone.")
                        }
                        "done" -> {
                            val out = sink
                            // Every byte must be there before the file gets its place.
                            if (out == null || got != size) throw Fail("${file.name} couldn't be transferred. Please try again.")
                            sink = null
                            activeId = 0
                            if (!runCatching { out.keep() }.isSuccess) {
                                out.drop()
                                throw Fail("${file.name} couldn't be saved on your phone.", byHost = true)
                            }
                            return out.name
                        }
                        "err" -> throw refused(m, file.name, false)
                    }
                }
            }
        } catch (e: Exception) {
            leave(id, e)
            throw e
        } finally {
            // Clears the mark of an ended session, which would get in the way of removing the file.
            val ended = Thread.interrupted()
            sink?.drop()
            if (ended) Thread.currentThread().interrupt()
        }
    }

    private fun putOne(uri: Uri, dir: String, index: Int, total: Int, mine: Int): String {
        val id = begin()
        var name = "The file"
        try {
            val resolver = context.contentResolver
            var size = -1L
            runCatching {
                resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)?.use { c ->
                    if (c.moveToFirst()) {
                        c.getString(0)?.takeIf { it.isNotBlank() }?.let { name = it }
                        if (!c.isNull(1)) size = c.getLong(1)
                    }
                }
            }
            val unread = Fail("$name couldn't be read on your phone.")
            // Some apps don't say how large their file is, and the computer wants to know first.
            if (size < 0) {
                size = runCatching {
                    resolver.openInputStream(uri)!!.use { s ->
                        val b = ByteArray(65536)
                        var n = 0L
                        while (true) { val r = s.read(b); if (r < 0) break; n += r }
                        n
                    }
                }.getOrNull() ?: throw unread
            }
            progress(name, index, total, 0, 0, mine)
            say(JSONObject().put("t", "put").put("id", id).put("dir", dir).put("name", name).put("size", size))
            var finalName = name
            while (true) {
                val m = await(mine) as? JSONObject ?: continue
                if (m.optString("t") == "err") throw refused(m, name, true)
                if (m.optString("t") == "put") { finalName = m.optString("name", name); break }
            }
            val input = runCatching { resolver.openInputStream(uri) }.getOrNull() ?: throw unread
            input.use { stream ->
                val buf = ByteArray(4 + CHUNK)
                ByteBuffer.wrap(buf).putInt(id)
                var sent = 0L
                while (sent < size) {
                    val want = minOf(CHUNK.toLong(), size - sent).toInt()
                    val n = try { stream.read(buf, 4, want) } catch (e: IOException) { throw unread }
                    if (n < 0) throw unread
                    // The computer speaks up in the middle when it cannot go on, for example with a full disk.
                    (inbox.poll() as? JSONObject)?.let { if (it.optString("t") == "err") throw refused(it, name, true) }
                    var waited = 0
                    while ((session?.fileBacklog() ?: 0) > BACKLOG) {
                        if (closed) throw InterruptedException()
                        if (stoppedBatch == mine) throw Fail(STOPPED)
                        if (++waited > 6000) throw Fail(LATE)
                        Thread.sleep(5)
                    }
                    if (closed) throw InterruptedException()
                    if (stoppedBatch == mine) throw Fail(STOPPED)
                    // The channel takes a copy, so the same buffer serves for every piece.
                    if (session?.sendFile(ByteBuffer.wrap(buf, 0, 4 + n), true) != true) throw Fail("$name couldn't be transferred. Please try again.")
                    sent += n
                    progress(name, index, total, sent, size, mine)
                }
            }
            say(JSONObject().put("t", "end").put("id", id))
            while (true) {
                val m = await(mine, 60_000) as? JSONObject ?: continue
                if (m.optString("t") == "err") throw refused(m, name, true)
                if (m.optString("t") == "done") break
            }
            activeId = 0
            return finalName
        } catch (e: Exception) {
            leave(id, e)
            throw e
        }
    }
}

/**
 * Where a file from the computer is written: the phone's Downloads. The file only shows up
 * there once all of it has arrived.
 */
private class Sink(val stream: OutputStream, private val finish: () -> String, private val remove: () -> Unit) {
    /** The name the file ended up with. */
    var name = ""

    fun keep() {
        stream.close()
        name = finish()
    }

    fun drop() {
        runCatching { stream.close() }
        runCatching { remove() }
    }

    companion object {
        fun open(context: Context, wanted: String): Sink {
            val name = wanted.replace('/', '_').ifBlank { "file" }
            if (Build.VERSION.SDK_INT >= 29) {
                // Android picks another name by itself when this one is taken.
                val resolver = context.contentResolver
                val values = ContentValues().apply {
                    put(MediaStore.MediaColumns.DISPLAY_NAME, name)
                    put(MediaStore.MediaColumns.IS_PENDING, 1)
                }
                val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values) ?: throw IOException()
                val stream = runCatching { resolver.openOutputStream(uri) }.getOrNull() ?: run {
                    resolver.delete(uri, null, null)
                    throw IOException()
                }
                return Sink(stream, {
                    resolver.update(uri, ContentValues().apply { put(MediaStore.MediaColumns.IS_PENDING, 0) }, null, null)
                    resolver.query(uri, arrayOf(MediaStore.MediaColumns.DISPLAY_NAME), null, null, null)?.use { c ->
                        if (c.moveToFirst()) c.getString(0) else null
                    } ?: name
                }, { resolver.delete(uri, null, null) })
            }
            // Android 9 only lets an app write to the shared Downloads folder with a permission.
            // Karst writes to its own Download folder instead and tells the Downloads app about it.
            val dir = context.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS) ?: throw IOException()
            val dot = name.lastIndexOf('.').takeIf { it > 0 } ?: name.length
            var file = File(dir, name)
            var n = 2
            while (file.exists()) file = File(dir, "${name.substring(0, dot)} (${n++})${name.substring(dot)}")
            val part = File(dir, file.name + ".karstpart")
            return Sink(part.outputStream(), {
                if (!part.renameTo(file)) throw IOException()
                runCatching {
                    val mime = MimeTypeMap.getSingleton().getMimeTypeFromExtension(file.extension.lowercase()) ?: "application/octet-stream"
                    @Suppress("DEPRECATION")
                    (context.getSystemService(Context.DOWNLOAD_SERVICE) as DownloadManager)
                        .addCompletedDownload(file.name, "Karst", true, mime, file.path, file.length(), false)
                }
                file.name
            }, { part.delete() })
        }
    }
}

// ── The strip above the toolbar ───────────────────────────────────────────────

/** Shows the file that is on its way, and afterwards for a moment how it went. */
@Composable
internal fun TransferStrip(transfers: Transfers) {
    val p = transfers.now
    val note = transfers.notice
    if (p != null) {
        Column(Modifier.fillMaxWidth().background(Bar)) {
            Row(Modifier.fillMaxWidth().padding(start = 16.dp), verticalAlignment = Alignment.CenterVertically) {
                Text(p.name, color = Color.White, fontSize = 14.sp, maxLines = 1, overflow = TextOverflow.MiddleEllipsis, modifier = Modifier.weight(1f))
                if (p.total > 1) Text("${p.index} of ${p.total}", color = StoneLight, fontSize = 14.sp, modifier = Modifier.padding(start = 12.dp))
                Text("${p.percent}%", color = Color.White, fontSize = 14.sp, modifier = Modifier.padding(start = 12.dp))
                IconButton(onClick = { transfers.stop() }, modifier = Modifier.size(40.dp)) { Icon(KarstIcons.Close, "Stop the transfer", tint = Color.White, modifier = Modifier.size(22.dp)) }
            }
            Box(Modifier.fillMaxWidth().height(2.dp).background(StoneLight.copy(alpha = 0.25f))) {
                Box(Modifier.fillMaxWidth(p.percent / 100f).height(2.dp).background(Accent))
            }
        }
    } else if (note != null) {
        LaunchedEffect(note) {
            delay(6000)
            transfers.notice = null
        }
        Text(
            note, color = Color.White, fontSize = 14.sp, lineHeight = 19.sp,
            modifier = Modifier.fillMaxWidth().background(Bar).clickable { transfers.notice = null }.padding(horizontal = 16.dp, vertical = 10.dp),
        )
    }
}

// ── The computer's files ──────────────────────────────────────────────────────

/** What the browser shows: one folder of the computer, or what a search found below it. */
private class Browser(private val transfers: Transfers, private val computer: String) {
    var path by mutableStateOf("")
    var title by mutableStateOf(computer)
    var up by mutableStateOf<String?>(null)
    var items by mutableStateOf(listOf<Entry>())
    var loading by mutableStateOf(true)
    var problem by mutableStateOf<String?>(null)
    var cut by mutableStateOf(false)
    /** The search text of what is shown or asked for. */
    var query by mutableStateOf("")
    /** True once the first answer is in, so the sheet does not call an unknown folder empty. */
    var ready by mutableStateOf(false)
    var found by mutableStateOf(false)
    /** Goes up with every new folder or search that is shown, so the list can start at its top again. */
    var shown by mutableIntStateOf(0)

    private var part = 0
    private val coming = ArrayList<Entry>()
    private var startInDownloads = false
    private var startOver = false

    fun open(folder: String) = ask(folder, "")

    fun search(text: String) = ask(path, text.trim())

    /** Opens the folder that was used last time. The first time that is Downloads when [sending], else the start page. */
    fun start(last: String, sending: Boolean) {
        startInDownloads = sending && last.isEmpty()
        startOver = last.isNotEmpty()
        open(last)
    }

    private fun ask(folder: String, text: String) {
        query = text
        loading = true
        problem = null
        transfers.list(folder, text) { on(it, text) }
    }

    private fun on(msg: JSONObject, text: String) {
        if (msg.optString("t") != "ls") {
            // A folder from last time may be gone by now. Then the start page is the place to be.
            if (startOver) {
                startOver = false
                return open("")
            }
            loading = false
            ready = true
            problem = when (msg.optString("code")) {
                "locked" -> LOCKED
                "nobody" -> NOBODY
                "denied" -> "You don't have access to this folder."
                "gone" -> "This folder is no longer there."
                "late" -> LATE
                else -> "The computer couldn't open this folder."
            }
            return
        }
        startOver = false
        val folder = msg.optString("p")
        if (msg.optInt("id") != part) {
            part = msg.optInt("id")
            coming.clear()
        }
        val list = msg.optJSONArray("items")
        for (i in 0 until (list?.length() ?: 0)) {
            val o = list!!.optJSONObject(i) ?: continue
            val name = o.optString("n")
            // Only the start page and a search say where each one is; a drive already ends in a backslash.
            val full = o.optString("p").ifEmpty { 
                // A Mac's folders are divided by a forward slash, a Windows PC's by a backslash.
                val sep = if (folder.startsWith("/")) "/" else "\\"
                if (folder.endsWith(sep)) folder + name else "$folder$sep$name"
            }
            coming += Entry(name, full, o.optBoolean("d"), o.optLong("s"), o.optLong("m"))
        }
        val more = msg.optBoolean("more")
        if (startInDownloads && !more) {
            startInDownloads = false
            coming.firstOrNull { it.dir && it.name.equals("Downloads", ignoreCase = true) }?.let { return open(it.path) }
        }
        if (startInDownloads) return
        if (coming.size == (list?.length() ?: 0)) shown++
        path = folder
        title = msg.optString("name").ifEmpty { computer }
        up = if (msg.has("up")) msg.optString("up") else null
        found = text.isNotEmpty()
        items = coming.toList()
        cut = msg.optBoolean("cut")
        loading = more
        ready = true
    }
}

private val Sorts = listOf("name" to "Name", "date" to "Date", "size" to "Size")

/** Folders always come first; among themselves they follow the name when the size is asked for. */
private fun sorted(items: List<Entry>, sort: String): List<Entry> {
    val down = sort.startsWith("-")
    val byName = compareBy<Entry, String>(String.CASE_INSENSITIVE_ORDER) { it.name }
    val order: Comparator<Entry> = when (sort.removePrefix("-")) {
        "date" -> compareBy<Entry> { it.time }.thenComparing(byName)
        "size" -> Comparator<Entry> { a, b -> if (a.dir && b.dir) (if (down) -1 else 1) * byName.compare(a, b) else a.size.compareTo(b.size) }.thenComparing(byName)
        else -> byName
    }
    return items.sortedWith(compareByDescending<Entry> { it.dir }.then(if (down) order.reversed() else order))
}

private fun size(bytes: Long): String = when {
    bytes < 1024 -> "$bytes bytes"
    bytes < 1024 * 1024 -> "%.0f KB".format(bytes / 1024.0)
    bytes < 1024L * 1024 * 1024 -> "%.1f MB".format(bytes / 1048576.0)
    else -> "%.2f GB".format(bytes / 1073741824.0)
}

/**
 * The computer's files in a tall sheet. Without [sending] the user picks the files to get; with
 * it, the folder that the files picked on the phone go to.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun FilesSheet(transfers: Transfers, store: Store, host: Host, sending: List<Uri>?, mac: Boolean, onClose: () -> Unit) {
    ModalBottomSheet(onDismissRequest = onClose, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
        val browser = remember { Browser(transfers, host.name) }
        var sort by remember { mutableStateOf(store.fileSort) }
        var sorting by remember { mutableStateOf(false) }
        var query by remember { mutableStateOf("") }
        var chosen by remember { mutableStateOf(mapOf<String, Entry>()) }
        val dates = remember { DateFormat.getDateTimeInstance(DateFormat.MEDIUM, DateFormat.SHORT) }
        val scroll = rememberLazyListState()
        LaunchedEffect(Unit) { browser.start(if (sending != null) store.sendFolder(host.id) else store.getFolder(host.id), sending != null) }
        LaunchedEffect(browser.shown, sort) { scroll.scrollToItem(0) }
        // The search waits until the typing pauses.
        LaunchedEffect(query) {
            if (query.trim() != browser.query) {
                delay(400)
                browser.search(query)
            }
        }
        val open = { folder: String -> query = ""; browser.open(folder) }
        // A Mac asks at its own screen before it lets Karst into some folders, and the folder
        // only opens once that is answered. Nothing else keeps a folder waiting this long.
        var asking by remember { mutableStateOf(false) }
        LaunchedEffect(browser.loading, browser.path, browser.query) {
            asking = false
            if (mac && browser.loading && browser.query.isEmpty()) {
                delay(4000)
                asking = true
            }
        }
        // The start page keeps the computer's own order: the usual places, then the drives.
        val home = browser.path.isEmpty() && !browser.found
        val list = remember(browser.items, sort, home) { if (home) browser.items else sorted(browser.items, sort) }

        Column(Modifier.fillMaxWidth().fillMaxHeight(0.92f).navigationBarsPadding().imePadding()) {
            if (sending != null) {
                Text(
                    if (sending.size == 1) "Please choose the folder for your file." else "Please choose the folder for your ${sending.size} files.",
                    fontSize = 15.sp, color = StoneLight, modifier = Modifier.padding(horizontal = 24.dp).padding(bottom = 4.dp),
                )
            }
            Row(Modifier.fillMaxWidth().padding(start = 12.dp, end = 12.dp), verticalAlignment = Alignment.CenterVertically) {
                val parent = browser.up
                if (parent != null) IconButton(onClick = { open(parent) }) { Icon(KarstIcons.ArrowUp, "Go up one folder") }
                Text(
                    browser.title, fontSize = 22.sp, fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f).padding(start = if (parent != null) 4.dp else 12.dp),
                )
                if (browser.loading) CircularProgressIndicator(Modifier.padding(end = 8.dp).size(22.dp), strokeWidth = 2.dp)
                IconButton(onClick = { sorting = !sorting }) { Icon(KarstIcons.Sort, "Sort the files", tint = if (sorting) Accent else Color.White) }
            }
            OutlinedTextField(
                query, { query = it }, singleLine = true,
                placeholder = { Text(if (browser.path.isEmpty()) "Search in your folders" else "Search in “${browser.title}”", maxLines = 1, overflow = TextOverflow.Ellipsis) },
                leadingIcon = { Icon(KarstIcons.Search, null) },
                trailingIcon = { if (query.isNotEmpty()) IconButton(onClick = { query = "" }) { Icon(KarstIcons.Close, "Clear the search") } },
                modifier = Modifier.fillMaxWidth().padding(horizontal = 24.dp, vertical = 6.dp),
            )
            if (sorting) {
                Row(Modifier.fillMaxWidth().padding(horizontal = 24.dp, vertical = 4.dp), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    Sorts.forEach { (key, label) ->
                        val active = sort.removePrefix("-") == key
                        val down = sort.startsWith("-")
                        Surface(
                            color = if (active) Accent else Color(0xFF34312A), contentColor = if (active) Color.Black else Color.White,
                            shape = RoundedCornerShape(50),
                            modifier = Modifier.clickable {
                                // The same one again turns it round. A new one starts the way people expect:
                                // names from A, and the newest or the largest on top.
                                sort = if (active) (if (down) key else "-$key") else if (key == "name") key else "-$key"
                                store.fileSort = sort
                            },
                        ) {
                            Row(Modifier.padding(horizontal = 16.dp, vertical = 9.dp), verticalAlignment = Alignment.CenterVertically) {
                                Text(label, fontSize = 15.sp)
                                if (active) {
                                    val way = when (key) {
                                        "name" -> if (down) "From Z to A" else "From A to Z"
                                        "date" -> if (down) "Newest first" else "Oldest first"
                                        else -> if (down) "Largest first" else "Smallest first"
                                    }
                                    Icon(if (down) KarstIcons.ArrowDown else KarstIcons.ArrowUp, way, modifier = Modifier.padding(start = 6.dp).size(18.dp))
                                }
                            }
                        }
                    }
                }
            }
            if (asking && browser.loading) {
                Row(Modifier.fillMaxWidth().padding(start = 24.dp, end = 12.dp, top = 4.dp, bottom = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                    Text("${host.name} may be asking for permission on its screen.", fontSize = 15.sp, lineHeight = 20.sp, modifier = Modifier.weight(1f))
                    TextButton(onClick = onClose) { Text("Show the screen") }
                }
            }
            browser.problem?.let { Text(it, color = MaterialTheme.colorScheme.error, fontSize = 15.sp, lineHeight = 20.sp, modifier = Modifier.padding(horizontal = 24.dp, vertical = 8.dp)) }
            LazyColumn(Modifier.weight(1f).fillMaxWidth(), state = scroll) {
                if (browser.ready && !browser.loading && browser.problem == null && list.isEmpty()) {
                    item { Text(if (browser.found) "Nothing was found." else "This folder is empty.", color = StoneLight, fontSize = 15.sp, modifier = Modifier.padding(horizontal = 24.dp, vertical = 12.dp)) }
                }
                items(list, key = { it.path }) { e ->
                    val picked = e.path in chosen
                    // When a folder is being chosen, the files are only there to show what is in it.
                    val usable = e.dir || sending == null
                    Row(
                        Modifier.fillMaxWidth().alpha(if (usable) 1f else 0.45f)
                            .background(if (picked) Accent.copy(alpha = 0.14f) else Color.Transparent)
                            .clickable(enabled = usable) { if (e.dir) open(e.path) else chosen = if (picked) chosen - e.path else chosen + (e.path to e) }
                            .padding(horizontal = 24.dp, vertical = 9.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        val drive = e.dir && e.path.length <= 3
                        Icon(if (drive) KarstIcons.Drive else if (e.dir) KarstIcons.Folder else KarstIcons.File, null, tint = if (e.dir) Accent else Color.White, modifier = Modifier.size(26.dp))
                        Column(Modifier.weight(1f).padding(start = 18.dp)) {
                            Text(e.name, fontSize = 16.sp, maxLines = 1, overflow = TextOverflow.MiddleEllipsis)
                            val about = buildList {
                                // What a search finds can be anywhere below, so each one says where it is.
                                if (browser.found) add("In " + e.path.substringBeforeLast(if (e.path.startsWith("/")) '/' else '\\').substringAfterLast(if (e.path.startsWith("/")) '/' else '\\').ifEmpty { e.path.take(2) })
                                if (e.time > 0) add(dates.format(Date(e.time * 1000)))
                                if (!e.dir) add(size(e.size))
                            }
                            if (about.isNotEmpty()) Text(about.joinToString("  ·  "), fontSize = 13.sp, color = StoneLight, maxLines = 1, overflow = TextOverflow.Ellipsis)
                        }
                        if (picked) Icon(KarstIcons.Check, "Chosen", tint = Accent, modifier = Modifier.size(22.dp))
                    }
                }
                if (browser.cut && !browser.loading) {
                    item {
                        Text(
                            if (browser.found) "Not everything is shown. Please search for something more specific." else "This folder has more than we can show here. Please use the search.",
                            color = StoneLight, fontSize = 14.sp, lineHeight = 19.sp, modifier = Modifier.padding(horizontal = 24.dp, vertical = 12.dp),
                        )
                    }
                }
            }
            if (sending != null) {
                Button(
                    enabled = browser.path.isNotEmpty() && browser.ready,
                    onClick = {
                        store.setSendFolder(host.id, browser.path)
                        transfers.put(sending, browser.path, browser.title)
                        onClose()
                    },
                    modifier = Modifier.fillMaxWidth().padding(horizontal = 24.dp, vertical = 12.dp),
                ) { Text("Send here") }
            } else {
                Button(
                    enabled = chosen.isNotEmpty(),
                    onClick = {
                        store.setGetFolder(host.id, browser.path)
                        transfers.get(chosen.values.toList())
                        onClose()
                    },
                    modifier = Modifier.fillMaxWidth().padding(horizontal = 24.dp, vertical = 12.dp),
                ) { Text(if (chosen.isEmpty()) "Choose a file first" else if (chosen.size == 1) "Get 1 file" else "Get ${chosen.size} files") }
            }
        }
    }
}
