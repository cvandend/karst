package net.zorglub.karst

import android.annotation.SuppressLint
import android.net.http.SslError
import android.view.ViewGroup
import android.webkit.HttpAuthHandler
import android.webkit.SslErrorHandler
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import androidx.webkit.ProxyConfig
import androidx.webkit.ProxyController
import androidx.webkit.WebViewFeature

/** A website that asks for a name and a password of its own. */
private class Login(val handler: HttpAuthHandler, val site: String)

/** A secure service whose certificate this phone cannot check, as home devices often have. */
private class Doubt(val handler: SslErrorHandler, val site: String)

/**
 * A service of a computer, on screen: a page whose every request goes through the tunnel to
 * that computer, which fetches it on its own network.
 */
@SuppressLint("SetJavaScriptEnabled")
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ServiceScreen(host: Host, service: Service, store: Store, locked: Boolean, onExit: () -> Unit) {
    val context = LocalContext.current
    var phase by remember { mutableStateOf(TunnelKeeper.Phase.CONNECTING) }
    var problem by remember { mutableStateOf<String?>(null) }
    var stood by remember { mutableStateOf(false) }
    // The page's browser has been told to send everything through the proxy.
    var ready by remember { mutableStateOf(false) }
    var loaded by remember { mutableStateOf(false) }
    var progress by remember { mutableIntStateOf(0) }
    var canGoBack by remember { mutableStateOf(false) }
    var login by remember { mutableStateOf<Login?>(null) }
    var doubt by remember { mutableStateOf<Doubt?>(null) }
    val supported = remember { WebViewFeature.isFeatureSupported(WebViewFeature.PROXY_OVERRIDE) }
    // A page's "Choose file": the phone's own picker answers it.
    val choosing = remember { arrayOfNulls<android.webkit.ValueCallback<Array<android.net.Uri>>>(1) }
    val chooser = androidx.activity.compose.rememberLauncherForActivityResult(androidx.activity.result.contract.ActivityResultContracts.StartActivityForResult()) { result ->
        choosing[0]?.onReceiveValue(WebChromeClient.FileChooserParams.parseResult(result.resultCode, result.data))
        choosing[0] = null
    }
    // The services whose certificate the person accepted for this page.
    val accepted = remember { java.util.concurrent.ConcurrentHashMap.newKeySet<String>() }
    var fetched by remember { mutableStateOf<PageDownload.State?>(null) }

    val keeper = remember {
        var k: TunnelKeeper? = null
        k = TunnelKeeper(context.applicationContext, host) {
            k?.let { phase = it.phase; problem = it.problem; stood = it.stood }
        }
        k
    }
    val proxy = remember { Proxy({ store.services(host.id) }, { keeper.current(it) }) }
    val download = remember {
        var d: PageDownload? = null
        d = PageDownload(context, proxy, { accepted }) { fetched = d?.state }
        d
    }
    val started = remember { booleanArrayOf(false) }
    val cleared = remember { booleanArrayOf(false) }
    val web = remember {
        WebView(context).apply {
            // A view without a size of its own tells the page its window is 0 high: pages laid out
            // by the window's height (100vh) then show nothing.
            layoutParams = ViewGroup.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)
            settings.javaScriptEnabled = true
            settings.domStorageEnabled = true
            settings.allowFileAccess = false
            settings.allowContentAccess = false
            settings.setSupportMultipleWindows(false)
            settings.builtInZoomControls = true
            settings.displayZoomControls = false
            settings.useWideViewPort = true
            settings.loadWithOverviewMode = true
            setBackgroundColor(android.graphics.Color.WHITE)
            webViewClient = object : WebViewClient() {
                override fun onReceivedHttpAuthRequest(view: WebView, handler: HttpAuthHandler, site: String?, realm: String?) {
                    // The proxy's own question is answered at once, and only that one.
                    if (realm == proxy.realm) handler.proceed(proxy.user, proxy.secret) else login = Login(handler, site ?: "")
                }

                override fun onReceivedSslError(view: WebView, handler: SslErrorHandler, error: SslError) {
                    // Only for a listed service may the person decide. Anything else is refused.
                    val at = serviceTarget(error.url ?: "")
                    if (at != null && store.services(host.id).any { it.target == at }) doubt = Doubt(handler, at.first) else handler.cancel()
                }

                // Links stay in this page. What is not a web address is left alone.
                override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean =
                    request.url.scheme?.lowercase() !in listOf("http", "https")

                override fun onPageFinished(view: WebView, url: String?) {
                    // The proxy's own first page is done: the password is known, now the service.
                    if (url == proxy.first && !started[0]) {
                        started[0] = true
                        view.loadUrl(service.url)
                    } else if (url != proxy.first && !cleared[0]) {
                        // The first page is not one to go back to.
                        cleared[0] = true
                        view.clearHistory()
                        canGoBack = view.canGoBack()
                    }
                }

                override fun doUpdateVisitedHistory(view: WebView, url: String?, isReload: Boolean) {
                    canGoBack = cleared[0] && view.canGoBack()
                }
            }
            setDownloadListener { url, userAgent, disposition, mime, _ -> download.start(url, userAgent, disposition, mime, this.url) }
            webChromeClient = object : WebChromeClient() {
                override fun onProgressChanged(view: WebView, now: Int) {
                    progress = now
                }

                override fun onShowFileChooser(view: WebView, answer: android.webkit.ValueCallback<Array<android.net.Uri>>, params: FileChooserParams): Boolean {
                    // A question still open is answered with nothing: the page may only ask one at a time.
                    choosing[0]?.onReceiveValue(null)
                    choosing[0] = answer
                    return try {
                        chooser.launch(params.createIntent())
                        true
                    } catch (e: Exception) {
                        choosing[0] = null
                        false
                    }
                }
            }
        }
    }

    DisposableEffect(Unit) {
        val onMain = ContextCompat.getMainExecutor(context)
        if (supported) {
            proxy.start()
            keeper.start()
            // No way round the proxy: not for this phone's own address, and not when the proxy fails.
            val config = ProxyConfig.Builder().addProxyRule("http://127.0.0.1:${proxy.port}").removeImplicitRules().build()
            ProxyController.getInstance().setProxyOverride(config, onMain) { ready = true }
        }
        onDispose {
            login?.handler?.cancel()
            doubt?.handler?.cancel()
            choosing[0]?.onReceiveValue(null)
            choosing[0] = null
            download.cancel()
            web.stopLoading()
            (web.parent as? ViewGroup)?.removeView(web)
            web.destroy()
            if (supported) ProxyController.getInstance().clearProxyOverride(onMain) {}
            proxy.close()
            keeper.close()
        }
    }
    LaunchedEffect(ready, phase) {
        if (ready && phase == TunnelKeeper.Phase.CONNECTED && !loaded) {
            loaded = true
            web.loadUrl(proxy.first)
        }
    }
    // Full screen: the bar and the phone's own bars make room for the page. An icon in the
    // top right corner brings them back.
    var full by remember { mutableStateOf(false) }
    val window = remember { generateSequence(context) { (it as? android.content.ContextWrapper)?.baseContext }.filterIsInstance<android.app.Activity>().firstOrNull()?.window }
    DisposableEffect(full) {
        val bars = window?.let { androidx.core.view.WindowCompat.getInsetsController(it, it.decorView) }
        if (full) {
            bars?.systemBarsBehavior = androidx.core.view.WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            bars?.hide(androidx.core.view.WindowInsetsCompat.Type.systemBars())
        }
        onDispose { if (full) bars?.show(androidx.core.view.WindowInsetsCompat.Type.systemBars()) }
    }
    BackHandler(enabled = !locked) { if (canGoBack) web.goBack() else if (full) full = false else onExit() }

    Box(Modifier.fillMaxSize().background(Bar).safeDrawingPadding()) {
    Column(Modifier.fillMaxSize()) {
        if (!full) Row(Modifier.fillMaxWidth().height(52.dp), verticalAlignment = Alignment.CenterVertically) {
            IconButton(onClick = onExit) { Icon(KarstIcons.Close, "Close", tint = Color.White) }
            Column(Modifier.weight(1f).padding(horizontal = 4.dp)) {
                Text(service.name, color = Color.White, fontSize = 16.sp, fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = TextOverflow.Ellipsis)
                Text(host.name, color = StoneLight, fontSize = 12.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
            }
            IconButton(enabled = canGoBack, onClick = { web.goBack() }) { Icon(KarstIcons.ArrowLeft, "Back", tint = if (canGoBack) Color.White else BarOff) }
            IconButton(enabled = loaded, onClick = { web.reload() }) { Icon(KarstIcons.Restart, "Reload", tint = if (loaded) Color.White else BarOff) }
            IconButton(enabled = loaded, onClick = { full = true }) { Icon(KarstIcons.FullScreen, "Full screen", tint = if (loaded) Color.White else BarOff) }
        }
        Box(Modifier.fillMaxWidth().height(2.dp)) {
            if (loaded && progress in 1..99) Box(Modifier.fillMaxWidth(progress / 100f).fillMaxHeight().background(Accent))
        }
        // A tunnel that broke under a page that is on screen: said in one line above the page.
        if (loaded && phase != TunnelKeeper.Phase.CONNECTED) {
            Row(Modifier.fillMaxWidth().background(BarPanel).padding(start = 16.dp, end = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                Text(
                    if (phase == TunnelKeeper.Phase.CONNECTING) "Connection lost. Reconnecting…" else problem ?: Tunnel.LOST,
                    color = Color.White, fontSize = 14.sp, modifier = Modifier.weight(1f).padding(vertical = 12.dp),
                )
                if (phase == TunnelKeeper.Phase.FAILED) TextButton(onClick = { keeper.retry() }) { Text("Retry") }
            }
        }
        // A file on its way to the phone's Downloads, or what became of it.
        fetched?.let { f ->
            Row(Modifier.fillMaxWidth().background(BarPanel).padding(start = 16.dp, end = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                Text(
                    when {
                        f.problem != null -> "${f.problem} ${f.name}".trim()
                        f.done -> "Saved to Downloads: ${f.name}"
                        f.percent >= 0 -> "Downloading ${f.name}, ${f.percent}%"
                        else -> "Downloading ${f.name}…"
                    },
                    color = Color.White, fontSize = 14.sp, maxLines = 2, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f).padding(vertical = 12.dp),
                )
                if (f.done && f.problem == null) {
                    TextButton(onClick = {
                        runCatching { context.startActivity(android.content.Intent(android.app.DownloadManager.ACTION_VIEW_DOWNLOADS).addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK)) }
                    }) { Text("Show") }
                }
                IconButton(onClick = { download.cancel() }) { Icon(KarstIcons.Close, if (f.done) "Dismiss" else "Cancel download", tint = Color.White) }
            }
        }
        Box(Modifier.weight(1f).fillMaxWidth().background(Stone), contentAlignment = Alignment.Center) {
            if (loaded && !locked) {
                AndroidView(factory = { (web.parent as? ViewGroup)?.removeView(web); web }, modifier = Modifier.fillMaxSize())
            } else if (!supported) {
                Text("WebView update required.", color = StoneLight, fontSize = 16.sp)
            } else if (!loaded && phase == TunnelKeeper.Phase.FAILED) {
                Column(horizontalAlignment = Alignment.CenterHorizontally) {
                    Text(problem ?: Tunnel.LOST, color = Color.White, fontSize = 16.sp)
                    OutlinedButton(onClick = { keeper.retry() }, modifier = Modifier.padding(top = 16.dp)) { Text("Retry") }
                }
            } else if (!loaded) {
                Column(horizontalAlignment = Alignment.CenterHorizontally) {
                    CircularProgressIndicator(Modifier.size(32.dp), strokeWidth = 3.dp)
                    Text("Connecting…", color = StoneLight, fontSize = 16.sp, modifier = Modifier.padding(top = 16.dp))
                }
            }
        }
    }
        if (full) Box(
            Modifier.align(Alignment.TopEnd).padding(6.dp).size(40.dp)
                .background(Color.Black.copy(alpha = 0.55f), RoundedCornerShape(20.dp))
                .semantics { role = Role.Button }
                .clickable { full = false },
            contentAlignment = Alignment.Center,
        ) {
            Icon(KarstIcons.LeaveFullScreen, "Leave full screen", tint = Color.White, modifier = Modifier.size(22.dp))
        }
    }

    doubt?.let { d ->
        AlertDialog(
            onDismissRequest = { d.handler.cancel(); doubt = null },
            title = { Text("Certificate not trusted") },
            text = { Text("${d.site} cannot be verified. Open anyway?") },
            confirmButton = { TextButton(onClick = { accepted.add(d.site); d.handler.proceed(); doubt = null }) { Text("Open") } },
            dismissButton = { TextButton(onClick = { d.handler.cancel(); doubt = null }) { Text("Cancel") } },
        )
    }
    login?.let { l ->
        var name by remember(l) { mutableStateOf("") }
        var password by remember(l) { mutableStateOf("") }
        ModalBottomSheet(onDismissRequest = { l.handler.cancel(); login = null }, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
            Column(Modifier.fillMaxWidth().padding(horizontal = 24.dp).padding(bottom = 28.dp)) {
                Text("Sign in", fontSize = 22.sp, fontWeight = FontWeight.SemiBold)
                Text(l.site, fontSize = 15.sp, color = StoneLight, modifier = Modifier.padding(top = 4.dp, bottom = 12.dp))
                OutlinedTextField(name, { name = it }, label = { Text("User") }, singleLine = true, modifier = Modifier.fillMaxWidth())
                OutlinedTextField(
                    password, { password = it }, label = { Text("Password") }, singleLine = true,
                    visualTransformation = PasswordVisualTransformation(), keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password),
                    modifier = Modifier.fillMaxWidth().padding(top = 8.dp),
                )
                Row(Modifier.fillMaxWidth().padding(top = 16.dp), horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                    OutlinedButton(onClick = { l.handler.cancel(); login = null }) { Text("Cancel") }
                    Button(enabled = name.isNotEmpty(), onClick = { l.handler.proceed(name, password); login = null }) { Text("Sign in") }
                }
            }
        }
    }
}
