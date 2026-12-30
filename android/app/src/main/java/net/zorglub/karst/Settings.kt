package net.zorglub.karst

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.fragment.app.FragmentActivity

/** The picture qualities, in the words used wherever they can be chosen. */
val Pictures = listOf(
    Triple("auto", "Auto", "Adjusts quality based on your connection."),
    Triple("sharp", "Best quality", "Full resolution at all times."),
    Triple("fast", "Fastest", "Lower resolution for lower lag."),
)

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SettingsScreen(store: Store, lock: Lock, activity: FragmentActivity, onLockChanged: () -> Unit, onBack: () -> Unit) {
    var locked by remember { mutableStateOf(lock.on) }
    var finger by remember { mutableStateOf(lock.fingerprint) }
    var fingerNotice by remember { mutableStateOf<String?>(null) }
    var job by remember { mutableStateOf<PinJob?>(null) }
    var touch by remember { mutableStateOf(store.touchMode) }
    var quality by remember { mutableStateOf(store.quality) }
    var hideWallpaper by remember { mutableStateOf(store.hideWallpaper) }
    var shareClipboard by remember { mutableStateOf(store.shareClipboard) }
    var sound by remember { mutableStateOf(store.sound) }
    var sharing by remember { mutableStateOf(false) }
    var shareNotice by remember { mutableStateOf<String?>(null) }
    var signingOut by remember { mutableStateOf(false) }
    val hasComputers = remember { store.hosts().isNotEmpty() }
    val canFinger = remember { Fingerprint.possible(activity) }
    val version = remember { runCatching { activity.packageManager.getPackageInfo(activity.packageName, 0).versionName }.getOrNull() ?: "" }

    BackHandler(onBack = onBack)
    Surface(color = Stone, modifier = Modifier.fillMaxSize()) {
        Column(Modifier.fillMaxSize().safeDrawingPadding()) {
            Row(Modifier.padding(start = 8.dp, top = 16.dp, bottom = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                IconButton(onClick = onBack) { Icon(KarstIcons.ArrowLeft, "Back", tint = Ink) }
                Text("Settings", color = Ink, fontSize = 26.sp, fontWeight = FontWeight.SemiBold, modifier = Modifier.padding(start = 4.dp))
            }
            Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(bottom = 24.dp)) {
                SectionLabel("Lock")
                SwitchRow("Ask for a PIN", "Karst will ask for it when you open the app.", locked) { job = if (it) PinJob.SET else PinJob.REMOVE }
                if (locked) {
                    Text("Change your PIN", fontSize = 17.sp, modifier = Modifier.fillMaxWidth().clickable { job = PinJob.CHANGE }.padding(horizontal = 24.dp, vertical = 14.dp))
                    if (canFinger) {
                        SwitchRow("Unlock with your fingerprint", fingerNotice ?: "Your PIN will keep working too.", finger) { wanted ->
                            fingerNotice = null
                            if (!wanted) {
                                lock.fingerprint = false
                                finger = false
                            } else if (!Fingerprint.ready(activity)) {
                                fingerNotice = "Please add a fingerprint in your phone's settings first."
                            } else {
                                Fingerprint.ask(
                                    activity, "Touch the fingerprint sensor", "Cancel",
                                    onOk = { lock.fingerprint = true; finger = true },
                                    onFailed = { fingerNotice = "Your fingerprint didn't work. Please try again." },
                                )
                            }
                        }
                    }
                }

                SectionLabel("Your devices")
                Column(
                    Modifier.fillMaxWidth().clickable(enabled = hasComputers) {
                        shareNotice = null
                        // Whoever holds this phone could hand its computers to a device of their own.
                        when {
                            !locked -> sharing = true
                            finger && Fingerprint.ready(activity) -> Fingerprint.ask(
                                activity, "Touch the fingerprint sensor", "Use your PIN",
                                onOk = { sharing = true }, onFailed = { job = PinJob.CHECK },
                            )
                            else -> job = PinJob.CHECK
                        }
                    }.padding(horizontal = 24.dp, vertical = 10.dp),
                ) {
                    Text("Add another device", fontSize = 17.sp, color = if (hasComputers) Color.Unspecified else StoneLight)
                    Text(
                        shareNotice ?: if (hasComputers) "Your other phone or tablet will get the computers you have here." else "Please add a computer first.",
                        fontSize = 14.sp, lineHeight = 19.sp, color = StoneLight,
                    )
                }

                // Only with a hosted relay, which asks for an account.
                if (Account.site.isNotEmpty()) {
                    val site = Account.site.substringAfter("://")
                    SectionLabel("Account")
                    if (Account.email.isEmpty()) {
                        LinkRow("Sign in", site) { Account.signIn(activity) }
                    } else {
                        LinkRow("Account", "${Account.email}, $site") { Account.open(activity) }
                        LinkRow("Sign out", null) { signingOut = true }
                    }
                }

                SectionLabel("Pointer")
                ChoiceRow("Trackpad mode", "Drag to move the cursor, just like a laptop trackpad.", selected = !touch) { touch = false; store.touchMode = false }
                ChoiceRow("Touch mode", "Tap directly where you want to click.", selected = touch) { touch = true; store.touchMode = true }

                SectionLabel("Picture")
                Pictures.forEach { (key, label, hint) ->
                    ChoiceRow(label, hint, selected = quality == key) { quality = key; store.quality = key }
                }

                SectionLabel("Computer")
                SwitchRow("Hide wallpaper", "Uses a plain background to speed up the stream.", hideWallpaper) { hideWallpaper = it; store.hideWallpaper = it }
                SwitchRow("Remote audio", "Streams host audio locally.", sound) { sound = it; store.sound = it }
                SwitchRow("Sync clipboard", "Copy and paste seamlessly between devices.", shareClipboard) { shareClipboard = it; store.shareClipboard = it }

                SectionLabel("About")
                Text("Karst v$version", fontSize = 15.sp, color = StoneLight, modifier = Modifier.padding(horizontal = 24.dp, vertical = 8.dp))
            }
        }
    }
    job?.let { now ->
        // Opened all the way, so that the last row of keys is on screen.
        ModalBottomSheet(onDismissRequest = { job = null }, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
            PinSheet(lock, now) {
                if (now == PinJob.CHECK) sharing = true
                job = null
                locked = lock.on
                finger = lock.fingerprint
                fingerNotice = null
                onLockChanged()
            }
        }
    }
    if (signingOut) {
        androidx.compose.material3.AlertDialog(
            onDismissRequest = { signingOut = false },
            title = { Text("Sign out?") },
            text = { Text("Computers on ${Account.site.substringAfter("://")} need the account.") },
            confirmButton = { androidx.compose.material3.TextButton(onClick = { Account.signOut(); signingOut = false }) { Text("Sign out") } },
            dismissButton = { androidx.compose.material3.TextButton(onClick = { signingOut = false }) { Text("Cancel") } },
        )
    }
    if (sharing) {
        ModalBottomSheet(onDismissRequest = { sharing = false }, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) { ShareSheet() }
    }
}

@Composable
private fun LinkRow(label: String, hint: String?, onClick: () -> Unit) {
    Column(Modifier.fillMaxWidth().clickable(onClick = onClick).padding(horizontal = 24.dp, vertical = 10.dp)) {
        Text(label, fontSize = 17.sp)
        if (hint != null) Text(hint, fontSize = 14.sp, lineHeight = 19.sp, color = StoneLight)
    }
}

@Composable
private fun SwitchRow(label: String, hint: String, checked: Boolean, onChange: (Boolean) -> Unit) {
    Row(Modifier.fillMaxWidth().padding(horizontal = 24.dp, vertical = 6.dp), verticalAlignment = Alignment.CenterVertically) {
        Column(Modifier.weight(1f).padding(end = 12.dp)) {
            Text(label, fontSize = 17.sp)
            Text(hint, fontSize = 14.sp, lineHeight = 19.sp, color = StoneLight)
        }
        Switch(checked = checked, onCheckedChange = onChange)
    }
}
