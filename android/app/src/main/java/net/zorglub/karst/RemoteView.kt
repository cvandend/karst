package net.zorglub.karst

import android.content.Context
import android.opengl.GLES20
import android.os.Handler
import android.os.HandlerThread
import android.text.InputType
import android.view.HapticFeedbackConstants
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.ViewConfiguration
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import org.json.JSONObject
import org.webrtc.EglBase
import org.webrtc.GlRectDrawer
import org.webrtc.GlTextureFrameBuffer
import org.webrtc.RendererCommon
import org.webrtc.VideoFrame
import org.webrtc.VideoFrameDrawer
import org.webrtc.VideoSink
import java.util.concurrent.CountDownLatch
import kotlin.math.abs
import kotlin.math.hypot
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

object Vk {
    const val BACK = 0x08; const val TAB = 0x09; const val ENTER = 0x0D; const val SHIFT = 0x10; const val CTRL = 0x11
    const val ALT = 0x12; const val PAUSE = 0x13; const val ESC = 0x1B; const val PGUP = 0x21; const val PGDN = 0x22
    const val END = 0x23; const val HOME = 0x24; const val LEFT = 0x25; const val UP = 0x26; const val RIGHT = 0x27
    const val DOWN = 0x28; const val PRTSC = 0x2C; const val INS = 0x2D; const val DEL = 0x2E; const val WIN = 0x5B
    const val F1 = 0x70; const val SCRLK = 0x91
}

/**
 * Shows the computer's screen and turns touches and typing into mouse and keyboard messages.
 *
 * The picture is drawn at the computer's own resolution; zooming and panning only change which
 * part of it is drawn, so they cost no bandwidth.
 */
class RemoteView(context: Context) : SurfaceView(context), SurfaceHolder.Callback, VideoSink {
    var send: (JSONObject) -> Unit = {}
    var touchMode = false
    var onModifiers: (Set<Int>) -> Unit = {}
    var onDisplay: (Boolean) -> Unit = {}
    /** Where to draw the pointer, in this view's pixels, and its shape (0 arrow, 1 text, 2 hand, 3 none). */
    var onPointer: (Float, Float, Int) -> Unit = { _, _, _ -> }

    private val density = resources.displayMetrics.density
    private val slop = ViewConfiguration.get(context).scaledTouchSlop.toFloat()
    private val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as InputMethodManager

    init {
        holder.addCallback(this)
        isFocusable = true
        isFocusableInTouchMode = true
        keepScreenOn = true
    }

    // ── Drawing ───────────────────────────────────────────────────────────────

    private val thread = HandlerThread("karst-render").apply { start() }
    private val render = Handler(thread.looper)
    private var egl: EglBase? = null
    private var drawer: GlRectDrawer? = null
    private var frameDrawer: VideoFrameDrawer? = null
    private var copy: GlTextureFrameBuffer? = null
    private var copyW = 0
    private var copyH = 0

    @Volatile private var viewW = 0
    @Volatile private var viewH = 0
    /** The size of the computer's screen. The picture is drawn to this size, whatever size it is sent in. */
    @Volatile private var videoW = 0
    @Volatile private var videoH = 0
    @Volatile private var screenKnown = false
    @Volatile private var scale = 1f
    @Volatile private var tx = 0f
    @Volatile private var ty = 0f

    override fun surfaceCreated(h: SurfaceHolder) {
        render.post {
            val e = EglBase.create(Rtc.egl.eglBaseContext, EglBase.CONFIG_PLAIN)
            e.createSurface(h.surface)
            e.makeCurrent()
            egl = e
            drawer = GlRectDrawer()
            frameDrawer = VideoFrameDrawer()
            draw()
        }
    }

    override fun surfaceChanged(h: SurfaceHolder, format: Int, width: Int, height: Int) {
        // After turning the phone, a picture that filled the screen fills it again.
        val wasFit = viewW == 0 || scale <= fitScale() * 1.01f
        viewW = width
        viewH = height
        if (wasFit) fit() else { clamp(); keepPointerVisible() }
        redraw()
    }

