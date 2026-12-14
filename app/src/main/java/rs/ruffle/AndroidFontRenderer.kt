package rs.ruffle

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.PorterDuff
import android.graphics.Rect
import android.graphics.Typeface
import java.util.Locale
import java.util.concurrent.ConcurrentHashMap
import kotlin.math.ceil
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

object AndroidFontRenderer {
    private const val SIZE_PX = 64f
    private const val SCALE = 20f
    private const val HEADER_BYTES = 20
    private const val MAX_SCRATCH_DIM = 256

    private data class FontKey(val family: String, val style: Int)

    private class ScratchBuffers {
        val whitePaint: Paint = createBasePaint(Color.WHITE)
        val blackPaint: Paint = createBasePaint(Color.BLACK)
        val bounds = Rect()
        val charBuf = CharArray(4)
        var bitmap: Bitmap? = null
        var canvas: Canvas? = null
        var whiteColors = IntArray(0)
        var blackColors = IntArray(0)

        fun ensureWhiteColors(size: Int): IntArray {
            if (whiteColors.size < size) {
                whiteColors = IntArray(size)
            }
            return whiteColors
        }

        fun ensureBlackColors(size: Int): IntArray {
            if (blackColors.size < size) {
                blackColors = IntArray(size)
            }
            return blackColors
        }

        fun acquireBitmap(width: Int, height: Int): Pair<Bitmap, Canvas> {
            val current = bitmap
            if (current != null &&
                !current.isRecycled &&
                current.width >= width &&
                current.height >= height
            ) {
                val c = canvas ?: Canvas(current).also { canvas = it }
                return current to c
            }

            val allocW = max(width, current?.width ?: 64)
            val allocH = max(height, current?.height ?: 64)
            val created = Bitmap.createBitmap(allocW, allocH, Bitmap.Config.ARGB_8888)
            val createdCanvas = Canvas(created)
            if (allocW <= MAX_SCRATCH_DIM && allocH <= MAX_SCRATCH_DIM) {
                current?.recycle()
                bitmap = created
                canvas = createdCanvas
            }
            return created to createdCanvas
        }
    }

    private val typefaceCache = ConcurrentHashMap<FontKey, Typeface>()
    private val metricsCache = ConcurrentHashMap<FontKey, IntArray>()
    private val scratchThreadLocal = object : ThreadLocal<ScratchBuffers>() {
        override fun initialValue(): ScratchBuffers = ScratchBuffers()
    }

    @JvmStatic
    fun metrics(family: String, bold: Boolean, italic: Boolean): IntArray {
        val key = fontKey(family, bold, italic)
        return metricsCache.computeIfAbsent(key) { resolved ->
            val paint = configurePaint(scratch().whitePaint, resolved)
            val fontMetrics = paint.fontMetrics
            intArrayOf(
                (-fontMetrics.ascent * SCALE).roundToInt(),
                (fontMetrics.descent * SCALE).roundToInt(),
                (fontMetrics.leading * SCALE).roundToInt()
            )
        }
    }

    @JvmStatic
    fun kerning(
        family: String,
        bold: Boolean,
        italic: Boolean,
        leftCodePoint: Int,
        rightCodePoint: Int
    ): Int {
        val scratch = scratch()
        val paint = configurePaint(scratch.whitePaint, fontKey(family, bold, italic))
        val buf = scratch.charBuf
        val leftLen = Character.toChars(leftCodePoint, buf, 0)
        val rightLen = Character.toChars(rightCodePoint, buf, leftLen)
        val pairWidth = paint.measureText(buf, 0, leftLen + rightLen)
        val leftWidth = paint.measureText(buf, 0, leftLen)
        val rightWidth = paint.measureText(buf, leftLen, rightLen)
        return ((pairWidth - leftWidth - rightWidth) * SCALE).roundToInt()
    }

    @JvmStatic
    fun renderGlyph(family: String, bold: Boolean, italic: Boolean, codePoint: Int): ByteArray? {
        if (!Character.isValidCodePoint(codePoint)) {
            return null
        }

        val scratch = scratch()
        val key = fontKey(family, bold, italic)
        val whitePaint = configurePaint(scratch.whitePaint, key)
        val text = String(Character.toChars(codePoint))
        if (!whitePaint.hasGlyph(text)) {
            return null
        }

        val fontMetrics = whitePaint.fontMetrics
        val ascent = ceil(-fontMetrics.ascent).toInt()
        val descent = ceil(fontMetrics.descent).toInt()
        val height = max(1, ascent + descent)
        val bounds = scratch.bounds
        whitePaint.getTextBounds(text, 0, text.length, bounds)
        val advance = whitePaint.measureText(text)
        val left = min(0, bounds.left)
        val right = max(max(1, bounds.right), ceil(advance).toInt())
        val width = max(1, right - left)
        val baseline = ascent.toFloat()
        val x = -left.toFloat()
        val pixelCount = width * height

        val whiteColors = scratch.ensureWhiteColors(pixelCount)
        drawGlyphInto(scratch, width, height, x, baseline, text, whitePaint, whiteColors)

        val hasNativeColor = if (hasNonWhitePixels(whiteColors, pixelCount)) {
            val blackPaint = configurePaint(scratch.blackPaint, key)
            val blackColors = scratch.ensureBlackColors(pixelCount)
            drawGlyphInto(scratch, width, height, x, baseline, text, blackPaint, blackColors)
            hasNativeColor(whiteColors, blackColors, pixelCount)
        } else {
            false
        }

        val output = ByteArray(HEADER_BYTES + pixelCount * 4)
        writeIntLe(output, 0, width)
        writeIntLe(output, 4, height)
        writeIntLe(output, 8, (advance * SCALE).roundToInt())
        writeIntLe(output, 12, (-left * SCALE).roundToInt())
        writeIntLe(output, 16, if (hasNativeColor) 1 else 0)

        var offset = HEADER_BYTES
        if (hasNativeColor) {
            for (index in 0 until pixelCount) {
                val color = whiteColors[index]
                output[offset] = ((color ushr 16) and 0xFF).toByte()
                output[offset + 1] = ((color ushr 8) and 0xFF).toByte()
                output[offset + 2] = (color and 0xFF).toByte()
                output[offset + 3] = ((color ushr 24) and 0xFF).toByte()
                offset += 4
            }
        } else {
            for (index in 0 until pixelCount) {
                val alpha = (whiteColors[index] ushr 24) and 0xFF
                if (alpha != 0) {
                    val boost = (alpha * (255 - alpha)) / (255 * 2)
                    output[offset] = 255.toByte()
                    output[offset + 1] = 255.toByte()
                    output[offset + 2] = 255.toByte()
                    output[offset + 3] = min(255, alpha + boost).toByte()
                }
                offset += 4
            }
        }
        return output
    }

