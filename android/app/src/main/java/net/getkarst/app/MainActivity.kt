package net.getkarst.app

import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Context
import android.os.Bundle
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import android.net.Uri
import androidx.compose.foundation.layout.requiredSize
import androidx.compose.ui.res.painterResource
import androidx.compose.foundation.Image
import androidx.compose.runtime.LaunchedEffect
import com.journeyapps.barcodescanner.ScanContract
import com.journeyapps.barcodescanner.ScanOptions
import androidx.activity.SystemBarStyle
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.foundation.Canvas
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.isImeVisible
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ExtendedFloatingActionButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.fragment.app.FragmentActivity
import android.os.SystemClock
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.foundation.gestures.detectDragGesturesAfterLongPress
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.zIndex
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.foundation.border
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.layout.offset
import androidx.lifecycle.repeatOnLifecycle
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import kotlinx.coroutines.async
import kotlinx.coroutines.launch
import org.json.JSONObject

// The strip of keys above the keyboard, light like a keyboard in either look.
private val KeyRow = Color(0xFFE4E8EC)
private val Rock = Color(0xFFB85F38)

/** A computer is asked what it offers at most this often. */
private const val ASK_AGAIN_MS = 60_000L
private val servicesAsked = HashMap<String, Long>()
// Where the list of computers was scrolled to, for coming back to it from a session or a service.
private var listAt = 0
/** Which computers were at their relay when last asked. Kept for as long as the app runs, so the list shows it at once. */
private val presence = androidx.compose.runtime.mutableStateMapOf<String, Boolean>()
private const val PRESENCE_EVERY_MS = 60_000L
private val Online = Color(0xFF3FA66B)

private suspend fun askPresence(hosts: List<Host>) = kotlinx.coroutines.coroutineScope {
    hosts.map { host -> async { host.id to isOnline(host) } }.forEach {
        val (id, online) = it.await()
        if (online != null) presence[id] = online
    }
}

/** How long a session stays open while Karst is behind another app. */
private const val AWAY_LIMIT_MS = 5 * 60_000L

class MainActivity : FragmentActivity() {
    private lateinit var lock: Lock

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // The volume keys set the volume of the computer's sound, also while nothing plays.
        volumeControlStream = android.media.AudioManager.STREAM_MUSIC
        Theme.start(this)
        val store = Store(this)
        lock = Lock(this)
        // A fresh start of the app is locked. Coming back to it is decided in onStart.
        if (!LockState.begun) {
            LockState.begun = true
            LockState.locked = lock.on
        }
        secure()
        setContent {
            val systemDark = androidx.compose.foundation.isSystemInDarkTheme()
            androidx.compose.runtime.SideEffect { Theme.system = systemDark }
            val colors = (if (Theme.dark) darkColorScheme() else androidx.compose.material3.lightColorScheme()).copy(
                primary = Accent, onPrimary = OnAccent, background = Stone, onBackground = Ink, surface = Stone, onSurface = Ink,
                onSurfaceVariant = StoneLight, surfaceVariant = Line, outline = StoneLight, outlineVariant = Line,
                surfaceContainerLowest = Stone, surfaceContainerLow = Panel, surfaceContainer = Panel, surfaceContainerHigh = Panel, surfaceContainerHighest = Line,
                secondaryContainer = Line, onSecondaryContainer = Ink, error = Warn,
            )
            MaterialTheme(colorScheme = colors) {
                var hosts by remember { mutableStateOf(store.hosts()) }
                var open by remember { mutableStateOf<Host?>(null) }
                var page by remember { mutableStateOf<Pair<Host, Service>?>(null) }
                var shell by remember { mutableStateOf<Pair<Host, Service>?>(null) }
                var settings by remember { mutableStateOf(false) }
                val host = open
                val service = page
                val locked = LockState.locked
                // The clock and the icons at the top are light on dark, or dark on light. A
                // session and a page of a service have dark bars in either look.
                val darkBars = Theme.dark || host != null || service != null || shell != null
                LaunchedEffect(darkBars) {
                    val clear = android.graphics.Color.TRANSPARENT
                    val style = if (darkBars) SystemBarStyle.dark(clear) else SystemBarStyle.light(clear, clear)
                    enableEdgeToEdge(style, style)
                }
                // While Karst is locked only the lock is on screen. A session stays open behind
                // it, out of sight and out of reach, so it is there again after the PIN.
                if (host != null) {
                    SessionScreen(host, store, locked) { open = null }
                } else if (service != null) {
                    // A page of a service stays behind the lock too.
                    ServiceScreen(service.first, service.second, store, locked) { page = null }
                } else if (shell != null) {
                    // So does a terminal.
                    shell?.let { TerminalScreen(it.first, it.second, locked) { shell = null } }
                } else if (locked) {
                    // Nothing to keep.
                } else if (settings) {
                    SettingsScreen(store, lock, this, onLockChanged = { secure() }) { settings = false }
                } else {
                    Home(
                        hosts, store, lock, onOpen = { open = it }, onService = { h, s -> if (s.terminal) shell = h to s else if (s.web) page = h to s }, onSettings = { settings = true }, onLockChanged = { secure() },
                        onAdd = { store.add(it); hosts = store.hosts() }, onRemove = { Forwards.closeHost(this, it.id); store.remove(it); hosts = store.hosts() },
                        onReorder = { store.reorder(it.map { h -> h.id }); hosts = store.hosts() },
                    )
                }
                if (locked) {
                    LockScreen(
                        lock, this,
                        onUnlocked = { LockState.locked = false },
                        onStartOver = {
                            lock.startOver()
                            Forwards.closeAll(this)
                            hosts = store.hosts()
                            open = null
                            page = null
                            settings = false
                            LockState.locked = false
                            secure()
                        },
                    )
                }
            }
        }
    }

    override fun onStart() {
        super.onStart()
        val away = SystemClock.elapsedRealtime() - LockState.leftAt
        if (lock.on && LockState.leftAt != 0L && away > LockState.AWAY_MS) LockState.locked = true
        LockState.leftAt = 0
        LockState.starts++
    }

    override fun onStop() {
        super.onStop()
        if (!isChangingConfigurations) LockState.leftAt = SystemClock.elapsedRealtime()
    }

    /** With the lock on, Karst shows nothing in the list of recent apps. Screenshots stay possible. */
    private fun secure() {
        if (android.os.Build.VERSION.SDK_INT >= 33) setRecentsScreenshotEnabled(!lock.on)
    }
}

