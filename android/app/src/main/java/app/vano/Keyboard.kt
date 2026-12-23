package app.vano

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Insets
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.text.InputType
import android.view.*
import android.view.ViewGroup.LayoutParams.*
import android.view.inputmethod.*
import android.widget.*
import kotlin.math.abs

// El editor no conoce el documento remoto. Las conexiones antiguas quedan
// invalidadas al perder foco, cerrar el teclado o cambiar de superficie.
@SuppressLint("ViewConstructor", "ClickableViewAccessibility")
internal class Keyboard(
    context: Context, private val toggleMic: () -> Unit, private val toggleCamera: () -> Unit, private val pan: (Int) -> Unit
) : FrameLayout(context) {
    private val prefs = context.getSharedPreferences("vano", Context.MODE_PRIVATE)
    private val imm = context.getSystemService(InputMethodManager::class.java)
    private val button = ImageButton(context)
    private val bar = LinearLayout(context)
    private var expanded = false
    private var cameraEnabled = false
    private var micEnabled = false
    private var imeHeight = 0
    private var epoch = 0
    private var safe = Insets.NONE
    private val size = dp(48)
    private fun dp(value: Int) = (resources.displayMetrics.density * value).toInt()

    init {
        isFocusableInTouchMode = true
        defaultFocusHighlightEnabled = false
        button.apply {
            contentDescription = context.getString(R.string.keyboard)
            background = GradientDrawable().apply {
                cornerRadius = dp(15).toFloat()
                setColor(context.getColor(R.color.accent))
            }
            setImageResource(R.drawable.keyboard)
            setColorFilter(context.getColor(R.color.onAccent))
            setOnClickListener {
                this@Keyboard.requestFocus()
                imm.restartInput(this@Keyboard)
                imm.showSoftInput(this@Keyboard, 0)
            }
            var dx = 0f
            var dy = 0f
            var moved = false
            val slop = ViewConfiguration.get(context).scaledTouchSlop
            setOnTouchListener { v, e ->
                when (e.actionMasked) {
                    MotionEvent.ACTION_DOWN -> {
                        dx = e.rawX - v.x
                        dy = e.rawY - v.y
                        moved = false
                    }
                    MotionEvent.ACTION_MOVE -> {
                        if (abs(e.rawX - dx - v.x) > slop || abs(e.rawY - dy - v.y) > slop) moved = true
                        if (moved) {
                            v.x = safeX(e.rawX - dx)
                            v.y = safeY(e.rawY - dy)
                        }
                    }
                    MotionEvent.ACTION_UP -> {
                        if (!moved) v.performClick()
                        else {
                            prefs.edit().putBoolean("right", v.x + size / 2 > this@Keyboard.width / 2)
                                .putFloat("y", v.y / maxOf(1, this@Keyboard.height - size)).apply()
                            position()
                        }
                    }
                    MotionEvent.ACTION_CANCEL -> position()
                }
                true
            }
        }
        addView(button, LayoutParams(size, size))
        bar.orientation = LinearLayout.VERTICAL
        bar.setBackgroundColor(context.getColor(R.color.panel))
        addView(bar, LayoutParams(MATCH_PARENT, WRAP_CONTENT, Gravity.BOTTOM))
        setOnApplyWindowInsetsListener { _, insets ->
            safe = insets.getInsets(WindowInsets.Type.systemGestures() or WindowInsets.Type.displayCutout())
            val h = insets.getInsets(WindowInsets.Type.ime()).bottom
            if (h == 0 && imeHeight > 0) {
                cancel()
                expanded = false
                (parent as? View)?.requestFocus()
            }
            imeHeight = h
            if (h > 0 && !hasFocus()) post { restart() }
            position()
            insets
        }
    }

    fun cancel() {
        epoch++
        Core.cancel()
        for (row in 0 until bar.childCount) {
            val group = bar.getChildAt(row) as LinearLayout
            for (i in 0 until group.childCount) group.getChildAt(i).isSelected = false
        }
        post { restart() }
    }

    fun restart() {
        if (hasWindowFocus() && imeHeight > 0 && requestFocus()) imm.restartInput(this)
    }

    fun devices(mic: Boolean, camera: Boolean) {
        if (micEnabled == mic && cameraEnabled == camera) return
        micEnabled = mic
        cameraEnabled = camera
        position()
    }

    private fun deliver(op: Int, text: String = "", before: Int = 0, after: Int = 0): Boolean {
        if (!hasWindowFocus() || !hasFocus() || text.length > 2048) return false
        if (Core.edit(op, text, before, after)) return true
        Toast.makeText(context, R.string.unsupported, Toast.LENGTH_SHORT).show()
        return false
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        position()
    }

    override fun onConfigurationChanged(config: android.content.res.Configuration) {
        super.onConfigurationChanged(config)
        button.contentDescription = context.getString(R.string.keyboard)
        (button.background as GradientDrawable).setColor(context.getColor(R.color.accent))
        button.setColorFilter(context.getColor(R.color.onAccent))
        bar.setBackgroundColor(context.getColor(R.color.panel))
        position()
    }

    private fun safeX(x: Float): Float {
        val left = maxOf(dp(12), safe.left)
        return x.coerceIn(left.toFloat(), maxOf(left, width - size - maxOf(dp(12), safe.right)).toFloat())
    }

    private fun safeY(y: Float): Float {
        val top = maxOf(dp(12), safe.top)
        return y.coerceIn(top.toFloat(), maxOf(top, height - size - maxOf(dp(32), safe.bottom)).toFloat())
    }

    private fun position() {
        button.x = safeX(if (prefs.getBoolean("right", true)) width.toFloat() else 0f)
        button.y = safeY(maxOf(0, height - size) * prefs.getFloat("y", .81f))
        button.visibility = if (imeHeight == 0) VISIBLE else GONE
        bar.visibility = if (imeHeight == 0) GONE else VISIBLE
        if (imeHeight == 0) { pan(0); return }
        bar.setPadding(safe.left, 0, safe.right, 0)
        val wide = width - safe.left - safe.right >= dp(670)
        (bar.layoutParams as LayoutParams).bottomMargin = imeHeight
        bar.removeAllViews()
        val primary = listOf("Win" to 125, context.getString(R.string.caps) to 58,
            context.getString(R.string.shift) to 42, "Ctrl" to 29)
        val extra = listOf("Esc" to 1, "Tab" to 15, "Alt" to 56,
            "←" to 105, "↑" to 103, "↓" to 108, "→" to 106)
        if (!wide && expanded) row(extra)
        val mic = if (micEnabled) R.string.mute_microphone else R.string.enable_microphone
        val camera = if (cameraEnabled) R.string.disable_camera else R.string.enable_camera
        row(primary + (if (wide) extra else listOf(context.getString(R.string.arrows) to -1)) +
            (context.getString(mic) to -3) + (context.getString(camera) to -4) + (context.getString(R.string.hide) to -2))
        pan(imeHeight + bar.childCount * size)
    }

    private fun row(items: List<Pair<String,Int>>) {
        val row = LinearLayout(context).apply { isBaselineAligned = false }
        for ((name, code) in items) {
            val key = if (code < 0) ImageView(context).apply {
                contentDescription = name
                setImageResource(when (code) {
                    -1 -> R.drawable.arrows
                    -4 -> if (cameraEnabled) R.drawable.camera else R.drawable.camera_off
                    -3 -> if (micEnabled) R.drawable.microphone else R.drawable.microphone_off
                    else -> R.drawable.hide
                })
                scaleType = ImageView.ScaleType.CENTER
            } else TextView(context).apply {
                gravity = Gravity.CENTER
                text = name
                typeface = Typeface.DEFAULT_BOLD
                textSize = if (code in listOf(103,105,106,108)) 21f else 14f
                setTextColor(context.getColor(R.color.ink))
            }
            key.apply {
                setOnClickListener {
                    when (code) {
                        -1 -> { expanded = !expanded || Core.pressed(56); position() }
                        -2 -> imm.hideSoftInputFromWindow(windowToken, 0)
                        -3 -> toggleMic()
                        -4 -> toggleCamera()
                        else -> if (deliver(2)) {
                            isSelected = Core.key(code)
                            restart()
                        }
                    }
                }
                isSelected = (code == -1 && expanded) || (code > 0 && Core.pressed(code))
                background = android.graphics.drawable.StateListDrawable().apply {
                    addState(intArrayOf(android.R.attr.state_selected),android.graphics.drawable.ColorDrawable(context.getColor(R.color.tint)))
                }
                if ((code == -3 && micEnabled) || (code == -4 && cameraEnabled)) setBackgroundColor(context.getColor(R.color.tint))
            }
            row.addView(key, LinearLayout.LayoutParams(0, size, if (code == 58) 1.85f else 1f))
        }
        bar.addView(row, MATCH_PARENT, size)
    }

    override fun onCheckIsTextEditor() = true
    override fun onCreateInputConnection(info: EditorInfo): InputConnection {
        info.inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE
        if (Core.pressed(29) || Core.pressed(56) || Core.pressed(125)) {
            info.inputType = info.inputType or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        }
        info.imeOptions = EditorInfo.IME_FLAG_NO_EXTRACT_UI or EditorInfo.IME_FLAG_NO_FULLSCREEN or
            EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING or EditorInfo.IME_ACTION_NONE
        val current = ++epoch
        return object : BaseInputConnection(this, false) {
            fun edit(op: Int, text: CharSequence? = null, before: Int = 0, after: Int = 0): Boolean {
                return epoch == current && deliver(op, text?.toString().orEmpty(), before, after)
            }
            override fun setComposingText(text: CharSequence?, pos: Int) = edit(0,text)
            override fun commitText(text: CharSequence?, pos: Int) = edit(1,text)
            override fun finishComposingText() = edit(2)
            override fun performContextMenuAction(id: Int) = when (id) {
                android.R.id.paste, android.R.id.pasteAsPlainText -> edit(6)
                else -> super.performContextMenuAction(id)
            }
            override fun deleteSurroundingText(before: Int, after: Int) = edit(3,null,before,after)
            override fun deleteSurroundingTextInCodePoints(before: Int, after: Int) = edit(4,null,before,after)
            override fun sendKeyEvent(event: KeyEvent): Boolean {
                if (epoch != current || !hasWindowFocus() || !hasFocus()) return false
                return event.forward(Core::hardware, ::deliver, Core::key)
            }
        }
    }
}