    private fun scratch(): ScratchBuffers = scratchThreadLocal.get()!!

    private fun createBasePaint(color: Int): Paint = Paint(
        Paint.ANTI_ALIAS_FLAG or Paint.SUBPIXEL_TEXT_FLAG or Paint.FILTER_BITMAP_FLAG
    ).apply {
        textSize = SIZE_PX
        this.color = color
    }

    private fun fontKey(family: String, bold: Boolean, italic: Boolean): FontKey {
        val style = when {
            bold && italic -> Typeface.BOLD_ITALIC
            bold -> Typeface.BOLD
            italic -> Typeface.ITALIC
            else -> Typeface.NORMAL
        }
        return FontKey(normalizeFamily(family), style)
    }

    private fun configurePaint(paint: Paint, key: FontKey): Paint {
        paint.typeface = typefaceCache.computeIfAbsent(key) { resolved ->
            Typeface.create(resolved.family, resolved.style)
        }
        return paint
    }

    private fun normalizeFamily(family: String): String = when (family.lowercase(Locale.US)) {
        "android cjk", "arial", "simsun", "宋体" -> "sans-serif"
        "_sans" -> "sans-serif"
        "_serif" -> "serif"
        "_typewriter" -> "monospace"
        else -> family
    }

    private fun drawGlyphInto(
        scratch: ScratchBuffers,
        width: Int,
        height: Int,
        x: Float,
        baseline: Float,
        text: String,
        paint: Paint,
        outColors: IntArray
    ) {
        val (bitmap, canvas) = scratch.acquireBitmap(width, height)
        val cachedBitmap = scratch.bitmap
        try {
            val saveCount = canvas.save()
            canvas.clipRect(0, 0, width, height)
            canvas.drawColor(Color.TRANSPARENT, PorterDuff.Mode.CLEAR)
            canvas.drawText(text, x, baseline, paint)
            canvas.restoreToCount(saveCount)
            bitmap.getPixels(outColors, 0, width, 0, 0, width, height)
        } finally {
            if (bitmap !== cachedBitmap) {
                bitmap.recycle()
            }
        }
    }

    private fun hasNonWhitePixels(colors: IntArray, pixelCount: Int): Boolean {
        for (index in 0 until pixelCount) {
            val color = colors[index]
            val alpha = (color ushr 24) and 0xFF
            if (alpha > 8) {
                val red = (color ushr 16) and 0xFF
                val green = (color ushr 8) and 0xFF
                val blue = color and 0xFF
                if (red < 240 || green < 240 || blue < 240) {
                    return true
                }
            }
        }
        return false
    }

    private fun hasNativeColor(
        whiteColors: IntArray,
        blackColors: IntArray,
        pixelCount: Int
    ): Boolean {
        var visiblePixels = 0
        var changedPixels = 0
        for (index in 0 until pixelCount) {
            val white = whiteColors[index]
            val black = blackColors[index]
            val whiteAlpha = (white ushr 24) and 0xFF
            val blackAlpha = (black ushr 24) and 0xFF
            if (max(whiteAlpha, blackAlpha) > 8) {
                visiblePixels += 1
                val delta =
                    kotlin.math.abs(((white ushr 16) and 0xFF) - ((black ushr 16) and 0xFF)) +
                        kotlin.math.abs(((white ushr 8) and 0xFF) - ((black ushr 8) and 0xFF)) +
                        kotlin.math.abs((white and 0xFF) - (black and 0xFF))
                if (delta > 96) {
                    changedPixels += 1
                }
            }
        }
        return visiblePixels > 0 && changedPixels * 4 < visiblePixels
    }

    private fun writeIntLe(buffer: ByteArray, offset: Int, value: Int) {
        buffer[offset] = (value and 0xFF).toByte()
        buffer[offset + 1] = ((value ushr 8) and 0xFF).toByte()
        buffer[offset + 2] = ((value ushr 16) and 0xFF).toByte()
        buffer[offset + 3] = ((value ushr 24) and 0xFF).toByte()
    }
}