// ── The list of computers ─────────────────────────────────────────────────────

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun Home(
    hosts: List<Host>, store: Store, lock: Lock, onOpen: (Host) -> Unit, onService: (Host, Service) -> Unit, onSettings: () -> Unit, onLockChanged: () -> Unit,
    onAdd: (Host) -> Unit, onRemove: (Host) -> Unit, onReorder: (List<Host>) -> Unit,
) {
    val context = LocalContext.current
    // Holding a computer lifts it; dragging moves it up or down the list. While it is held the
    // list is shown in the order of the moment, and letting go keeps that order.
    var order by remember(hosts) { mutableStateOf(hosts) }
    var lifted by remember { mutableStateOf<String?>(null) }
    var liftedBy by remember { mutableStateOf(0f) }
    val heights = remember { mutableMapOf<String, Int>() }
    val haptic = androidx.compose.ui.platform.LocalHapticFeedback.current
    val gap = with(androidx.compose.ui.platform.LocalDensity.current) { 12.dp.toPx() }
    // What each computer offers on its network: as it last said, and asked again now.
    var services by remember { mutableStateOf(hosts.associate { it.id to store.services(it.id) }) }
    // The computers that have no screen to open: they only offer services.
    var blind by remember { mutableStateOf(hosts.filter { !it.screen }.map { it.id }.toSet()) }
    LaunchedEffect(hosts) {
        services = hosts.associate { it.id to store.services(it.id) }
        blind = hosts.filter { !it.screen }.map { it.id }.toSet()
        for (host in hosts) {
            val now = SystemClock.elapsedRealtime()
            if (now - (servicesAsked[host.id] ?: -ASK_AGAIN_MS) < ASK_AGAIN_MS) continue
            servicesAsked[host.id] = now
            fetchServices(context, host)?.let {
                services = services + (host.id to it)
                blind = store.hosts().filter { h -> !h.screen }.map { h -> h.id }.toSet()
            }
        }
    }
    // Which computers are online, asked again every minute while this list is on screen.
    val lifecycle = androidx.compose.ui.platform.LocalLifecycleOwner.current
    LaunchedEffect(hosts, lifecycle) {
        lifecycle.lifecycle.repeatOnLifecycle(androidx.lifecycle.Lifecycle.State.RESUMED) {
            while (true) {
                askPresence(hosts)
                kotlinx.coroutines.delay(PRESENCE_EVERY_MS)
            }
        }
    }
    // Pulling the list down asks every computer again, all at once.
    val scope = rememberCoroutineScope()
    var refreshing by remember { mutableStateOf(false) }
    val refresh: () -> Unit = {
        if (!refreshing) {
            refreshing = true
            scope.launch {
                launch { askPresence(hosts) }
                val asked = hosts.map { host ->
                    servicesAsked[host.id] = SystemClock.elapsedRealtime()
                    async(start = kotlinx.coroutines.CoroutineStart.DEFAULT) { host.id to fetchServices(context, host) }
                }
                for (answer in asked) {
                    val (id, list) = answer.await()
                    if (list != null) services = services + (id to list)
                }
                blind = store.hosts().filter { h -> !h.screen }.map { h -> h.id }.toSet()
                refreshing = false
            }
        }
    }
    // Signing in to a hosted relay's account makes the computers reachable: ask them again.
    var accountSeen by remember { mutableStateOf(Account.email) }
    LaunchedEffect(Account.email) {
        if (Account.email.isNotEmpty() && accountSeen.isEmpty()) refresh()
        accountSeen = Account.email
    }
    // The lock is offered once, the first time Karst is opened.
    var offer by remember { mutableStateOf(!lock.offered && !lock.on) }
    var choosingPin by remember { mutableStateOf(false) }
    // Kept when Android puts the app away, as it may while the browser is open for signing in:
    // the sheet and its code are still there on the way back.
    var adding by rememberSaveable { mutableStateOf(false) }
    var scanned by rememberSaveable { mutableStateOf("") }
    var removing by remember { mutableStateOf<Host?>(null) }
    // The SSH or TCP service whose port on this phone is shown.
    var forwarding by remember { mutableStateOf<Pair<Host, Service>?>(null) }
    // The computers whose rows are shown. The others show their name only.
    var expanded by remember { mutableStateOf(store.expanded()) }
    // Read here so that the list follows the ports that open and close.
    val ports = Forwards.tick
    // Adding a computer starts with the camera. Going back from it leaves the sheet, where
    // the code can be typed or pasted instead.
    val scanner = rememberLauncherForActivityResult(ScanContract()) { result ->
        scanned = result.contents?.trim()?.removePrefix("karst:") ?: ""
        adding = true
    }
    Box(Modifier.fillMaxSize().background(Stone).safeDrawingPadding()) {
      androidx.compose.material3.pulltorefresh.PullToRefreshBox(isRefreshing = refreshing, onRefresh = refresh, modifier = Modifier.fillMaxSize()) {
        // The space at the bottom keeps the last computer clear of the button.
        val scroll = rememberScrollState(listAt)
        DisposableEffect(Unit) { onDispose { listAt = scroll.value } }
        Column(Modifier.fillMaxSize().verticalScroll(scroll).padding(start = 20.dp, end = 20.dp, bottom = 96.dp)) {
            Row(Modifier.fillMaxWidth().padding(top = 24.dp, bottom = 20.dp), verticalAlignment = Alignment.CenterVertically) {
                // The mark of the app icon. Its file has room around the mark for the launcher's
                // shapes, so it is drawn larger than its box, which shows the mark alone.
                Logo(Modifier.padding(end = 10.dp).size(width = 38.dp, height = 30.dp))
                Text("Karst", color = Ink, fontSize = 30.sp, fontWeight = FontWeight.SemiBold, modifier = Modifier.weight(1f))
                // From left to right: settings, the account of a hosted relay, light or dark. The same order as on the web.
                IconButton(onClick = onSettings) { Icon(KarstIcons.Settings, "Settings", tint = Ink, modifier = Modifier.size(28.dp)) }
                if (Account.site.isNotEmpty()) {
                    IconButton(onClick = { if (Account.email.isEmpty()) Account.signIn(context) else Account.open(context) }) { Icon(KarstIcons.Account, "Account", tint = Ink, modifier = Modifier.size(28.dp)) }
                }
                IconButton(onClick = { Theme.switch(context) }) { Icon(if (Theme.dark) KarstIcons.Sun else KarstIcons.Moon, if (Theme.dark) "Light mode" else "Dark mode", tint = Ink, modifier = Modifier.size(26.dp)) }
            }
            // A hosted relay that this phone has no account or no subscription for.
            val accountProblem = Account.problem
            if (Account.site.isNotEmpty() && accountProblem.isNotEmpty()) {
                val signedOut = accountProblem == "signed-out"
                Surface(color = Panel, shape = RoundedCornerShape(14.dp), modifier = Modifier.fillMaxWidth().padding(bottom = 12.dp)) {
                    Row(Modifier.fillMaxWidth().clickable { if (signedOut) Account.signIn(context) else Account.open(context) }.padding(horizontal = 18.dp, vertical = 14.dp), verticalAlignment = Alignment.CenterVertically) {
                        Column(Modifier.weight(1f)) {
                            Text(if (signedOut) "Sign-in required" else "No subscription", color = Ink, fontSize = 17.sp)
                            Text(Account.site.substringAfter("://"), color = StoneLight, fontSize = 14.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
                        }
                        Text(if (signedOut) "Sign in" else "Account", color = Accent, fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
                    }
                }
            }
            if (hosts.isEmpty()) {
                Text(
                    "You haven't added a computer yet. Tap “Add a computer” and scan the code that Karst shows on your computer. If another device of yours already has your computers, scan the code from “Add another device” in its settings.",
                    color = StoneLight, fontSize = 16.sp, lineHeight = 22.sp,
                )
            }
            order.forEach { host -> key(host.id) {
                val held = lifted == host.id
                Surface(
                    color = Panel, shape = RoundedCornerShape(14.dp), shadowElevation = if (held) 10.dp else 0.dp,
                    modifier = Modifier.fillMaxWidth().padding(bottom = 12.dp)
                        .zIndex(if (held) 1f else 0f)
                        .offset { IntOffset(0, if (held) liftedBy.toInt() else 0) }
                        .onSizeChanged { heights[host.id] = it.height }
                        .pointerInput(host.id) {
                            detectDragGesturesAfterLongPress(
                                onDragStart = { lifted = host.id; liftedBy = 0f; haptic.performHapticFeedback(androidx.compose.ui.hapticfeedback.HapticFeedbackType.LongPress) },
                                onDragEnd = { lifted = null; liftedBy = 0f; if (order != hosts) onReorder(order) },
                                onDragCancel = { lifted = null; liftedBy = 0f; if (order != hosts) onReorder(order) },
                            ) { change, drag ->
                                change.consume()
                                liftedBy += drag.y
                                // Past the middle of a neighbour, the two change places.
                                while (true) {
                                    val at = order.indexOfFirst { it.id == host.id }
                                    val to = if (liftedBy > 0) at + 1 else at - 1
                                    val step = (order.getOrNull(to)?.let { heights[it.id] } ?: break) + gap
                                    if (kotlin.math.abs(liftedBy) < step / 2) break
                                    order = order.toMutableList().apply { add(to, removeAt(at)) }
                                    liftedBy -= if (to > at) step else -step
                                }
                            }
                        },
                ) {
                    Column {
                        val screen = host.id !in blind
                        val shown = host.id in expanded
                        Row(Modifier.fillMaxWidth().clickable {
                            // Letting go after holding is not a tap.
                            if (lifted != null) return@clickable
                            expanded = if (shown) expanded - host.id else expanded + host.id
                            store.setExpanded(expanded)
                        }.padding(start = 18.dp, top = 6.dp, bottom = 6.dp, end = 6.dp), verticalAlignment = Alignment.CenterVertically) {
                            // A green dot: at its relay now. A grey ring: not. Nothing: not known yet.
                            val online = presence[host.id]
                            Box {
                                Icon(if (screen) KarstIcons.Computer else KarstIcons.Gateway, when (online) { true -> "Online"; false -> "Offline"; else -> null }, tint = if (online == false) StoneLight else Accent, modifier = Modifier.size(28.dp))
                                if (online != null) {
                                    Box(
                                        Modifier.align(Alignment.BottomEnd).offset(x = 4.dp, y = 3.dp).size(12.dp).background(Panel, CircleShape).padding(1.5.dp)
                                            .then(if (online) Modifier.background(Online, CircleShape) else Modifier.border(1.5.dp, StoneLight, CircleShape)),
                                    )
                                }
                            }
                            Text(host.name, color = Ink, fontSize = 18.sp, modifier = Modifier.padding(start = 16.dp).weight(1f))
                            Icon(if (shown) KarstIcons.ChevronDown else KarstIcons.ChevronRight, if (shown) "Collapse" else "Expand", tint = StoneLight, modifier = Modifier.size(22.dp))
                            IconButton(onClick = { removing = host }) { Icon(KarstIcons.Remove, "Remove ${host.name}", tint = StoneLight) }
                        }
                        val offered = if (shown) services[host.id].orEmpty() else emptyList()
                        // Its screen comes first, a row like any other.
                        if (shown && screen) {
                            Box(Modifier.fillMaxWidth().height(1.dp).background(Line))
                            Row(Modifier.fillMaxWidth().clickable { onOpen(host) }.padding(start = 21.dp, top = 14.dp, bottom = 14.dp, end = 18.dp), verticalAlignment = Alignment.CenterVertically) {
                                Icon(KarstIcons.Computer, null, tint = StoneLight, modifier = Modifier.size(22.dp))
                                Text("Screen", color = Ink, fontSize = 16.sp, maxLines = 1, modifier = Modifier.padding(start = 19.dp).weight(1f))
                            }
                        }
                        if (shown && !screen && offered.isEmpty()) {
                            Box(Modifier.fillMaxWidth().height(1.dp).background(Line))
                            Text("No services.", color = StoneLight, fontSize = 15.sp, modifier = Modifier.padding(start = 21.dp, top = 14.dp, bottom = 14.dp))
                        }
                        // What this computer offers on its network, each opened with a tap.
                        offered.forEach { service ->
                            Box(Modifier.fillMaxWidth().height(1.dp).background(Line))
                            val port = if (service.web || service.terminal || ports < 0) null else Forwards.find(host.id, service.id)?.port
                            Row(Modifier.fillMaxWidth().clickable { if (service.web || service.terminal) onService(host, service) else forwarding = host to service }.padding(start = 21.dp, top = 14.dp, bottom = 14.dp, end = 18.dp), verticalAlignment = Alignment.CenterVertically) {
                                Icon(if (service.web) KarstIcons.Web else if (service.terminal) KarstIcons.Prompt else KarstIcons.Terminal, null, tint = if (port != null) Accent else StoneLight, modifier = Modifier.size(22.dp))
                                Text(service.name, color = Ink, fontSize = 16.sp, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.padding(start = 19.dp).weight(1f))
                                // An open port says where it is.
                                if (port != null) Text("127.0.0.1:$port", color = StoneLight, fontSize = 13.sp, maxLines = 1)
                            }
                        }
                    }
                }
            } }
        }
      }
        ExtendedFloatingActionButton(
            onClick = {
                scanner.launch(
                    ScanOptions()
                        .setDesiredBarcodeFormats(ScanOptions.QR_CODE)
                        .setPrompt("Scan the code on your computer.")
                        .setBeepEnabled(false)
                        .setOrientationLocked(false),
                )
            },
            icon = { Icon(KarstIcons.Add, null) },
            text = { Text("Add a computer") },
            containerColor = Accent, contentColor = OnAccent,
            modifier = Modifier.align(Alignment.BottomEnd).padding(20.dp),
        )
    }
    forwarding?.let { (host, service) ->
        ModalBottomSheet(onDismissRequest = { forwarding = null }, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
            ForwardSheet(host, service) { forwarding = null }
        }
    }
    if (adding) {
        ModalBottomSheet(onDismissRequest = { adding = false }) {
            AddSheet(scanned) { adding = false; it.forEach(onAdd) }
        }
    }
    if (offer) {
        val close = { offer = false; choosingPin = false; lock.offered = true }
        ModalBottomSheet(onDismissRequest = close, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
            if (choosingPin) PinSheet(lock, PinJob.SET) { close(); onLockChanged() }
            else LockOffer(onYes = { choosingPin = true }, onNo = close)
        }
    }
    removing?.let { host ->
        AlertDialog(
            onDismissRequest = { removing = null },
            title = { Text("Remove ${host.name}?") },
            text = { Text("You'll need a new pairing code to add it again.") },
            confirmButton = { TextButton(onClick = { onRemove(host); removing = null }) { Text("Remove") } },
            dismissButton = { TextButton(onClick = { removing = null }) { Text("Cancel") } },
        )
    }
}

/** The port on this phone for an SSH or TCP service: where it is, and how to use and close it. */
@Composable
private fun ForwardSheet(host: Host, service: Service, onClose: () -> Unit) {
    val context = LocalContext.current
    // The tap that opened this sheet is what opens the port.
    val forward = remember { Forwards.open(context, host, service) }
    val tick = Forwards.tick
    var note by remember { mutableStateOf<String?>(null) }
    Column(Modifier.fillMaxWidth().padding(start = 24.dp, end = 24.dp, bottom = 28.dp)) {
        Text(service.name, color = Ink, fontSize = 20.sp, fontWeight = FontWeight.SemiBold)
        Text(host.name, color = StoneLight, fontSize = 14.sp, modifier = Modifier.padding(top = 2.dp, bottom = 18.dp))
        if (forward == null) {
            Text("No local port available.", color = Warn, fontSize = 15.sp)
            return@Column
        }
        val address = "127.0.0.1:${forward.port}"
        Text("Local port", color = StoneLight, fontSize = 13.sp)
        Text(address, color = Ink, fontSize = 22.sp, fontFamily = androidx.compose.ui.text.font.FontFamily.Monospace, modifier = Modifier.padding(top = 2.dp))
        val failed = tick >= 0 && forward.phase == TunnelKeeper.Phase.FAILED
        Text(
            when {
                failed -> forward.problem ?: Tunnel.LOST
                forward.phase == TunnelKeeper.Phase.CONNECTED -> "Connected. Stays active in background until stopped."
                else -> "Connecting…"
            },
            color = if (failed) Warn else StoneLight, fontSize = 14.sp, lineHeight = 19.sp, modifier = Modifier.padding(top = 10.dp),
        )
        note?.let { Text(it, color = StoneLight, fontSize = 14.sp, modifier = Modifier.padding(top = 6.dp)) }
        Row(Modifier.fillMaxWidth().padding(top = 20.dp), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            if (service.ssh) {
                Button(onClick = {
                    val user = service.user?.let { "$it@" } ?: ""
                    val view = android.content.Intent(android.content.Intent.ACTION_VIEW, android.net.Uri.parse("ssh://$user$address")).addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK)
                    note = if (runCatching { context.startActivity(view) }.isSuccess) null else "No SSH client installed."
                }) { Text("Open SSH client") }
            }
            OutlinedButton(onClick = {
                val clipboard = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                clipboard.setPrimaryClip(android.content.ClipData.newPlainText("Karst", address))
                note = "Copied."
            }) { Text("Copy") }
            if (failed) OutlinedButton(onClick = { forward.retry() }) { Text("Retry") }
            Spacer(Modifier.weight(1f))
            TextButton(onClick = { Forwards.close(context, forward); onClose() }) { Text("Stop") }
        }
    }
}

@Composable
private fun AddSheet(scanned: String, onPaired: (List<Host>) -> Unit) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var code by rememberSaveable { mutableStateOf(scanned) }
    var error by rememberSaveable { mutableStateOf<String?>(null) }
    // A scanned code is tried once, not again when the sheet comes back.
    var tried by rememberSaveable { mutableStateOf(false) }
    var busy by remember { mutableStateOf(false) }
    // A browser that asks for this phone's computers, by the name it gave, until the answer.
    var asking by remember { mutableStateOf<String?>(null) }
    fun attempt(work: suspend () -> Unit) {
        busy = true
        scope.launch {
            try {
                work()
            } catch (e: KarstException) {
                error = e.message
            } catch (e: Exception) {
                error = "Something went wrong. Please try again."
            }
            busy = false
        }
    }
    fun go() = attempt {
        when {
            // A browser's code: it wants the computers this phone has. That is asked first.
            Share.parseAsk(code) != null ->
                if (Store(context).hosts().isEmpty()) error = "No computers to share." else asking = askingBrowser(code)
            // The code is a computer's, or one from another device that already has the computers.
            else -> onPaired(if (Share.parse(code) != null) joinShare(context, code) else listOf(pair(code)))
        }
    }
    asking?.let { name ->
        val count = Store(context).hosts().size
        AlertDialog(
            onDismissRequest = { asking = null },
            title = { Text("Grant access?") },
            text = { Text("$name will get access to ${if (count == 1) "1 computer" else "$count computers"}.") },
            confirmButton = { TextButton(onClick = { asking = null; attempt {
                grantBrowser(context, code, name)
                // Done: the sheet goes, and a short notice says who was added.
                android.widget.Toast.makeText(context, "$name added.", android.widget.Toast.LENGTH_SHORT).show()
                onPaired(emptyList())
            } }) { Text("Grant") } },
            dismissButton = { TextButton(onClick = { asking = null }) { Text("Cancel") } },
        )
    }
    // A scanned code needs no further tap.
    LaunchedEffect(Unit) { if (scanned.isNotBlank() && !tried) { tried = true; go() } }
    Column(Modifier.fillMaxWidth().padding(horizontal = 24.dp).padding(bottom = 28.dp)) {
        Text("Add a computer", fontSize = 22.sp, fontWeight = FontWeight.SemiBold)
        Text(
            "On your computer, click the Karst icon next to the clock and choose “Pair a new phone”. You can also paste the code here.",
            fontSize = 15.sp, lineHeight = 21.sp, modifier = Modifier.padding(top = 8.dp, bottom = 16.dp),
        )
        OutlinedTextField(code, { code = it; error = null }, label = { Text("Pairing code") }, minLines = 2, maxLines = 4, modifier = Modifier.fillMaxWidth())
        // A relay that wants an account said no: the way to the account is right here, and the
        // code stays in its field for the next try.
        val account = if (error != null && Account.site.isNotEmpty()) Account.problem else ""
        // Signed in meanwhile: the old refusal no longer stands.
        LaunchedEffect(Account.email) { if (Account.email.isNotEmpty() && error == Account.text("signed-out")) error = null }
        error?.let { Text(it, color = MaterialTheme.colorScheme.error, fontSize = 14.sp, modifier = Modifier.padding(top = 8.dp)) }
        if (account == "signed-out" || account == "no-subscription") {
            Button(onClick = { if (account == "signed-out") Account.signIn(context) else Account.open(context) }, modifier = Modifier.padding(top = 12.dp)) {
                Text(if (account == "signed-out") "Sign in" else "Account")
            }
        }
        Row(Modifier.fillMaxWidth().padding(top = 16.dp), horizontalArrangement = Arrangement.spacedBy(12.dp), verticalAlignment = Alignment.CenterVertically) {
            OutlinedButton(onClick = {
                val clip = (context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager).primaryClip
                clip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.coerceToText(context)?.let { code = it.toString().trim().removePrefix("karst:"); error = null }
            }) { Text("Paste") }
            Button(enabled = !busy && code.isNotBlank(), onClick = { go() }) { Text("Pair") }
            if (busy) CircularProgressIndicator(Modifier.size(24.dp), strokeWidth = 2.dp)
        }
    }
}

