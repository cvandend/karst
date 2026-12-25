package net.zorglub.karst

import android.content.Context
import android.os.SystemClock
import androidx.biometric.BiometricManager
import androidx.biometric.BiometricPrompt
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.ContextCompat
import androidx.fragment.app.FragmentActivity
import androidx.lifecycle.withResumed
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.security.MessageDigest
import java.security.SecureRandom
import javax.crypto.SecretKeyFactory
import javax.crypto.spec.PBEKeySpec

/**
 * The app lock. The PIN itself is never kept: only a salted PBKDF2 hash of it, which is slow
 * on purpose. Wrong tries are counted across restarts and bring a growing wait.
 */
class Lock(context: Context) {
    private val prefs = context.getSharedPreferences("karst", Context.MODE_PRIVATE)

    val on: Boolean get() = prefs.contains("pinHash")

    /** Whether a fingerprint may open the app too. The PIN always can. */
    var fingerprint: Boolean
        get() = prefs.getBoolean("pinFinger", false)
        set(v) = prefs.edit().putBoolean("pinFinger", v).apply()

    /** The lock is offered once, at the first start. */
    var offered: Boolean
        get() = prefs.getBoolean("lockOffered", false)
        set(v) = prefs.edit().putBoolean("lockOffered", v).apply()

    private fun hash(pin: String, salt: ByteArray, rounds: Int): ByteArray {
        val spec = PBEKeySpec(pin.toCharArray(), salt, rounds, 256)
        return try {
            SecretKeyFactory.getInstance("PBKDF2WithHmacSHA256").generateSecret(spec).encoded
        } finally {
            spec.clearPassword()
        }
    }

    /** Slow: call it off the main thread. */
    fun setPin(pin: String) {
        val salt = ByteArray(16).also { SecureRandom().nextBytes(it) }
        prefs.edit()
            .putString("pinSalt", Crypto.b64(salt))
            .putInt("pinRounds", ROUNDS)
            .putString("pinHash", Crypto.b64(hash(pin, salt, ROUNDS)))
            .remove("pinFails").remove("pinWait").remove("pinWaitFrom")
            .commit()
    }

    /** Slow: call it off the main thread. A wrong try is counted before the answer is known. */
    fun check(pin: String): Boolean {
        val want = prefs.getString("pinHash", null) ?: return false
        if (waitLeft() > 0) return false
        val fails = prefs.getInt("pinFails", 0) + 1
        prefs.edit().putInt("pinFails", fails).putLong("pinWait", waitAfter(fails)).putLong("pinWaitFrom", SystemClock.elapsedRealtime()).commit()
        val got = hash(pin, Crypto.unb64(prefs.getString("pinSalt", "") ?: ""), prefs.getInt("pinRounds", ROUNDS))
        if (!MessageDigest.isEqual(got, Crypto.unb64(want))) return false
        prefs.edit().remove("pinFails").remove("pinWait").remove("pinWaitFrom").commit()
        return true
    }

    /** How long, in milliseconds, until the next try is allowed. */
    fun waitLeft(): Long {
        val wait = prefs.getLong("pinWait", 0)
        if (wait == 0L) return 0
        val now = SystemClock.elapsedRealtime()
        val from = prefs.getLong("pinWaitFrom", 0)
        // The clock used here starts again when the phone restarts, and then so does the wait.
        if (now < from) {
            prefs.edit().putLong("pinWaitFrom", now).commit()
            return wait
        }
        return (from + wait - now).coerceAtLeast(0)
    }

    fun turnOff() {
        prefs.edit().remove("pinHash").remove("pinSalt").remove("pinRounds").remove("pinFinger")
            .remove("pinFails").remove("pinWait").remove("pinWaitFrom").commit()
    }

    /** For a forgotten PIN: the lock goes, and with it everything the lock was guarding. */
    fun startOver() {
        prefs.edit().clear().putBoolean("lockOffered", true).commit()
    }