    override fun surfaceDestroyed(h: SurfaceHolder) {
        val done = CountDownLatch(1)
        render.post {
            copy?.release(); copy = null
            copyW = 0
            drawer?.release(); drawer = null
            frameDrawer?.release(); frameDrawer = null
            egl?.release(); egl = null
            done.countDown()
        }
        done.await()
    }

    // The newest picture that is not drawn yet. The decoder hands over its next picture only when
    // it has the previous one back, so a picture that a newer one overtakes goes back undrawn.
    private val waiting = java.util.concurrent.atomic.AtomicReference<VideoFrame?>()
    // Drawing waits for the screen each time. A moving finger asks for it far more often than
    // the screen shows, so one request stands for all that came while it waited its turn.
    private val asked = java.util.concurrent.atomic.AtomicBoolean()

    override fun onFrame(frame: VideoFrame) {
        frame.retain()
        waiting.getAndSet(frame)?.release()
        render.post {
            val frame = waiting.getAndSet(null) ?: return@post
            val (w, h) = frame.rotatedWidth to frame.rotatedHeight
            if (egl != null) {
                // The frame is copied into a texture of our own and given back at once: the
                // decoder only delivers the next frame when it has the previous one back.
                val fb = copy ?: GlTextureFrameBuffer(GLES20.GL_RGBA).also { copy = it }
                fb.setSize(w, h)
                GLES20.glBindFramebuffer(GLES20.GL_FRAMEBUFFER, fb.frameBufferId)
                frameDrawer?.drawFrame(frame, drawer, null, 0, 0, w, h)
                GLES20.glBindFramebuffer(GLES20.GL_FRAMEBUFFER, 0)
                copyW = w; copyH = h
            }
            frame.release()
            // The picture may be sent smaller than the screen is; positions are in the screen's
            // own pixels, which the computer reports. Only without that report the picture's
            // size has to do.
            if (!screenKnown && (w != videoW || h != videoH)) post { if (!screenKnown) { videoW = w; videoH = h; fit() } }
            asked.set(false)
            draw()
        }
    }

    fun release() {
        thread.quitSafely()
        waiting.getAndSet(null)?.release()
    }

    private fun redraw() {
        onPointer(tx + px * scale, ty + py * scale, if (videoW == 0) 3 else kind)
        if (asked.compareAndSet(false, true)) render.post { if (asked.getAndSet(false)) draw() }
    }

    private fun draw() {
        val e = egl ?: return
        GLES20.glViewport(0, 0, viewW, viewH)
        GLES20.glClearColor(0f, 0f, 0f, 1f)
        GLES20.glClear(GLES20.GL_COLOR_BUFFER_BIT)
        val fb = copy
        val (vw, vh, s) = Triple(videoW, videoH, scale)
        if (fb != null && vw > 0 && copyW > 0) {
            // Only the visible part of the picture is drawn, from the full-size copy.
            val left = tx
            val top = ty
            val visL = max(0f, left); val visT = max(0f, top)
            val visR = min(viewW.toFloat(), left + vw * s); val visB = min(viewH.toFloat(), top + vh * s)
            if (visR > visL && visB > visT) {
                val cx = (visL - left) / s; val cy = (visT - top) / s
                val cw = (visR - visL) / s; val ch = (visB - visT) / s
                // Texture coordinates run from the bottom up.
                val m = android.graphics.Matrix()
                m.preTranslate(cx / vw, (vh - (cy + ch)) / vh)
                m.preScale(cw / vw, ch / vh)
                val x = visL.roundToInt(); val w = (visR - visL).roundToInt()
                val h = (visB - visT).roundToInt()
                drawer?.drawRgb(fb.textureId, RendererCommon.convertMatrixFromAndroidGraphicsMatrix(m), copyW, copyH, x, viewH - (visT.roundToInt() + h), w, h)
            }
        }
        e.swapBuffers()
    }