// ── A session ─────────────────────────────────────────────────────────────────

@OptIn(ExperimentalLayoutApi::class, ExperimentalMaterial3Api::class)
@Composable
private fun SessionScreen(host: Host, store: Store, locked: Boolean, onExit: () -> Unit) {
    val context = LocalContext.current
    val view = remember { RemoteView(context) }
    var attempt by remember { mutableIntStateOf(0) }
    var connected by remember { mutableStateOf(false) }
    var problem by remember { mutableStateOf<String?>(null) }
    // After a lost connection the app tries again by itself for a while: the computer may
    // only be restarting Karst.
    var retries by remember { mutableIntStateOf(0) }
    var firstTries by remember { mutableIntStateOf(0) }
    val live = remember { arrayOfNulls<Session>(1) }
    val timedOut = remember { booleanArrayOf(false) }
    var latched by remember { mutableStateOf(setOf<Int>()) }
    var panel by remember { mutableStateOf(false) }
    var bar by remember { mutableStateOf(true) }
    var touch by remember { mutableStateOf(store.touchMode) }
    var hasDisplay by remember { mutableStateOf(true) }
    var actions by remember { mutableStateOf(false) }
    var restarting by remember { mutableStateOf(false) }
    var settings by remember { mutableStateOf(false) }
    var quality by remember { mutableStateOf(store.quality) }
    var hideWallpaper by remember { mutableStateOf(store.hideWallpaper) }
    var screen by remember { mutableStateOf(0 to 0) }
    var modes by remember { mutableStateOf(listOf<Pair<Int, Int>>()) }
    var sending by remember { mutableStateOf<JSONObject?>(null) }
    var choosingResolution by remember { mutableStateOf(false) }
    // The computer's screens from left to right: its number for each, a name and a size.
    var screens by remember { mutableStateOf(listOf<Triple<Int, String, String>>()) }
    var shownScreen by remember { mutableIntStateOf(0) }
    var choosingScreen by remember { mutableStateOf(false) }
    var pointer by remember { mutableStateOf(Offset.Zero) }
    var pointerKind by remember { mutableIntStateOf(3) }
    // What this computer offers, in its own words. An older Karst on the computer names nothing.
    var can by remember { mutableStateOf(setOf<String>()) }
    // What the computer says is really on now, which is not always what was last tapped.
    var blocked by remember { mutableStateOf(false) }
    var dark by remember { mutableStateOf(false) }
    var shareClipboard by remember { mutableStateOf(store.shareClipboard) }
    var sound by remember { mutableStateOf(store.sound) }
    // The files belong to one connection, like the session itself.
    var transfers by remember { mutableStateOf<Transfers?>(null) }
    var gettingFiles by remember { mutableStateOf(false) }
    // Window mode: one window of the computer, shaped like this phone's screen.
    var oneWindow by remember { mutableStateOf<String?>(null) }
    var pickingWindow by remember { mutableStateOf(false) }
    var waking by remember { mutableStateOf(false) }
    // What a Mac has not been allowed yet: to show its screen, to use its mouse and keyboard.
    var missing by remember { mutableStateOf(false to false) }
    // A Mac has other keys for the same things.
    var os by remember { mutableStateOf("") }
    var windows by remember { mutableStateOf<List<Triple<String, String, String>>?>(null) }
    var sendingFiles by remember { mutableStateOf<List<Uri>?>(null) }
    // The phone's files are chosen with Android's own picker, which needs no permission. Should
    // the session be lost while the picker is in front, what was picked is kept until it is back.
    val picker = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { if (it.isNotEmpty()) sendingFiles = it }
    val clipboard = remember { context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager }
    val clipMemo = remember { ClipMemo() }
    val ime = WindowInsets.isImeVisible
    // Behind the lock nothing may reach the computer, not even from a keyboard that is plugged in.
    val lockedNow by rememberUpdatedState(locked)
    LaunchedEffect(locked) {
        // Without the focus the picture gets no keys, and so it cannot call up the keyboard.
        view.isFocusable = !locked
        view.isFocusableInTouchMode = !locked
        if (locked) {
            panel = false
            view.clearFocus()
            view.hideKeyboard()
        }
    }
    // Android only lets the app in front read the clipboard, so that is the only time it is read.
    val sharing = connected && !locked && shareClipboard && "clip" in can && LocalWindowInfo.current.isWindowFocused
    val sharingNow by rememberUpdatedState(sharing)
    LaunchedEffect(sharing) { if (sharing) offerClipboard(clipboard, clipMemo, view.send) }
    DisposableEffect(Unit) {
        val changed = ClipboardManager.OnPrimaryClipChangedListener { if (sharingNow) offerClipboard(clipboard, clipMemo, view.send) }
        clipboard.addPrimaryClipChangedListener(changed)
        onDispose { clipboard.removePrimaryClipChangedListener(changed) }
    }

    DisposableEffect(Unit) {
        view.onModifiers = { latched = it }
        view.onDisplay = { hasDisplay = it }
        view.onPointer = { x, y, k -> pointer = Offset(x, y); pointerKind = k }
        view.touchMode = touch
        onDispose { view.release() }
    }
    DisposableEffect(attempt) {
        var leaving = false
        var takenOver = false
        connected = false
        problem = null
        screen = 0 to 0
        can = emptySet()
        blocked = false
        dark = false
        clipMemo.last = null
        clipMemo.stamp = 0
        gettingFiles = false
        oneWindow = null
        pickingWindow = false
        waking = false
        val files = Transfers(context)
        transfers = files
        val session = Session(
            context, host, view,
            onState = { state, reason ->
                if (state == Session.State.CONNECTED) {
                    connected = true
                    waking = false
                    retries = 0
                    firstTries = 0
                }
                if (state == Session.State.ENDED) files.close()
                if (state == Session.State.ENDED && !leaving) {
                    connected = false
                    gettingFiles = false
                    if (timedOut[0]) {
                        timedOut[0] = false
                        retries = 0
                        problem = "The session was closed after 5 minutes in the background."
                    } else if (takenOver) {
                        retries = 0
                        problem = "Another phone has connected to ${host.name}."
                    } else if (waking && reason?.startsWith("We couldn't connect") == true && retries < 3) {
                        // A computer that has only just woken up may need a second try.
                        retries++
                        view.postDelayed({ if (!leaving) attempt++ }, 3000)
                    } else if (reason?.startsWith("We couldn't connect") == true && retries == 0 && firstTries < 2) {
                        // Now and then the first try finds no way through and the second one does.
                        firstTries++
                        view.postDelayed({ if (!leaving) attempt++ }, 1000)
                    } else if ((reason == Session.LOST || retries > 0) && retries < 10 && reason?.endsWith(Session.UNPAIRED) != true) {
                        // A computer that took this phone off its list is not asked again.
                        retries++
                        view.postDelayed({ if (!leaving) attempt++ }, 3000)
                    } else {
                        retries = 0
                        firstTries = 0
                        problem = reason ?: "The session has ended."
                    }
                }
            },
            onWaking = { waking = true },
            onMessage = {
                view.onHostMessage(it)
                when (it.optString("t")) {
                    "end" -> takenOver = it.optString("why") == "replaced"
                    "scr" -> {
                        os = it.optString("os")
                        missing = it.optBoolean("noscreen") to it.optBoolean("nokeys")
                        val offered = it.optJSONArray("can")
                        can = if (offered == null) emptySet() else (0 until offered.length()).map { i -> offered.optString(i) }.toSet()
                        // The computer's first word in a session: now it can be told what is wanted.
                        if (screen.first == 0) {
                            if (quality != "auto") view.setting { put("q", quality) }
                            if (hideWallpaper) view.setting { put("wall", true) }
                            if ("clip" in can) view.setting { put("clip", shareClipboard) }
                            if ("sound" in can) view.setting { put("sound", sound) }
                        }
                        screen = it.optInt("w") to it.optInt("h")
                        val list = it.optJSONArray("modes")
                        if (list != null) modes = (0 until list.length()).map { i -> list.getJSONArray(i).let { m -> m.getInt(0) to m.getInt(1) } }
                        val all = it.optJSONArray("screens")
                        // Monitors are numbered from left to right; a virtual screen has no number.
                        var monitors = 0
                        screens = if (all == null) emptyList() else (0 until all.length()).map { i ->
                            val one = all.getJSONObject(i)
                            val name = if (one.optBoolean("virt")) "Virtual screen" else "Screen ${++monitors}"
                            val size = "${one.optInt("w")} x ${one.optInt("h")}"
                            Triple(one.optInt("id"), name, if (one.optBoolean("main")) "$size, main screen" else size)
                        }
                        shownScreen = it.optInt("screen")
                    }
                    "st" -> sending = it
                    "wins" -> {
                        val list = it.optJSONArray("list")
                        windows = if (list == null) emptyList() else (0 until list.length()).map { i ->
                            list.getJSONObject(i).let { w -> Triple(w.optString("id"), w.optString("n"), w.optString("app")) }
                        }
                    }
                    "win" -> oneWindow = it.optString("id").takeIf { id -> id != "0" && id.isNotEmpty() }
                    "on" -> {
                        blocked = it.optBoolean("block")
                        dark = it.optBoolean("dark")
                    }
                    "clip" -> if (shareClipboard && "clip" in can) {
                        val text = it.optString("s")
                        if (text.isNotEmpty() && text.length <= CLIP_MAX) {
                            // Remembered first, so that it is not sent straight back.
                            clipMemo.last = text
                            runCatching { clipboard.setPrimaryClip(ClipData.newPlainText("Karst", text)) }
                        }
                    }
                }
            },
            onFile = files::incoming,
        )
        files.session = session
        live[0] = session
        view.send = { if (!lockedNow) session.send(it) }
        session.start()
        onDispose {
            leaving = true
            view.send = {}
            files.close()
            session.close()
        }
    }
    // The session stays open behind other apps for as long as this screen has one. Android
    // shows the notification only with the person's leave, which is asked for once; without
    // it the session is kept open all the same.
    val mayNotify = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {}
    val exit by rememberUpdatedState(onExit)
    LaunchedEffect(problem == null) { if (problem == null) KeepAlive.start(context, host.name) else KeepAlive.stop(context) }
    val onItsWay = transfers?.now
    LaunchedEffect(onItsWay) {
        if (onItsWay == null) KeepAlive.progress(null) else KeepAlive.progress(onItsWay.name, onItsWay.index, onItsWay.total, onItsWay.percent)
    }
    LaunchedEffect(connected) {
        if (connected && android.os.Build.VERSION.SDK_INT >= 33 && !store.askedToNotify) {
            store.askedToNotify = true
            mayNotify.launch(android.Manifest.permission.POST_NOTIFICATIONS)
        }
    }
    // Behind another app the session is kept for five minutes, long enough to look something
    // up or to pick a file. A file that is still on its way is allowed to finish first.
    DisposableEffect(Unit) {
        val owner = context as? androidx.lifecycle.LifecycleOwner
        val timeUp = object : Runnable {
            override fun run() {
                if (transfers?.now != null) {
                    view.postDelayed(this, 15_000)
                } else {
                    timedOut[0] = true
                    live[0]?.close()
                }
            }
        }
        val watcher = androidx.lifecycle.LifecycleEventObserver { _, event ->
            if (event == androidx.lifecycle.Lifecycle.Event.ON_STOP) view.postDelayed(timeUp, AWAY_LIMIT_MS)
            if (event == androidx.lifecycle.Lifecycle.Event.ON_START) view.removeCallbacks(timeUp)
        }
        owner?.lifecycle?.addObserver(watcher)
        onDispose {
            owner?.lifecycle?.removeObserver(watcher)
            view.removeCallbacks(timeUp)
        }
    }
    DisposableEffect(Unit) {
        KeepAlive.onDisconnect = { exit() }
        onDispose {
            KeepAlive.onDisconnect = null
            KeepAlive.stop(context)
        }
    }
    // Turning the phone gives the window the new proportions, once the screen has settled.
    val sideways = LocalConfiguration.current.orientation == android.content.res.Configuration.ORIENTATION_LANDSCAPE
    LaunchedEffect(sideways) {
        val id = oneWindow ?: return@LaunchedEffect
        kotlinx.coroutines.delay(500)
        view.send(JSONObject().put("t", "win").put("id", id).put("w", view.width).put("h", view.height))
    }
    BackHandler(enabled = !locked) { if (panel) panel = false else onExit() }

    Box(Modifier.fillMaxSize().background(Color.Black)) {
        Column(Modifier.fillMaxSize().safeDrawingPadding()) {
            Box(Modifier.weight(1f).fillMaxWidth()) {
                AndroidView({ view }, Modifier.fillMaxSize())
                // The pointer is drawn here and not in the video, so it follows the finger at once.
                if (connected) Canvas(Modifier.fillMaxSize().clipToBounds()) { drawPointer(pointer, pointerKind) }
                if (!connected) {
                    Column(
                        Modifier.fillMaxSize().background(Color.Black).padding(32.dp),
                        verticalArrangement = Arrangement.Center, horizontalAlignment = Alignment.CenterHorizontally,
                    ) {
                        val p = problem
                        if (p == null) {
                            CircularProgressIndicator(color = Accent)
                            Text(if (waking) "Waking ${host.name}…" else if (retries > 0) "The connection was lost, trying again…" else "Connecting to ${host.name}…", textAlign = TextAlign.Center, color = Color.White, fontSize = 16.sp, modifier = Modifier.padding(top = 20.dp))
                        } else {
                            Text(p, color = Color.White, fontSize = 16.sp, lineHeight = 22.sp, textAlign = TextAlign.Center)
                            Row(Modifier.padding(top = 20.dp), horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                                OutlinedButton(onClick = onExit) { Text("Back") }
                                Button(onClick = { attempt++ }) { Text("Try again") }
                            }
                        }
                    }
                }
                if (connected && !hasDisplay) {
                    Text(
                        "${host.name} has no screen connected right now, so there is nothing to show.",
                        color = Color.White, fontSize = 14.sp, lineHeight = 19.sp, textAlign = TextAlign.Center,
                        modifier = Modifier.align(Alignment.TopCenter).fillMaxWidth().background(Bar.copy(alpha = 0.85f)).padding(12.dp),
                    )
                }
                if (connected && hasDisplay && (missing.first || missing.second)) {
                    Text(
                        if (missing.first) "${host.name} hasn't allowed Karst to show its screen yet. Please allow it there in System Settings, under Privacy & Security."
                        else "${host.name} hasn't allowed Karst to use its mouse and keyboard yet. Please allow it there in System Settings, under Privacy & Security.",
                        color = Color.White, fontSize = 14.sp, lineHeight = 19.sp, textAlign = TextAlign.Center,
                        modifier = Modifier.align(Alignment.TopCenter).fillMaxWidth().background(Bar.copy(alpha = 0.85f)).padding(12.dp),
                    )
                }
                if (connected && !bar && !ime && !panel) {
                    IconButton(onClick = { bar = true }, modifier = Modifier.align(Alignment.BottomEnd).padding(8.dp).background(Bar.copy(alpha = 0.7f), RoundedCornerShape(50))) {
                        Icon(KarstIcons.Up, "Show the toolbar", tint = Color.White)
                    }
                }
            }
            if (connected) transfers?.let { TransferStrip(it) }
            if (connected && (ime || panel)) {
                Row(Modifier.fillMaxWidth().background(KeyRow).padding(horizontal = 6.dp, vertical = 6.dp), verticalAlignment = Alignment.CenterVertically) {
                    IconButton(onClick = { panel = false; view.hideKeyboard() }) { Icon(KarstIcons.Down, "Hide the keyboard", tint = Color.Black) }
                    val mac = os == "macos"
                    listOf("Shift" to Vk.SHIFT, "Ctrl" to Vk.CTRL, (if (mac) "Option" else "Alt") to Vk.ALT, (if (mac) "Cmd" else "Windows key") to Vk.WIN).forEach { (label, vk) ->
                        KeyCap(label, Modifier.weight(1f), active = vk in latched, icon = if (vk == Vk.WIN && !mac) KarstIcons.Windows else null) { view.toggleModifier(vk) }
                    }
                    IconButton(onClick = {
                        if (panel) { panel = false; view.showKeyboard() } else { panel = true; view.hideKeyboard() }
                    }) { Icon(if (panel) KarstIcons.Keyboard else KarstIcons.More, if (panel) "Show the keyboard" else "More keys", tint = Color.Black) }
                }
            }
            if (connected && panel) SpecialKeys { view.pressKey(it) }
            if (connected && bar && !ime && !panel) {
                Row(Modifier.fillMaxWidth().background(Bar).padding(vertical = 4.dp), horizontalArrangement = Arrangement.SpaceEvenly) {
                    BarButton(KarstIcons.Leave, "Disconnect", onExit)
                    BarButton(KarstIcons.Keyboard, "Keyboard") { view.showKeyboard() }
                    BarButton(if (touch) KarstIcons.Touch else KarstIcons.Pointer, if (touch) "Touch mode. Switch to trackpad mode" else "Trackpad mode. Switch to touch mode") {
                        touch = !touch
                        store.touchMode = touch
                        view.touchMode = touch
                    }
                    BarButton(KarstIcons.Actions, "Actions") { actions = true }
                    BarButton(KarstIcons.Settings, "Session settings") { choosingResolution = false; choosingScreen = false; settings = true }
                    BarButton(KarstIcons.Whole, "Show the whole screen") { view.fit() }
                    BarButton(KarstIcons.Down, "Hide the toolbar") { bar = false }
                }
            }
        }
    }
    if (actions && !locked) {
        // Opened all the way, so that every action is in sight at once.
        ModalBottomSheet(onDismissRequest = { actions = false }, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
            Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).navigationBarsPadding().padding(bottom = 16.dp)) {
                Text("Actions", fontSize = 22.sp, fontWeight = FontWeight.SemiBold, modifier = Modifier.padding(horizontal = 24.dp, vertical = 8.dp))
                val C = 0x43; val S = 0x53; val V = 0x56
                if (os == "macos") {
                    // On a Mac the Command key does this work; the computer takes the Windows key for it.
                    ActionRow(KarstIcons.Copy, "Copy", "Cmd + C") { view.pressCombo(Vk.WIN, C); actions = false }
                    ActionRow(KarstIcons.Paste, "Paste", "Cmd + V") { view.pressCombo(Vk.WIN, V); actions = false }
                    ActionRow(KarstIcons.Save, "Save", "Cmd + S") { view.pressCombo(Vk.WIN, S); actions = false }
                    ActionRow(KarstIcons.Apps, "Switch between apps", "Ctrl + Up") { view.pressCombo(Vk.CTRL, Vk.UP); actions = false }
                    ActionRow(KarstIcons.Screenshot, "Take a screenshot", "Cmd + Shift + 3") { view.pressCombo(Vk.WIN, Vk.SHIFT, 0x33); actions = false }
                } else {
                    ActionRow(KarstIcons.Copy, "Copy", "Ctrl + C") { view.pressCombo(Vk.CTRL, C); actions = false }
                    ActionRow(KarstIcons.Paste, "Paste", "Ctrl + V") { view.pressCombo(Vk.CTRL, V); actions = false }
                    ActionRow(KarstIcons.Save, "Save", "Ctrl + S") { view.pressCombo(Vk.CTRL, S); actions = false }
                    ActionRow(KarstIcons.Apps, "Switch between apps", "Win + Tab") { view.pressCombo(Vk.WIN, Vk.TAB); actions = false }
                    ActionRow(KarstIcons.Screenshot, "Take a screenshot", "Win + PrtSc") { view.pressCombo(Vk.WIN, Vk.PRTSC); actions = false }
                }
                Box(Modifier.padding(horizontal = 24.dp, vertical = 8.dp).fillMaxWidth().height(1.dp).background(StoneLight.copy(alpha = 0.4f)))
                if ("win" in can) {
                    if (oneWindow == null) {
                        ActionRow(KarstIcons.Window, "Show one window", null) {
                            actions = false
                            windows = null
                            pickingWindow = true
                            view.send(JSONObject().put("t", "wins"))
                        }
                    } else {
                        ActionRow(KarstIcons.Computer, "Show whole desktop", null) {
                            actions = false
                            view.send(JSONObject().put("t", "win").put("id", "0"))
                        }
                    }
                }
                if ("files" in can) {
                    ActionRow(KarstIcons.SendFile, "Send to remote", null) { actions = false; picker.launch(arrayOf("*/*")) }
                    ActionRow(KarstIcons.GetFile, "Get from remote", null) { actions = false; gettingFiles = true }
                    Box(Modifier.padding(horizontal = 24.dp, vertical = 8.dp).fillMaxWidth().height(1.dp).background(StoneLight.copy(alpha = 0.4f)))
                }
                if ("cad" in can) ActionRow(KarstIcons.Keys, "Ctrl + Alt + Del", null) { actions = false; view.action("cad") }
                ActionRow(KarstIcons.Lock, "Lock computer", null) { view.action("lock"); actions = false }
                ActionRow(KarstIcons.Restart, "Restart computer", null) { actions = false; restarting = true }
            }
        }
    }
    if (settings && !locked) {
        ModalBottomSheet(onDismissRequest = { settings = false }) {
            Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).navigationBarsPadding().padding(bottom = 16.dp)) {
                if (choosingScreen) {
                    Text("Screen", fontSize = 22.sp, fontWeight = FontWeight.SemiBold, modifier = Modifier.padding(horizontal = 24.dp, vertical = 8.dp))
                    screens.forEach { (id, name, size) ->
                        ChoiceRow(name, size, selected = shownScreen == id) {
                            view.setting { put("screen", id) }
                            shownScreen = id
                            choosingScreen = false
                        }
                    }
                } else if (choosingResolution) {
                    Text("Resolution", fontSize = 22.sp, fontWeight = FontWeight.SemiBold, modifier = Modifier.padding(horizontal = 24.dp, vertical = 8.dp))
                    Text("It goes back to what it was when you disconnect.", fontSize = 14.sp, color = StoneLight, modifier = Modifier.padding(horizontal = 24.dp).padding(bottom = 8.dp))
                    modes.forEach { (w, h) ->
                        ChoiceRow("$w x $h", null, selected = screen == (w to h)) {
                            view.setting { put("w", w); put("h", h) }
                            choosingResolution = false
                        }
                    }
                } else {
                    Text("Session settings", fontSize = 22.sp, fontWeight = FontWeight.SemiBold, modifier = Modifier.padding(horizontal = 24.dp, vertical = 8.dp))
                    SectionLabel("Picture")
                    Pictures.forEach { (key, label, hint) ->
                        ChoiceRow(label, hint, selected = quality == key) {
                            quality = key
                            store.quality = key
                            view.setting { put("q", key) }
                        }
                    }
                    SectionLabel("Computer")
                    if (screens.size > 1) {
                        Row(
                            Modifier.fillMaxWidth().clickable { choosingScreen = true }.padding(horizontal = 24.dp, vertical = 14.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text("Screen", fontSize = 17.sp, modifier = Modifier.weight(1f))
                            Text(screens.firstOrNull { it.first == shownScreen }?.second ?: "", fontSize = 15.sp, color = StoneLight)
                        }
                    }
                    Row(
                        Modifier.fillMaxWidth().clickable(enabled = modes.size > 1) { choosingResolution = true }.padding(horizontal = 24.dp, vertical = 14.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text("Resolution", fontSize = 17.sp, modifier = Modifier.weight(1f))
                        Text(if (screen.first > 0) "${screen.first} x ${screen.second}" else "", fontSize = 15.sp, color = StoneLight)
                    }
                    Row(Modifier.fillMaxWidth().padding(horizontal = 24.dp, vertical = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                        Text("Hide wallpaper", fontSize = 17.sp, modifier = Modifier.weight(1f))
                        Switch(checked = hideWallpaper, onCheckedChange = {
                            hideWallpaper = it
                            store.hideWallpaper = it
                            view.setting { put("wall", it) }
                        })
                    }
                    // These two show what the computer reports, so a switch can jump back when
                    // the computer could not do it. They start off in every session.
                    if ("block" in can) SessionSwitch("Block its mouse and keyboard", blocked) { view.setting { put("block", it) } }
                    if ("dark" in can) SessionSwitch("Black out its screen", dark) { view.setting { put("dark", it) } }
                    if ("sound" in can) SessionSwitch("Remote audio", sound) {
                        sound = it
                        store.sound = it
                        view.setting { put("sound", it) }
                    }
                    if ("clip" in can) SessionSwitch("Sync clipboard", shareClipboard) {
                        shareClipboard = it
                        store.shareClipboard = it
                        view.setting { put("clip", it) }
                    }
                    val now = sending
                    if (now != null) {
                        SectionLabel("Right now")
                        val speed = { kbps: Int -> if (kbps >= 1000) "%.1f Mbit/s".format(kbps / 1000.0) else "$kbps kbit/s" }
                        val lines = buildList {
                            add("Picture of ${now.optInt("w")} x ${now.optInt("h")}, ${now.optInt("fps")} frames/s, ${speed(now.optInt("kbps"))}")
                            if (now.optInt("est") > 0) add("Your connection carries about ${speed(now.optInt("est"))}")
                            // The way there for the tap, the way back for the picture.
                            val shows = now.optInt("behind")
                            if (now.optInt("behind") > 0) add("Each tap shows after about ${if (shows >= 1000) "%.1f s".format(shows / 1000.0) else "$shows ms"}")
                            add("Encoded by ${now.optString("enc")}")
                            add(if (transfers?.session?.quantumSafe == true) "Post-quantum key exchange (X25519MLKEM768)" else "Classic key exchange")
                        }
                        lines.forEach { Text(it, fontSize = 14.sp, lineHeight = 20.sp, color = StoneLight, modifier = Modifier.padding(horizontal = 24.dp)) }
                    }
                }
            }
        }
    }
    val files = transfers
    if (connected && !locked && files != null && (gettingFiles || sendingFiles != null)) {
        // A new connection starts with a fresh sheet.
        key(files) { FilesSheet(files, store, host, sendingFiles, os == "macos") { gettingFiles = false; sendingFiles = null } }
    }
    if (pickingWindow && !locked) {
        ModalBottomSheet(onDismissRequest = { pickingWindow = false }) {
            Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).navigationBarsPadding().padding(bottom = 16.dp)) {
                Text("Show one window", fontSize = 22.sp, fontWeight = FontWeight.SemiBold, modifier = Modifier.padding(horizontal = 24.dp, vertical = 8.dp))
                Text("It will take the shape of your phone's screen.", fontSize = 14.sp, color = StoneLight, modifier = Modifier.padding(horizontal = 24.dp).padding(bottom = 8.dp))
                val list = windows
                if (list == null) {
                    Box(Modifier.fillMaxWidth().padding(24.dp), contentAlignment = Alignment.Center) { CircularProgressIndicator(color = Accent) }
                } else if (list.isEmpty()) {
                    Text("No window is open on ${host.name}.", fontSize = 15.sp, color = StoneLight, modifier = Modifier.padding(horizontal = 24.dp, vertical = 12.dp))
                }
                list?.forEach { (id, title, app) ->
                    Row(
                        Modifier.fillMaxWidth().clickable {
                            pickingWindow = false
                            view.send(JSONObject().put("t", "win").put("id", id).put("w", view.width).put("h", view.height))
                        }.padding(horizontal = 24.dp, vertical = 10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Icon(KarstIcons.Window, null, modifier = Modifier.size(24.dp))
                        Column(Modifier.padding(start = 20.dp)) {
                            Text(title, fontSize = 17.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
                            if (app.isNotEmpty()) Text(app, fontSize = 14.sp, color = StoneLight, maxLines = 1)
                        }
                    }
                }
            }
        }
    }
    if (restarting && !locked) {
        AlertDialog(
            onDismissRequest = { restarting = false },
            title = { Text("Restart ${host.name}?") },
            text = { Text("Save your work first. You can connect again once it is back.") },
            confirmButton = { TextButton(onClick = { view.action("restart"); restarting = false }) { Text("Restart") } },
            dismissButton = { TextButton(onClick = { restarting = false }) { Text("Cancel") } },
        )
    }
}

