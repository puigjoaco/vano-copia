package app.vano

import android.annotation.SuppressLint
import android.app.Activity
import android.graphics.Color
import android.os.SystemClock
import android.util.Size
import android.view.*
import android.widget.FrameLayout
import android.widget.ProgressBar
import android.widget.LinearLayout
import android.widget.TextView
import android.graphics.drawable.GradientDrawable
import android.content.res.ColorStateList
import kotlin.math.min

@SuppressLint("ViewConstructor", "ClickableViewAccessibility")
internal class Desktop(private val activity: Activity, private val source: Size, toggleMic: () -> Unit, toggleCamera: () -> Unit) : FrameLayout(activity) {
    private val previousInputMode = activity.window.attributes.softInputMode
    private val screen = SurfaceView(context)
    private fun dp(n: Int) = (resources.displayMetrics.density * n).toInt()
    private val notice = LinearLayout(context).apply {
        visibility = GONE
        gravity = Gravity.CENTER
        setPadding(dp(16), dp(12), dp(16), dp(12))
        background = GradientDrawable().apply {
            setColor(0xed162732.toInt())
            cornerRadius = dp(14).toFloat()
        }
        addView(ProgressBar(context).apply {
            indeterminateTintList = ColorStateList.valueOf(0xff72e6d1.toInt())
        }, dp(20), dp(20))
        addView(TextView(context).apply {
            setPaddingRelative(dp(12), 0, 0, 0)
            setTextColor(Color.WHITE)
            textSize = 16f
            accessibilityLiveRegion = ACCESSIBILITY_LIVE_REGION_POLITE
            setText(R.string.connection_wait)
        })
    }
    private val video = Video(screen, source) { notice.visibility = GONE }
    private var covered = 0
    private var pointerY = 32768
    private val keyboard = Keyboard(context, toggleMic, toggleCamera) { covered = it; pan() }
    private val clipboard = Clipboard(context)
    private var active = false
    private val timer = object : Runnable {
        override fun run() {
            if (active && hasWindowFocus()) {
                clipboard.pump()
                pointerY = Core.touch(4, 0, 0f, 0f, SystemClock.uptimeMillis())
                if (covered > 0) pan()
                postDelayed(this, 8)
            }
        }
    }

    init {
        // La primera tecla de navegación no debe gastarse en tomar foco
        // ni activar el editor del IME al salir del modo táctil.
        isFocusableInTouchMode = true
        defaultFocusHighlightEnabled = false
        setBackgroundColor(Color.BLACK)
        addView(screen, LayoutParams(1, 1, Gravity.CENTER))
        addView(keyboard, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT))
        addView(notice, LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT,
            Gravity.TOP or Gravity.CENTER_HORIZONTAL).apply { topMargin = dp(48) })
        activity.window.setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_NOTHING)
        activity.window.insetsController?.apply {
            systemBarsBehavior = WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            hide(WindowInsets.Type.systemBars())
        }
        setOnTouchListener { _, e ->
            if (!active || !hasWindowFocus() || e.actionMasked == MotionEvent.ACTION_CANCEL ||
                e.flags and MotionEvent.FLAG_CANCELED != 0) {
                cancel()
            } else {
                fun contact(action: Int, index: Int) {
                    Core.touch(action, e.getPointerId(index), e.getX(index), e.getY(index), e.eventTime)
                }
                when (e.actionMasked) {
                    MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> contact(0, e.actionIndex)
                    MotionEvent.ACTION_MOVE -> {
                        for (h in 0 until e.historySize) for (i in 0 until e.pointerCount) {
                            Core.touch(2, e.getPointerId(i), e.getHistoricalX(i,h), e.getHistoricalY(i,h), e.getHistoricalEventTime(h))
                        }
                        for (i in 0 until e.pointerCount) contact(2,i)
                    }
                    MotionEvent.ACTION_POINTER_UP, MotionEvent.ACTION_UP -> {
                        for (i in 0 until e.pointerCount) if (i != e.actionIndex) contact(2,i)
                        contact(1, e.actionIndex)
                    }
                }
            }
            true
        }
    }

    fun forward(event: KeyEvent) = active && hasWindowFocus() &&
        event.forward(Core::hardware, Core::edit, Core::key)

    // Antes de que el IME pueda consumir o recomponer teclas del dispositivo.
    override fun dispatchKeyEventPreIme(event: KeyEvent) =
        forward(event) || super.dispatchKeyEventPreIme(event)

    // No conocemos el punto de inserción. Tomamos la última posición del puntero
    // como zona de escritura. No se cambia el tamaño de vídeo ni del escritorio.
    private fun pan() {
        val free = maxOf(0, height - covered)
        val top = if (free >= screen.height) min(screen.top, free - screen.height).toFloat()
            else (free / 2f - screen.height * (pointerY / 65535f))
                .coerceIn((free - screen.height).toFloat(), 0f)
        screen.translationY = if (covered == 0) 0f else top - screen.top
    }

    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
        val w = MeasureSpec.getSize(widthMeasureSpec)
        val h = MeasureSpec.getSize(heightMeasureSpec)
        screen.layoutParams.width = w and -2
        screen.layoutParams.height = h and -2
        super.onMeasure(widthMeasureSpec, heightMeasureSpec)
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        cancel()
        val config = ViewConfiguration.get(context)
        Core.configure(screen.measuredWidth.toFloat(), screen.measuredHeight.toFloat(), config.scaledTouchSlop.toFloat(),
            config.scaledDoubleTapSlop.toFloat(), ViewConfiguration.getDoubleTapTimeout())
    }

    override fun onWindowFocusChanged(focused: Boolean) {
        super.onWindowFocusChanged(focused)
        if (!focused) clipboard.pause()
        removeCallbacks(timer)
        if (focused) { keyboard.restart(); post(timer) } else cancel()
    }

    fun connection(waiting: Boolean) {
        if (waiting && notice.visibility != VISIBLE) {
            cancel()
            notice.visibility = VISIBLE
        }
        video.waiting(waiting)
    }

    fun resume(value: Boolean) {
        active = value
        if (active && !hasFocus()) requestFocus()
        if (!active) clipboard.pause()
        removeCallbacks(timer)
        if (value) post(timer) else cancel()
        video.resume(value)
    }

    fun cancel() = keyboard.cancel()
    fun devices(mic: Boolean, camera: Boolean) = keyboard.devices(mic, camera)
    fun close() {
        clipboard.close(hasWindowFocus())
        resume(false)
        video.close()
        activity.window.setSoftInputMode(previousInputMode)
    }
}