    companion object {
        private const val ROUNDS = 200_000
        const val MIN = 4
        const val MAX = 8

        /** Four wrong tries are free. After that each one costs a wait, up to an hour. */
        private fun waitAfter(fails: Int): Long = when {
            fails < 5 -> 0
            fails == 5 -> 30_000
            fails == 6 -> 60_000
            fails == 7 -> 5 * 60_000
            fails == 8 -> 15 * 60_000
            else -> 60 * 60_000
        }
    }
}

/** Whether the app is locked right now. It lives as long as the app's process. */
object LockState {
    /** After this long in the background the app asks for the PIN again. */
    const val AWAY_MS = 10 * 60_000L

    var locked by mutableStateOf(false)
    /** Counts the times the app came to the front, so the fingerprint can be asked each time. */
    var starts by mutableIntStateOf(0)
    var leftAt = 0L
    var begun = false
}

object Fingerprint {
    private const val KIND = BiometricManager.Authenticators.BIOMETRIC_STRONG

    /** The phone has a fingerprint reader, with or without a fingerprint on it. */
    fun possible(context: Context): Boolean = BiometricManager.from(context).canAuthenticate(KIND).let {
        it == BiometricManager.BIOMETRIC_SUCCESS || it == BiometricManager.BIOMETRIC_ERROR_NONE_ENROLLED
    }

    fun ready(context: Context): Boolean = BiometricManager.from(context).canAuthenticate(KIND) == BiometricManager.BIOMETRIC_SUCCESS

    /** [onFailed] is for a reader that gave up, not for someone who chose to go back. */
    fun ask(activity: FragmentActivity, title: String, other: String, onOk: () -> Unit, onFailed: () -> Unit = {}) {
        val prompt = BiometricPrompt(
            activity, ContextCompat.getMainExecutor(activity),
            object : BiometricPrompt.AuthenticationCallback() {
                override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) = onOk()
                override fun onAuthenticationError(code: Int, message: CharSequence) {
                    val left = code == BiometricPrompt.ERROR_NEGATIVE_BUTTON || code == BiometricPrompt.ERROR_USER_CANCELED || code == BiometricPrompt.ERROR_CANCELED
                    if (!left) onFailed()
                }
            },
        )
        prompt.authenticate(
            BiometricPrompt.PromptInfo.Builder()
                .setTitle(title)
                .setNegativeButtonText(other)
                .setAllowedAuthenticators(KIND)
                .setConfirmationRequired(false)
                .build(),
        )
    }
}

private fun waitText(ms: Long): String {
    val s = (ms + 999) / 1000
    return when {
        s > 60 -> "You can try again in ${(s + 59) / 60} minutes."
        s == 1L -> "You can try again in 1 second."
        else -> "You can try again in $s seconds."
    }
}

/** The time left to wait, counted down while it is shown. */
@Composable
private fun rememberWait(lock: Lock, after: Any?): Long {
    var left by remember { mutableLongStateOf(lock.waitLeft()) }
    LaunchedEffect(after) {
        left = lock.waitLeft()
        while (left > 0) {
            delay(500)
            left = lock.waitLeft()
        }
    }
    return left
}

// ── The screen that asks for the PIN ──────────────────────────────────────────