@Composable
private fun SessionSwitch(label: String, checked: Boolean, onChange: (Boolean) -> Unit) {
    Row(Modifier.fillMaxWidth().padding(horizontal = 24.dp, vertical = 4.dp), verticalAlignment = Alignment.CenterVertically) {
        Text(label, fontSize = 17.sp, modifier = Modifier.weight(1f))
        Switch(checked = checked, onCheckedChange = onChange)
    }
}

/** Longer text than this is not shared at all. */
private const val CLIP_MAX = 20_000

/** The last text sent or received in this session, and which copy on the phone was last looked at. */
private class ClipMemo {
    var last: String? = null
    var stamp = 0L
}

/**
 * Sends the phone's clipboard text to the computer when it is new. Reading the clipboard can make
 * Android show a notice, so a copy that was already looked at is not read again. The text itself
 * is never logged.
 */
private fun offerClipboard(clipboard: ClipboardManager, memo: ClipMemo, send: (JSONObject) -> Unit) {
    runCatching {
        val about = clipboard.primaryClipDescription ?: return
        if (about.timestamp != 0L && about.timestamp == memo.stamp) return
        memo.stamp = about.timestamp
        if (!about.hasMimeType(ClipDescription.MIMETYPE_TEXT_PLAIN) && !about.hasMimeType(ClipDescription.MIMETYPE_TEXT_HTML)) return
        val clip = clipboard.primaryClip ?: return
        val text = clip.takeIf { it.itemCount > 0 }?.getItemAt(0)?.text?.toString() ?: return
        if (text.isEmpty() || text.length > CLIP_MAX || text == memo.last) return
        memo.last = text
        send(JSONObject().put("t", "clip").put("s", text))
    }
}