    // ── Zoom and pan ──────────────────────────────────────────────────────────

    private fun fitScale() = if (videoW == 0 || viewW == 0) 1f else min(viewW / videoW.toFloat(), viewH / videoH.toFloat())
    private fun maxScale() = max(fitScale() * 2f, 4f)

    fun fit() {
        scale = fitScale()
        clamp()
        redraw()
    }

    private fun clamp() {
        val cw = videoW * scale
        val ch = videoH * scale
        tx = if (cw <= viewW) (viewW - cw) / 2 else tx.coerceIn(viewW - cw, 0f)
        ty = if (ch <= viewH) (viewH - ch) / 2 else ty.coerceIn(viewH - ch, 0f)
    }

    private fun keepPointerVisible() {
        // The pointer stays around the middle and the picture slides under it; only where
        // the picture ends does the pointer travel on to the edge.
        val mx = viewW * 0.4f
        val my = viewH * 0.4f
        val x = tx + px * scale
        val y = ty + py * scale
        if (x < mx) tx += mx - x else if (x > viewW - mx) tx -= x - (viewW - mx)
        if (y < my) ty += my - y else if (y > viewH - my) ty -= y - (viewH - my)
        clamp()
    }

    // ── Mouse ─────────────────────────────────────────────────────────────────

    private var px = 0f
    private var py = 0f
    private var kind = 0
    /** When the pointer was last moved from here; reports from the computer older than that are stale. */
    private var movedAt = 0L
    /** Counts the moves sent to the computer, which names the last one it saw in its reports. */
    private var moveCount = 0L
    private var fingerDown = false
    private var startPx = 0f; private var startPy = 0f
    private var downX = 0f; private var downY = 0f; private var downTime = 0L
    private var lastX = 0f; private var lastY = 0f
    private var moved = false
    private var consumed = false
    private var multi = false
    private var holding = false
    private var lastTapTime = 0L; private var lastTapX = 0f; private var lastTapY = 0f
    private var twoMode = 0 // 0 undecided, 1 zoom, 2 scroll
    private var span0 = 0f; private var lastSpan = 0f
    private var cx0 = 0f; private var cy0 = 0f; private var lastCx = 0f; private var lastCy = 0f
    private var wheelX = 0f; private var wheelY = 0f

    private val longPress = Runnable {
        consumed = true
        if (touchMode) pointerToView(downX, downY)
        click("r")
        performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
    }

    /** Messages from the computer: where its pointer is. */
    fun onHostMessage(msg: JSONObject) {
        if (msg.optString("t") == "scr") {
            onDisplay(msg.optBoolean("display", true))
            val (w, h) = msg.optInt("w") to msg.optInt("h")
            if (w > 0 && h > 0 && (w != videoW || h != videoH || !screenKnown)) {
                // Another resolution: the zoom starts again from the whole screen.
                val same = w == videoW && h == videoH
                screenKnown = true
                videoW = w; videoH = h
                if (!same) fit()
            }
        }
        if (msg.optString("t") == "cur") {
            kind = msg.optInt("k")
            // The phone leads: while a finger moves the pointer, and shortly after, the
            // computer's reports are behind and would pull the pointer back.
            // Each report says which of the phone's moves the computer had seen when it was
            // made. One from before the latest move is old news that was held up on the way;
            // following it would walk the pointer back along where it has been.
            val current = if (msg.has("n")) msg.optLong("n") >= moveCount else android.os.SystemClock.uptimeMillis() - movedAt > 600
            if (!fingerDown && current) {
                px = msg.optInt("x").toFloat()
                py = msg.optInt("y").toFloat()
            }
            redraw()
        }
    }

    private fun sendMove() {
        movedAt = android.os.SystemClock.uptimeMillis()
        moveCount++
        send(JSONObject().put("t", "mv").put("x", px.roundToInt()).put("y", py.roundToInt()).put("n", moveCount))
    }