@Composable
fun LockScreen(lock: Lock, activity: FragmentActivity, onUnlocked: () -> Unit, onStartOver: () -> Unit) {
    val scope = rememberCoroutineScope()
    var pin by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var tries by remember { mutableIntStateOf(0) }
    var notice by remember { mutableStateOf<String?>(null) }
    var forgot by remember { mutableStateOf(false) }
    val wait = rememberWait(lock, tries)
    val finger = lock.fingerprint && remember(LockState.starts) { Fingerprint.ready(activity) }

    fun askFinger() = Fingerprint.ask(
        activity, "Unlock Karst", "Use your PIN", onOk = onUnlocked,
        onFailed = { notice = "Your fingerprint didn't work, so please use your PIN." },
    )
    // The fingerprint is asked for right away, each time the app comes back to the front.
    LaunchedEffect(LockState.starts) {
        if (finger) {
            activity.lifecycle.withResumed { }
            askFinger()
        }
    }

    Surface(color = Stone, modifier = Modifier.fillMaxSize()) {
        Column(
            Modifier.fillMaxSize().safeDrawingPadding().verticalScroll(rememberScrollState()).padding(horizontal = 24.dp, vertical = 16.dp),
            verticalArrangement = Arrangement.Center, horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Icon(KarstIcons.Lock, null, tint = Accent, modifier = Modifier.size(36.dp))
            Text("Karst is locked", color = Color.White, fontSize = 24.sp, fontWeight = FontWeight.SemiBold, modifier = Modifier.padding(top = 12.dp))
            PinEntry(
                hint = if (wait > 0) waitText(wait) else notice ?: "Please enter your PIN to open it.",
                warn = wait > 0 || notice != null,
                pin = pin, onPin = { pin = it; notice = null }, enabled = !busy && wait == 0L,
            ) {
                busy = true
                scope.launch {
                    val ok = withContext(Dispatchers.Default) { lock.check(pin) }
                    busy = false
                    pin = ""
                    if (ok) onUnlocked() else {
                        notice = "That wasn't the right PIN."
                        tries++
                    }
                }
            }
            Row(Modifier.padding(top = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                TextButton(onClick = { forgot = true }) { Text("I forgot my PIN") }
                if (finger) IconButton(onClick = { askFinger() }) { Icon(KarstIcons.Fingerprint, "Use your fingerprint", tint = Accent, modifier = Modifier.size(30.dp)) }
            }
        }
    }
    if (forgot) {
        AlertDialog(
            onDismissRequest = { forgot = false },
            title = { Text("Start over without your PIN?") },
            text = { Text("We'll remove the lock and all the computers you've added. You'll need a new pairing code for each of them.") },
            confirmButton = { TextButton(onClick = { forgot = false; onStartOver() }) { Text("Start over") } },
            dismissButton = { TextButton(onClick = { forgot = false }) { Text("Cancel") } },
        )
    }
}

// ── The sheet that sets, changes or removes the PIN ───────────────────────────

enum class PinJob { SET, CHANGE, REMOVE, CHECK }

/** The content of a bottom sheet. [onDone] is called once the job is finished. */
@Composable
fun PinSheet(lock: Lock, job: PinJob, onDone: () -> Unit) {
    val scope = rememberCoroutineScope()
    // 0 asks for the current PIN, 1 for a new one, 2 for the new one again.
    var step by remember { mutableIntStateOf(if (job == PinJob.SET) 1 else 0) }
    var pin by remember { mutableStateOf("") }
    var first by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var tries by remember { mutableIntStateOf(0) }
    var notice by remember { mutableStateOf<String?>(null) }
    val wait = if (step == 0) rememberWait(lock, tries) else 0L

    Column(
        Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).navigationBarsPadding().padding(horizontal = 24.dp).padding(bottom = 16.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Text(
            when (step) {
                0 -> if (job == PinJob.CHECK) "Enter your PIN" else "Enter your current PIN"
                1 -> if (job == PinJob.CHANGE) "Choose a new PIN" else "Choose a PIN"
                else -> "Enter your PIN again"
            },
            fontSize = 22.sp, fontWeight = FontWeight.SemiBold,
        )
        PinEntry(
            hint = when {
                wait > 0 -> waitText(wait)
                notice != null -> notice!!
                step == 0 -> when (job) {
                    PinJob.REMOVE -> "After that, Karst will open without a PIN."
                    PinJob.CHECK -> "After that, you can add your other device."
                    else -> "After that, you can choose a new one."
                }
                step == 1 -> "You can use 4 to 8 digits."
                else -> "We'd like to be sure you typed it the way you meant."
            },
            warn = wait > 0 || notice != null,
            pin = pin, onPin = { pin = it; notice = null }, enabled = !busy && wait == 0L,
        ) {
            when (step) {
                0 -> {
                    busy = true
                    scope.launch {
                        val ok = withContext(Dispatchers.Default) { lock.check(pin) }
                        busy = false
                        pin = ""
                        when {
                            !ok -> { notice = "That wasn't the right PIN."; tries++ }
                            job == PinJob.REMOVE -> { lock.turnOff(); onDone() }
                            job == PinJob.CHECK -> onDone()
                            else -> step = 1
                        }
                    }
                }
                1 -> { first = pin; pin = ""; step = 2 }
                else -> if (pin != first) {
                    pin = ""
                    step = 1
                    notice = "Those two weren't the same, so please choose again."
                } else {
                    busy = true
                    scope.launch {
                        withContext(Dispatchers.Default) { lock.setPin(pin) }
                        busy = false
                        onDone()
                    }
                }
            }
        }
    }
}

// ── The dots and the keys ─────────────────────────────────────────────────────

@Composable
private fun PinEntry(hint: String, warn: Boolean, pin: String, onPin: (String) -> Unit, enabled: Boolean, onDone: () -> Unit) {
    Column(horizontalAlignment = Alignment.CenterHorizontally) {
        Text(
            hint, color = if (warn) Color(0xFFFFB4A1) else StoneLight, fontSize = 15.sp, lineHeight = 21.sp, textAlign = TextAlign.Center,
            modifier = Modifier.padding(top = 8.dp).height(44.dp),
        )
        Row(Modifier.height(28.dp), horizontalArrangement = Arrangement.spacedBy(12.dp), verticalAlignment = Alignment.CenterVertically) {
            repeat(maxOf(Lock.MIN, pin.length)) { i ->
                Box(Modifier.size(14.dp).clip(CircleShape).background(if (i < pin.length) Accent else Color(0xFF4A463B)))
            }
        }
        val ready = enabled && pin.length >= Lock.MIN
        Column(Modifier.padding(top = 12.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            listOf("123", "456", "789").forEach { row ->
                Row(horizontalArrangement = Arrangement.spacedBy(22.dp)) {
                    row.forEach { d -> PinKey(enabled, onClick = { if (pin.length < Lock.MAX) onPin(pin + d) }) { Text(d.toString(), fontSize = 26.sp, color = Color.White) } }
                }
            }
            Row(horizontalArrangement = Arrangement.spacedBy(22.dp)) {
                PinKey(enabled && pin.isNotEmpty(), plain = true, onClick = { onPin(pin.dropLast(1)) }) { KeyIcon(KarstIcons.Backspace, "Delete the last digit", StoneLight.copy(alpha = if (enabled && pin.isNotEmpty()) 1f else 0.45f)) }
                PinKey(enabled, onClick = { if (pin.length < Lock.MAX) onPin(pin + "0") }) { Text("0", fontSize = 26.sp, color = Color.White) }
                PinKey(ready, color = if (ready) Accent else Color(0xFF34312A), onClick = onDone) { KeyIcon(KarstIcons.Check, "Done", if (ready) Color.Black else StoneLight) }
            }
        }
    }
}

@Composable
private fun KeyIcon(icon: ImageVector, label: String, tint: Color) = Icon(icon, label, tint = tint, modifier = Modifier.size(28.dp))

@Composable
private fun PinKey(enabled: Boolean, plain: Boolean = false, color: Color = Color(0xFF34312A), onClick: () -> Unit, content: @Composable () -> Unit) {
    Surface(
        color = if (plain) Color.Transparent else color, shape = CircleShape,
        modifier = Modifier.size(68.dp).clip(CircleShape).clickable(enabled = enabled, role = Role.Button, onClick = onClick),
    ) {
        // Keys that cannot be used right now are dimmed.
        Box(Modifier.alpha(if (enabled || plain) 1f else 0.45f), contentAlignment = Alignment.Center) { content() }
    }
}

/** The offer at the first start. The content of a bottom sheet. */
@Composable
fun LockOffer(onYes: () -> Unit, onNo: () -> Unit) {
    Column(Modifier.fillMaxWidth().navigationBarsPadding().padding(horizontal = 24.dp).padding(bottom = 20.dp)) {
        Text("Would you like to lock Karst?", fontSize = 22.sp, fontWeight = FontWeight.SemiBold)
        Text(
            "Anyone who picks up this phone can open Karst and use your computers. With a PIN, only you can get in. You can also turn this on later in the settings.",
            fontSize = 15.sp, lineHeight = 21.sp, modifier = Modifier.padding(top = 8.dp, bottom = 16.dp),
        )
        Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Button(onClick = onYes) { Text("Choose a PIN") }
            TextButton(onClick = onNo) { Text("Not now") }
        }
    }
}
