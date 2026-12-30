package net.zorglub.karst

import android.app.Activity
import android.app.Application
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import org.json.JSONObject
import java.security.SecureRandom
import java.util.concurrent.Executors
import java.util.concurrent.ScheduledExecutorService

class KarstApp : Application() {
    override fun onCreate() {
        super.onCreate()
        Account.start(this)
    }
}

/**
 * A hosted relay passes nothing on before it has a token from its account site, which it names
 * in its first message. The account is who pays; it has no part in pairing. A relay one runs
 * oneself asks for none, and then nothing here is ever used.
 */
object Account {
    private lateinit var prefs: android.content.SharedPreferences
    /** Fetches tokens, and sends the fresh one before the old one runs out. */
    val worker: ScheduledExecutorService = Executors.newSingleThreadScheduledExecutor()

    /** The account site a relay last asked for; empty while no relay has. */
    var site by mutableStateOf("")
        private set
    /** The address signed in with at [site]; empty when signed out. */
    var email by mutableStateOf("")
        private set
    /** "", "signed-out", "no-subscription": what the home screen says. */
    var problem by mutableStateOf("")
        private set

    fun start(context: Context) {
        prefs = context.getSharedPreferences("karst-account", Context.MODE_PRIVATE)
        site = prefs.getString("site", "") ?: ""
        email = if (signedInAt(site)) prefs.getString("email", "") ?: "" else ""
        problem = if (site.isNotEmpty() && !signedInAt(site)) "signed-out" else ""
    }

    /** An account site is https. Plain http only goes with a relay that is plain itself: a test. */
    fun isSite(text: String, relay: String) =
        text.length in 9..200 && text.none { it.isWhitespace() || it.isISOControl() } && !text.substringAfter("://").contains('/') &&
            (text.startsWith("https://") || (text.startsWith("http://") && relay.startsWith("ws://")))

    private fun signedInAt(at: String) = at.isNotEmpty() && prefs.getString("signedIn", "") == at && !prefs.getString("session", "").isNullOrEmpty()

    /** The token for the relay, or why there is none. Blocks: only on [worker]. */
    fun token(at: String, relay: String, minValid: Long = 120): Pair<String?, String> {
        if (!isSite(at, relay)) return null to "unavailable"
        if (site != at || prefs.getString("relay", "") != relay.substringBefore('#')) {
            prefs.edit().putString("site", at).putString("relay", relay.substringBefore('#')).apply()
            site = at
            email = if (signedInAt(at)) prefs.getString("email", "") ?: "" else ""
        }
        // The session is only ever sent to the site it was made at.
        if (!signedInAt(at)) return fail("signed-out")
        val now = System.currentTimeMillis() / 1000
        val cached = prefs.getString("token", "") ?: ""
        if (cached.isNotEmpty() && prefs.getLong("until", 0) > now + minValid) return cached to ""
        return try {
            Relay.http.newCall(Request.Builder().url("$at/v1/token").header("Authorization", "Bearer ${prefs.getString("session", "")}").build()).execute().use { r ->
                when (r.code) {
                    200 -> {
                        val j = JSONObject(r.body?.string() ?: "")
                        val token = j.getString("token")
                        prefs.edit().putString("token", token).putLong("until", j.getLong("until")).putString("email", j.optString("email")).apply()
                        email = j.optString("email")
                        problem = ""
                        token to ""
                    }
                    401 -> {
                        forget()
                        fail("signed-out")
                    }
                    402 -> {
                        prefs.edit().remove("token").remove("until").apply()
                        fail("no-subscription")
                    }
                    else -> null to "unavailable"
                }
            }
        } catch (e: Exception) {
            null to "unavailable"
        }
    }

    /** The relay that asked for an account no longer does: nothing is asked of the person. */
    fun notAsked(relay: String) {
        if (site.isEmpty() || prefs.getString("relay", "") != relay.substringBefore('#')) return
        prefs.edit().remove("site").remove("relay").apply()
        site = ""
        problem = ""
    }

    private fun fail(why: String): Pair<String?, String> {
        problem = why
        return null to why
    }

    private fun forget() {
        prefs.edit().remove("session").remove("signedIn").remove("email").remove("token").remove("until").apply()
        email = ""
    }

    /** Opens the browser at the account site. It comes back to [AccountReturn] with a code. */
    fun signIn(context: Context) {
        val at = site.ifEmpty { return }
        val verifier = Crypto.b64(ByteArray(32).also { SecureRandom().nextBytes(it) })
        prefs.edit().putString("verifier", verifier).putString("signingInAt", at).apply()
        val url = Uri.parse("$at/app/login").buildUpon()
            .appendQueryParameter("challenge", Crypto.b64(Crypto.sha256(verifier.toByteArray())))
            .appendQueryParameter("name", Build.MODEL)
            .build()
        runCatching { context.startActivity(Intent(Intent.ACTION_VIEW, url).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)) }
    }

    /** The account page, for the subscription. */
    fun open(context: Context) {
        if (site.isNotEmpty()) runCatching { context.startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(site)).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)) }
    }

    /** Turns the code the browser came back with into a session. Only the app that asked can. */
    fun finish(code: String) {
        val at = prefs.getString("signingInAt", "") ?: ""
        val verifier = prefs.getString("verifier", "") ?: ""
        prefs.edit().remove("verifier").remove("signingInAt").apply()
        if (at.isEmpty() || verifier.isEmpty() || code.length !in 8..100) return
        worker.execute {
            try {
                val body = JSONObject().put("code", code).put("verifier", verifier).toString().toRequestBody("application/json".toMediaType())
                Relay.http.newCall(Request.Builder().url("$at/v1/app/session").post(body).build()).execute().use { r ->
                    if (r.code != 200) return@execute
                    val j = JSONObject(r.body?.string() ?: "")
                    prefs.edit().putString("session", j.getString("session")).putString("signedIn", at).putString("email", j.optString("email")).remove("token").remove("until").apply()
                    if (site == at) {
                        email = j.optString("email")
                        problem = ""
                        // Says at once whether there is a subscription.
                        token(at, if (at.startsWith("http://")) "ws://" else "wss://")
                    }
                }
            } catch (e: Exception) {
                // Still signed out; the home screen keeps saying so.
            }
        }
    }

    fun signOut() {
        val at = prefs.getString("signedIn", "") ?: ""
        val session = prefs.getString("session", "") ?: ""
        forget()
        if (site.isNotEmpty()) problem = "signed-out"
        if (at.isEmpty() || session.isEmpty()) return
        worker.execute {
            runCatching {
                Relay.http.newCall(Request.Builder().url("$at/v1/app/logout").header("Authorization", "Bearer $session").post(ByteArray(0).toRequestBody()).build()).execute().close()
            }
        }
    }

    /** What a session or pairing says when the relay did not take this phone. */
    fun text(why: String) = when (why) {
        "signed-out", "missing" -> "Sign-in required."
        "no-subscription", "expired" -> "No subscription."
        "invalid" -> "Relay rejected the account."
        else -> "Account server unreachable."
    }
}

/** Where the browser lands after signing in: karst://account?code=… */
class AccountReturn : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        intent?.data?.takeIf { it.scheme == "karst" && it.host == "account" }?.getQueryParameter("code")?.let { Account.finish(it) }
        // Karst comes to the front as it was; a session that is open stays open.
        if (isTaskRoot) startActivity(Intent(this, MainActivity::class.java))
        finish()
    }
}
