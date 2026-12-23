package com.otpfromphone.bluetooth

import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.RectF
import android.util.AttributeSet
import android.view.View

/** A small ring that empties as the current code's period runs out. */
class CountdownRing @JvmOverloads constructor(ctx: Context, attrs: AttributeSet? = null) : View(ctx, attrs) {
    private val stroke = 3.5f * resources.displayMetrics.density
    private val track = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.STROKE; strokeWidth = stroke }
    private val arc = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.STROKE; strokeWidth = stroke; strokeCap = Paint.Cap.ROUND }
    private val box = RectF()
    private var fraction = 1f

    fun set(fraction: Float, color: Int, trackColor: Int) {
        this.fraction = fraction.coerceIn(0f, 1f)
        arc.color = color
        track.color = trackColor
        invalidate()
    }

    override fun onDraw(canvas: Canvas) {
        val h = stroke / 2
        box.set(h, h, width - h, height - h)
        canvas.drawOval(box, track)
        canvas.drawArc(box, -90f, 360f * fraction, false, arc)
    }
}