private fun KeyEvent.isPaste() = keyCode == KeyEvent.KEYCODE_PASTE ||
    (keyCode == KeyEvent.KEYCODE_V && isCtrlPressed && !isAltPressed && !isMetaPressed)

internal inline fun KeyEvent.forward(
    hardware: (Int, Boolean) -> Boolean,
    edit: (Int, String, Int, Int) -> Boolean,
    key: (Int) -> Boolean
): Boolean {
    if (isSystem || when (keyCode) {
        KeyEvent.KEYCODE_BACK, KeyEvent.KEYCODE_HOME, KeyEvent.KEYCODE_APP_SWITCH,
        KeyEvent.KEYCODE_POWER, KeyEvent.KEYCODE_CAMERA, KeyEvent.KEYCODE_HEADSETHOOK,
        KeyEvent.KEYCODE_VOLUME_UP, KeyEvent.KEYCODE_VOLUME_DOWN, KeyEvent.KEYCODE_VOLUME_MUTE,
        KeyEvent.KEYCODE_MUTE, KeyEvent.KEYCODE_MEDIA_AUDIO_TRACK, KeyEvent.KEYCODE_MEDIA_TOP_MENU,
        in KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE..KeyEvent.KEYCODE_MEDIA_FAST_FORWARD,
        in KeyEvent.KEYCODE_MEDIA_PLAY..KeyEvent.KEYCODE_MEDIA_RECORD,
        in KeyEvent.KEYCODE_MEDIA_SKIP_FORWARD..KeyEvent.KEYCODE_MEDIA_STEP_BACKWARD -> true
        else -> false
    }) return false
    val down = action == KeyEvent.ACTION_DOWN
    if (!down && action != KeyEvent.ACTION_UP) return false
    if (down && isPaste()) return repeatCount > 0 || edit(6, "", 0, 0)
    if (scanCode > 0) {
        // Como en el visor Linux, repite el destino mientras reciba Hold.
        // Una repetición tardía tras perder foco no inicia otra pulsación.
        return (down && repeatCount > 0) || hardware(scanCode, down)
    }
    if (!down) return true
    return when (keyCode) {
        // input text ya aplicó estos modificadores a unicodeChar.
        KeyEvent.KEYCODE_SHIFT_LEFT, KeyEvent.KEYCODE_SHIFT_RIGHT,
        KeyEvent.KEYCODE_CTRL_LEFT, KeyEvent.KEYCODE_CTRL_RIGHT,
        KeyEvent.KEYCODE_ALT_LEFT, KeyEvent.KEYCODE_ALT_RIGHT,
        KeyEvent.KEYCODE_META_LEFT, KeyEvent.KEYCODE_META_RIGHT,
        KeyEvent.KEYCODE_CAPS_LOCK, KeyEvent.KEYCODE_FUNCTION -> true
        KeyEvent.KEYCODE_DEL -> edit(5, "", 1, 0)
        KeyEvent.KEYCODE_FORWARD_DEL -> edit(4, "", 0, 1)
        KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> edit(2, "", 0, 0) && edit(1, "\n", 0, 0)
        else -> {
            val code = when (keyCode) {
                KeyEvent.KEYCODE_TAB -> 15
                KeyEvent.KEYCODE_ESCAPE -> 1
                KeyEvent.KEYCODE_DPAD_UP -> 103
                KeyEvent.KEYCODE_DPAD_LEFT -> 105
                KeyEvent.KEYCODE_DPAD_RIGHT -> 106
                KeyEvent.KEYCODE_DPAD_DOWN -> 108
                else -> 0
            }
            if (code != 0) {
                if (!edit(2, "", 0, 0)) return false
                key(code)
                true
            } else {
                val c = unicodeChar
                c in 1..Character.MAX_CODE_POINT && edit(1, String(Character.toChars(c)), 0, 0)
            }
        }
    }
}