    private fun button(b: String, down: Boolean) {
        // A click lands where the phone shows the pointer, also when the computer has it
        // somewhere else (after its sign-in screen came up, for one).
        if (down) sendMove()
        send(JSONObject().put("t", "btn").put("b", b).put("d", down))
    }

    private fun click(b: String) {
        button(b, true)
        button(b, false)
        resetText()
    }

    private fun pointerToView(x: Float, y: Float) {
        if (videoW == 0) return
        px = ((x - tx) / scale).coerceIn(0f, videoW - 1f)
        py = ((y - ty) / scale).coerceIn(0f, videoH - 1f)
        sendMove()
        redraw()
    }

    override fun onTouchEvent(e: MotionEvent): Boolean {
        when (e.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                fingerDown = true
                downX = e.x; downY = e.y; lastX = e.x; lastY = e.y; downTime = e.eventTime
                moved = false; consumed = false; multi = false
                startPx = px; startPy = py
                holding = e.eventTime - lastTapTime < 300 && hypot(e.x - lastTapX, e.y - lastTapY) < slop * 4
                if (holding) {
                    // Double-tap and hold: the left button stays down while the finger moves.
                    if (touchMode) pointerToView(e.x, e.y)
                    button("l", true)
                } else {
                    postDelayed(longPress, 500)
                }
            }
            MotionEvent.ACTION_POINTER_DOWN -> {
                removeCallbacks(longPress)
                if (holding) { button("l", false); holding = false }
                if (!multi) {
                    // The first finger of a pinch may have dragged the pointer a little: put it back.
                    if (moved && !touchMode && (px != startPx || py != startPy)) {
                        px = startPx; py = startPy
                        sendMove()
                        redraw()
                    }
                    multi = true
                    twoMode = 0
                    span0 = span(e); lastSpan = span0
                    cx0 = (e.getX(0) + e.getX(1)) / 2; cy0 = (e.getY(0) + e.getY(1)) / 2
                    lastCx = cx0; lastCy = cy0
                    wheelX = 0f; wheelY = 0f
                }
            }
            MotionEvent.ACTION_MOVE -> if (e.pointerCount >= 2) twoFingers(e) else if (!multi) oneFinger(e)
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                removeCallbacks(longPress)
                fingerDown = false
                val up = e.actionMasked == MotionEvent.ACTION_UP
                if (holding) {
                    button("l", false)
                    holding = false
                    lastTapTime = 0
                    resetText()
                } else if (multi) {
                    if (up && twoMode == 0 && e.eventTime - downTime < 350) click("r")
                } else if (up && !moved && !consumed) {
                    if (touchMode) pointerToView(downX, downY)
                    click("l")
                    lastTapTime = e.eventTime; lastTapX = e.x; lastTapY = e.y
                }
            }
        }
        return true
    }

    private fun oneFinger(e: MotionEvent) {
        if (!moved && hypot(e.x - downX, e.y - downY) > slop) {
            moved = true
            removeCallbacks(longPress)
            lastX = e.x; lastY = e.y
        }
        if (!moved || consumed) return
        val dx = e.x - lastX
        val dy = e.y - lastY
        lastX = e.x; lastY = e.y
        if (touchMode && holding) {
            pointerToView(e.x, e.y)
        } else if (touchMode) {
            tx += dx; ty += dy
            clamp()
        } else if (videoW > 0) {
            // Touchpad: the pointer travels as far on the phone's screen as the finger does.
            px = (px + dx / scale).coerceIn(0f, videoW - 1f)
            py = (py + dy / scale).coerceIn(0f, videoH - 1f)
            sendMove()
            keepPointerVisible()
        }
        redraw()
    }

    private fun span(e: MotionEvent) = hypot(e.getX(0) - e.getX(1), e.getY(0) - e.getY(1))

    private fun twoFingers(e: MotionEvent) {
        val s = span(e)
        val cx = (e.getX(0) + e.getX(1)) / 2
        val cy = (e.getY(0) + e.getY(1)) / 2
        if (twoMode == 0) {
            // A pinch with one finger resting also moves the middle between the fingers, by
            // half of what the fingers come apart. So it is the larger of the two that decides,
            // and a pinch is taken for a pinch wherever on the screen it is made.
            val apart = abs(s - span0)
            val along = hypot(cx - cx0, cy - cy0)
            if (apart > slop || along > slop) twoMode = if (apart >= along * 0.8f) 1 else 2
        }
        if (twoMode == 1 && lastSpan > 0) {
            val next = (scale * s / lastSpan).coerceIn(fitScale(), maxScale())
            tx = cx - (lastCx - tx) * (next / scale)
            ty = cy - (lastCy - ty) * (next / scale)
            scale = next
            clamp()
            redraw()
        } else if (twoMode == 2) {
            // The content follows the fingers. One wheel notch is 120 units.
            wheelY += (cy - lastCy) / density * 3f
            wheelX -= (cx - lastCx) / density * 3f
            val dy = wheelY.toInt() / 30 * 30
            val dx = wheelX.toInt() / 30 * 30
            if (dy != 0 || dx != 0) {
                wheelY -= dy; wheelX -= dx
                send(JSONObject().put("t", "whl").put("dy", dy).put("dx", dx))
            }
        }
        lastSpan = s; lastCx = cx; lastCy = cy
    }

    // ── Keyboard ──────────────────────────────────────────────────────────────

    private val latched = LinkedHashSet<Int>()
    private var conn: Conn? = null

    fun showKeyboard() {
        requestFocus()
        imm.showSoftInput(this, 0)
    }

    fun hideKeyboard() {
        imm.hideSoftInputFromWindow(windowToken, 0)
    }

    /** Shift, Ctrl, Alt and Win wait for the next key. Tapping one twice sends it on its own. */
    fun toggleModifier(vk: Int) {
        if (latched.remove(vk)) {
            if (vk == Vk.WIN || vk == Vk.ALT) { key(vk, true); key(vk, false) }
        } else {
            latched.add(vk)
            // The keyboard must start a fresh word, so that the next letter comes alone.
            resetText()
        }
        onModifiers(latched.toSet())
    }

    fun pressKey(vk: Int) {
        val mods = latched.toList()
        mods.forEach { key(it, true) }
        key(vk, true)
        key(vk, false)
        mods.reversed().forEach { key(it, false) }
        if (mods.isNotEmpty()) {
            latched.clear()
            onModifiers(emptySet())
        }
        resetText()
    }

    /** Presses keys together, as in Ctrl+C: all down in order, then up the other way round. */
    fun pressCombo(vararg vks: Int) {
        vks.forEach { key(it, true) }
        vks.reversed().forEach { key(it, false) }
        resetText()
    }

    /** Asks the computer to do something itself: "lock" or "restart". */
    /** Session settings for the computer: picture quality, wallpaper, resolution. */
    fun setting(change: JSONObject.() -> Unit) {
        send(JSONObject().put("t", "set").apply(change))
    }

    fun action(name: String) {
        send(JSONObject().put("t", "act").put("a", name))
    }

    private fun key(vk: Int, down: Boolean) {
        send(JSONObject().put("t", "key").put("vk", vk).put("d", down))
    }

    private fun resetText() {
        val c = conn ?: return
        if (c.sent.isEmpty() && c.editable.isNullOrEmpty()) return
        imm.restartInput(this)
    }

    private fun typed(text: String) {
        if (latched.isEmpty()) {
            send(JSONObject().put("t", "txt").put("s", text))
            return
        }
        // With Ctrl, Alt or Win waiting, the first character is sent as a key, as in Ctrl+C.
        val c = text.first()
        val vk = when {
            c.isLetter() && c.code < 128 -> c.uppercaseChar().code
            c.isDigit() -> c.code
            c == ' ' -> 0x20
            else -> 0
        }
        if (vk != 0) pressKey(vk) else { latched.clear(); onModifiers(emptySet()); send(JSONObject().put("t", "txt").put("s", text.take(1))) }
        if (text.length > 1) send(JSONObject().put("t", "txt").put("s", text.drop(1)))
    }

    override fun onCheckIsTextEditor() = true

    override fun onCreateInputConnection(out: EditorInfo): InputConnection {
        // A normal text field: the keyboard may predict words, and a word picked from its
        // suggestions replaces what was typed so far.
        out.inputType = InputType.TYPE_CLASS_TEXT
        out.imeOptions = EditorInfo.IME_ACTION_NONE or EditorInfo.IME_FLAG_NO_EXTRACT_UI or EditorInfo.IME_FLAG_NO_FULLSCREEN
        // The keyboard is told where the cursor starts. Left unsaid, some keyboards
        // (SwiftKey for one) take the field for broken and stop typing into it.
        out.initialSelStart = 0
        out.initialSelEnd = 0
        return Conn().also { conn = it }
    }

    /**
     * One conversation with the phone's keyboard. Android may open a new one at any time and
     * keep talking through an old one for a moment, so each keeps its own record of what it
     * has sent: mixing them up sends words nobody typed, or nothing at all.
     */
    private inner class Conn : BaseInputConnection(this@RemoteView, true) {
        /** What the keyboard has typed through this connection and the computer already has. */
        var sent = ""

        /** How many changes the keyboard has announced as belonging together and not yet closed. */
        private var batch = 0
        /** Set when the keyboard asked to be kept up to date with the whole text. */
        private var watching: Int? = null

        private fun extracted() = android.view.inputmethod.ExtractedText().apply {
            val e = editable
            text = e?.toString() ?: ""
            startOffset = 0
            partialStartOffset = -1
            partialEndOffset = -1
            selectionStart = e?.let { android.text.Selection.getSelectionStart(it) } ?: 0
            selectionEnd = e?.let { android.text.Selection.getSelectionEnd(it) } ?: 0
        }

        override fun getExtractedText(request: android.view.inputmethod.ExtractedTextRequest?, flags: Int): android.view.inputmethod.ExtractedText {
            if (flags and InputConnection.GET_EXTRACTED_TEXT_MONITOR != 0) watching = request?.token ?: 0
            return extracted()
        }

        override fun beginBatchEdit(): Boolean {
            batch++
            return true
        }

        override fun endBatchEdit(): Boolean {
            if (batch > 0) batch--
            if (batch == 0) sync()
            return batch > 0
        }

        /**
         * Sends the difference between what was sent before and what the keyboard holds now,
         * and tells the keyboard where the cursor is. A keyboard that predicts words follows
         * the cursor closely; one that is not told loses track and stops typing.
         */
        fun sync() {
            conn = this
            if (batch > 0) return
            editable?.let { e ->
                imm.updateSelection(
                    this@RemoteView, android.text.Selection.getSelectionStart(e), android.text.Selection.getSelectionEnd(e),
                    getComposingSpanStart(e), getComposingSpanEnd(e),
                )
                watching?.let { imm.updateExtractedText(this@RemoteView, it, extracted()) }
            }
            val now = editable?.toString() ?: return
            var p = 0
            while (p < sent.length && p < now.length && sent[p] == now[p]) p++
            if (p > 0 && Character.isHighSurrogate(sent[p - 1])) p--
            val gone = sent.substring(p)
            val added = now.substring(p)
            if (gone.isNotEmpty()) send(JSONObject().put("t", "bs").put("n", gone.codePointCount(0, gone.length)))
            if (added.isNotEmpty()) send(JSONObject().put("t", "txt").put("s", added))
            sent = now
            if (now.contains('\n') || now.length > 300) resetText()
        }

        override fun commitText(text: CharSequence, newCursorPosition: Int): Boolean {
            if (latched.isNotEmpty() && text.isNotEmpty()) {
                typed(text.toString())
                return true
            }
            return super.commitText(text, newCursorPosition).also { sync() }
        }

        override fun setComposingText(text: CharSequence, newCursorPosition: Int): Boolean {
            // Most keyboards hand over a letter as the start of a word, not as finished text.
            // With Ctrl, Alt or Win waiting it is a key all the same, as in Ctrl+C.
            if (latched.isNotEmpty() && text.isNotEmpty()) {
                typed(text.toString())
                imm.restartInput(this@RemoteView)
                return true
            }
            return super.setComposingText(text, newCursorPosition).also { sync() }
        }

        override fun finishComposingText() = super.finishComposingText().also { sync() }

        override fun commitCompletion(text: android.view.inputmethod.CompletionInfo?) = super.commitCompletion(text).also { sync() }

        override fun commitCorrection(info: android.view.inputmethod.CorrectionInfo?) = super.commitCorrection(info).also { sync() }

        override fun setComposingRegion(start: Int, end: Int) = super.setComposingRegion(start, end).also { sync() }

        override fun setSelection(start: Int, end: Int) = super.setSelection(start, end).also { sync() }

        override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
            // Text typed before the last click is unknown to the phone: delete it there anyway.
            val extra = beforeLength - (editable?.length ?: 0)
            val r = super.deleteSurroundingText(beforeLength, afterLength)
            sync()
            if (extra > 0) send(JSONObject().put("t", "bs").put("n", extra))
            return r
        }

        override fun deleteSurroundingTextInCodePoints(beforeLength: Int, afterLength: Int) =
            super.deleteSurroundingTextInCodePoints(beforeLength, afterLength).also { sync() }

        override fun sendKeyEvent(event: KeyEvent): Boolean {
            if (event.action == KeyEvent.ACTION_DOWN) hardwareKey(event)
            return true
        }

        override fun performEditorAction(actionCode: Int): Boolean {
            pressKey(Vk.ENTER)
            return true
        }
    }

    private fun hardwareKey(event: KeyEvent): Boolean {
        val vk = when (event.keyCode) {
            KeyEvent.KEYCODE_DEL -> {
                val text = conn?.editable
                if (latched.isEmpty() && text != null && text.isNotEmpty()) {
                    val start = text.toString().offsetByCodePoints(text.length, -1)
                    text.delete(start, text.length)
                    conn?.sync()
                    return true
                }
                Vk.BACK
            }
            KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> Vk.ENTER
            KeyEvent.KEYCODE_TAB -> Vk.TAB
            KeyEvent.KEYCODE_ESCAPE -> Vk.ESC
            KeyEvent.KEYCODE_FORWARD_DEL -> Vk.DEL
            KeyEvent.KEYCODE_DPAD_LEFT -> Vk.LEFT
            KeyEvent.KEYCODE_DPAD_RIGHT -> Vk.RIGHT
            KeyEvent.KEYCODE_DPAD_UP -> Vk.UP
            KeyEvent.KEYCODE_DPAD_DOWN -> Vk.DOWN
            KeyEvent.KEYCODE_MOVE_HOME -> Vk.HOME
            KeyEvent.KEYCODE_MOVE_END -> Vk.END
            KeyEvent.KEYCODE_PAGE_UP -> Vk.PGUP
            KeyEvent.KEYCODE_PAGE_DOWN -> Vk.PGDN
            else -> {
                val c = event.unicodeChar
                if (c == 0) return false
                typed(String(Character.toChars(c)))
                return true
            }
        }
        pressKey(vk)
        return true
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent): Boolean {
        if (keyCode == KeyEvent.KEYCODE_BACK || event.isSystem) return super.onKeyDown(keyCode, event)
        return hardwareKey(event) || super.onKeyDown(keyCode, event)
    }
}