@Composable
private fun ActionRow(icon: ImageVector, label: String, keys: String?, onClick: () -> Unit) {
    Row(
        Modifier.fillMaxWidth().clickable(onClick = onClick).padding(horizontal = 24.dp, vertical = 14.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Icon(icon, null, modifier = Modifier.size(24.dp))
        Text(label, fontSize = 17.sp, modifier = Modifier.padding(start = 20.dp).weight(1f))
        if (keys != null) Text(keys, fontSize = 14.sp, color = StoneLight)
    }
}

@Composable
internal fun SectionLabel(text: String) {
    Text(text, fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = Accent, modifier = Modifier.padding(horizontal = 24.dp).padding(top = 14.dp, bottom = 2.dp))
}

@Composable
internal fun ChoiceRow(label: String, hint: String?, selected: Boolean, onClick: () -> Unit) {
    Row(Modifier.fillMaxWidth().clickable(onClick = onClick).padding(start = 12.dp, end = 24.dp), verticalAlignment = Alignment.CenterVertically) {
        RadioButton(selected = selected, onClick = onClick)
        Column(Modifier.padding(vertical = 6.dp)) {
            Text(label, fontSize = 17.sp)
            if (hint != null) Text(hint, fontSize = 14.sp, color = StoneLight)
        }
    }
}

@Composable
private fun BarButton(icon: ImageVector, label: String, onClick: () -> Unit) {
    IconButton(onClick = onClick, modifier = Modifier.size(48.dp)) { Icon(icon, label, tint = Color.White, modifier = Modifier.size(28.dp)) }
}

@Composable
private fun KeyCap(label: String, modifier: Modifier = Modifier, active: Boolean = false, icon: ImageVector? = null, onClick: () -> Unit) {
    Surface(
        color = if (active) Rock else Color.White, shape = RoundedCornerShape(8.dp), shadowElevation = 1.dp,
        modifier = modifier.padding(3.dp).height(44.dp).clickable(onClick = onClick),
    ) {
        Box(contentAlignment = Alignment.Center) {
            if (icon != null) Icon(icon, label, tint = if (active) Color.White else Color.Black, modifier = Modifier.size(22.dp))
            else Text(label, color = if (active) Color.White else Color.Black, fontSize = 15.sp, fontWeight = FontWeight.SemiBold, maxLines = 1)
        }
    }
}

@Composable
private fun SpecialKeys(onKey: (Int) -> Unit) {
    // null leaves a gap, so the arrows sit where they do on a keyboard.
    data class K(val label: String, val vk: Int, val icon: ImageVector? = null)
    val f = { n: Int -> K("F$n", Vk.F1 + n - 1) }
    val rows: List<List<K?>> = listOf(
        listOf(K("Esc", Vk.ESC), f(1), f(2), f(3), f(4), f(5), f(6)),
        listOf(K("Tab", Vk.TAB), f(7), f(8), f(9), f(10), f(11), f(12)),
        listOf(K("PrtSc", Vk.PRTSC), K("ScrLk", Vk.SCRLK), K("Pause", Vk.PAUSE), null, null, null, null),
        listOf(K("Ins", Vk.INS), K("Home", Vk.HOME), K("PgUp", Vk.PGUP), null, null, K("Up", Vk.UP, KarstIcons.ArrowUp), null),
        listOf(
            K("Del", Vk.DEL), K("End", Vk.END), K("PgDn", Vk.PGDN), null,
            K("Left", Vk.LEFT, KarstIcons.ArrowLeft), K("Down", Vk.DOWN, KarstIcons.ArrowDown), K("Right", Vk.RIGHT, KarstIcons.ArrowRight),
        ),
    )
    Column(Modifier.fillMaxWidth().background(KeyRow).padding(horizontal = 4.dp).padding(bottom = 6.dp)) {
        rows.forEach { row ->
            Row(Modifier.fillMaxWidth()) {
                row.forEach { k ->
                    if (k == null) Spacer(Modifier.weight(1f).width(1.dp))
                    else KeyCap(k.label, Modifier.weight(1f), icon = k.icon) { onKey(k.vk) }
                }
            }
        }
    }
}

/** The computer's pointer: an arrow, a text cursor or a hand, about the size Windows draws it. */
private fun DrawScope.drawPointer(at: Offset, kind: Int) {
    val u = 0.95f * density
    fun shape(vararg p: Float) = Path().apply {
        moveTo(at.x + p[0] * u, at.y + p[1] * u)
        for (i in 2 until p.size step 2) lineTo(at.x + p[i] * u, at.y + p[i + 1] * u)
        close()
    }
    when (kind) {
        3 -> {}
        1 -> {
            // Text cursor, centred on the position.
            for ((color, w) in listOf(Color.White to 3.2f * u, Color.Black to 1.3f * u)) {
                drawLine(color, Offset(at.x, at.y - 8 * u), Offset(at.x, at.y + 8 * u), w)
                drawLine(color, Offset(at.x - 3 * u, at.y - 8 * u), Offset(at.x + 3 * u, at.y - 8 * u), w)
                drawLine(color, Offset(at.x - 3 * u, at.y + 8 * u), Offset(at.x + 3 * u, at.y + 8 * u), w)
            }
        }
        else -> {
            val arrow = shape(0f, 0f, 0f, 16f, 3.7f, 12.6f, 6.3f, 18.6f, 8.8f, 17.5f, 6.3f, 11.6f, 11.3f, 11.6f)
            // A hand is shown as the arrow in the accent colour: it means "you can click here".
            drawPath(arrow, if (kind == 2) Accent else Color.White)
            drawPath(arrow, Color.Black, style = Stroke(width = 1.1f * u, join = StrokeJoin.Round))
        }
    }
}
