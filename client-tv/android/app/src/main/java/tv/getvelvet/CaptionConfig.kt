package tv.getvelvet

/** Visual treatment for Velvet subtitles and closed captions. */
enum class CaptionStyle(
    val wire: String,
    val label: String,
    val hasPlate: Boolean,
    val hasScrim: Boolean,
) {
    MINIMAL("minimal", "Minimal", hasPlate = false, hasScrim = false),
    GLASS("glass", "Glass", hasPlate = true, hasScrim = true),
    CINEMA("cinema", "Cinema", hasPlate = false, hasScrim = true),
    HIGH_CONTRAST("high_contrast", "High Contrast", hasPlate = true, hasScrim = true);

    companion object {
        fun fromWire(value: String?): CaptionStyle? = when (value) {
            "off" -> MINIMAL // Migrate legacy "No background" saves cleanly to Minimal
            else -> entries.firstOrNull { it.wire == value }
        }
    }
}

/** Primary subtitle text color. */
enum class CaptionColor(
    val wire: String,
    val label: String,
    val inkColor: Int,
    val highContrastInkColor: Int,
    val italicInkColor: Int,
    val sfxInkColor: Int,
    val speakerInkColor: Int,
) {
    WHITE(
        wire = "white",
        label = "Crisp White",
        inkColor = 0xFFF6F6F4.toInt(),
        highContrastInkColor = 0xFFF8F8F6.toInt(),
        italicInkColor = 0xFFE5E3DE.toInt(),
        sfxInkColor = 0xFFC8C2B8.toInt(),
        speakerInkColor = 0xFFE5D0B4.toInt(),
    ),
    IVORY(
        wire = "ivory",
        label = "Warm Ivory",
        inkColor = 0xFFECE6DC.toInt(),
        highContrastInkColor = 0xFFF2EFEA.toInt(),
        italicInkColor = 0xFFDCD6CC.toInt(),
        sfxInkColor = 0xFFBDB6AB.toInt(),
        speakerInkColor = 0xFFE5D0B4.toInt(),
    ),
    GOLD(
        wire = "gold",
        label = "Cinema Gold",
        inkColor = 0xFFF4D87B.toInt(),
        highContrastInkColor = 0xFFF8E294.toInt(),
        italicInkColor = 0xFFE8CE7B.toInt(),
        sfxInkColor = 0xFFD8C68E.toInt(),
        speakerInkColor = 0xFFFFF2C2.toInt(),
    );

    companion object {
        fun fromWire(value: String?): CaptionColor? = entries.firstOrNull { it.wire == value }
    }
}

/** 10-foot caption size scale in 1920x1080 virtual coordinates. */
enum class CaptionSize(
    val wire: String,
    val label: String,
    val pxAt1080: Float,
    val lineHeightAt1080: Float,
) {
    SMALL("small", "Small", 40f, 50f),
    DEFAULT("default", "Default", 46f, 58f),
    LARGE("large", "Large", 54f, 68f);

    fun effectiveTextPx(style: CaptionStyle): Float =
        if (style == CaptionStyle.HIGH_CONTRAST) pxAt1080 + 4f else pxAt1080

    fun effectiveLineHeightPx(style: CaptionStyle): Float =
        if (style == CaptionStyle.HIGH_CONTRAST) lineHeightAt1080 + 4f else lineHeightAt1080

    companion object {
        fun fromWire(value: String?): CaptionSize? = entries.firstOrNull { it.wire == value }
    }
}

/** Glass plate opacity multiplier for [CaptionStyle.GLASS]. */
enum class CaptionOpacity(
    val wire: String,
    val label: String,
    val alphaScale: Float,
) {
    SUBTLE("subtle", "Subtle", 0.72f),
    DEFAULT("default", "Default", 1.0f),
    SOLID("solid", "Solid", 1.32f);

    companion object {
        fun fromWire(value: String?): CaptionOpacity? = entries.firstOrNull { it.wire == value }
    }
}

/** Resting lower-third caption baseline in 1920x1080 virtual coordinates. */
enum class CaptionPosition(
    val wire: String,
    val label: String,
    val bottomAt1080: Float,
) {
    LOW("low", "Low", 1012f),
    DEFAULT("default", "Default", 980f),
    RAISED("raised", "Raised", 936f);

    companion object {
        fun fromWire(value: String?): CaptionPosition? = entries.firstOrNull { it.wire == value }
    }
}

/** Whether Velvet strips gaudy embedded stream paint or honors authored colors/positions. */
enum class StreamStyling(val wire: String, val label: String) {
    VELVET("velvet", "Velvet"),
    AS_AUTHORED("as_authored", "As authored");

    companion object {
        fun fromWire(value: String?): StreamStyling? = entries.firstOrNull { it.wire == value }
    }
}

data class CaptionSettings(
    val style: CaptionStyle = CaptionStyle.MINIMAL,
    val color: CaptionColor = CaptionColor.WHITE,
    val size: CaptionSize = CaptionSize.DEFAULT,
    val streamStyling: StreamStyling = StreamStyling.VELVET,
    val reducedMotion: Boolean = false,
    val defaultMode: SubtitleDefaultMode = SubtitleDefaultMode.ON,
    val language: SubtitleLanguagePref = SubtitleLanguagePref.DEVICE_DEFAULT,
    val opacity: CaptionOpacity = CaptionOpacity.DEFAULT,
    val position: CaptionPosition = CaptionPosition.DEFAULT,
    val speakerSfxStyling: Boolean = true,
    /** Translate foreign dialogue: Auto layers Forced/companion translations over the chosen track. */
    val translateForeign: Boolean = true,
)

/**
 * Region in 1920x1080 UI coordinates where captions may sit without colliding with
 * the playback OSD or modal overlays.
 */
data class CaptionSafeRect(
    val left: Float = 0f,
    val top: Float = 96f,
    val right: Float = 1920f,
    val bottom: Float = 980f,
    val osdVisible: Boolean = false,
    val hidden: Boolean = false,
) {
    companion object {
        val RESTING = CaptionSafeRect(0f, 96f, 1920f, 980f, osdVisible = false, hidden = false)
        val OSD_OPEN = CaptionSafeRect(0f, 196f, 1920f, 868f, osdVisible = true, hidden = false)

        fun restingFor(position: CaptionPosition): CaptionSafeRect =
            CaptionSafeRect(0f, 96f, 1920f, position.bottomAt1080, osdVisible = false, hidden = false)
    }
}

/** Projection Room x Monolith tokens for Velvet captions (1920x1080 space). */
object VelvetCaptionTokens {
    val INK_PRIMARY: Int = CaptionColor.WHITE.inkColor
    val INK_HIGH_CONTRAST: Int = CaptionColor.WHITE.highContrastInkColor
    val INK_ITALIC: Int = CaptionColor.WHITE.italicInkColor
    val INK_SFX: Int = CaptionColor.WHITE.sfxInkColor
    val INK_SPEAKER: Int = CaptionColor.WHITE.speakerInkColor

    val SPEAKER_PALETTE: IntArray = intArrayOf(
        0xFFF6F6F4.toInt(),
        0xFFE5D0B4.toInt(),
        0xFFC9D3D6.toInt(),
    )

    // Minimal style subtle dark contour & down-left directional drop shadow
    val MINIMAL_OUTLINE_COLOR: Int = 0xDE0A0908.toInt()
    const val MINIMAL_OUTLINE_WIDTH: Float = 3.2f
    const val MINIMAL_SHADOW_DX: Float = -2.4f
    const val MINIMAL_SHADOW_DY: Float = 2.4f
    const val MINIMAL_SHADOW_RADIUS: Float = 4.5f
    const val MINIMAL_SHADOW_COLOR: Int = 0xE0000000.toInt()
    const val MINIMAL_AMBIENT_DX: Float = -4.0f
    const val MINIMAL_AMBIENT_DY: Float = 4.0f
    const val MINIMAL_AMBIENT_RADIUS: Float = 11.0f
    const val MINIMAL_AMBIENT_COLOR: Int = 0x6E000000

    // Tight stepped glass plate fill: top-lit espresso gradient (alpha 0.56 -> 0.64 -> 0.72)
    val PLATE_FILL_COLORS: IntArray = intArrayOf(
        0x8F221E1B.toInt(),
        0xA314110F.toInt(),
        0xB80E0C0A.toInt(),
    )
    val PLATE_FILL_POSITIONS: FloatArray = floatArrayOf(0f, 0.42f, 1f)

    // Hairline border: warm ivory alpha 0.20 -> 0.05
    val PLATE_HAIRLINE_COLORS: IntArray = intArrayOf(
        0x33F2EFEA.toInt(),
        0x0DF2EFEA.toInt(),
    )

    // High Contrast basalt plate (alpha 0.86) and stronger hairline (0.24 -> 0.10)
    val HC_PLATE_FILL: Int = 0xDB0A0908.toInt()
    val HC_HAIRLINE_COLORS: IntArray = intArrayOf(
        0x3DF2EFEA.toInt(),
        0x1AF2EFEA.toInt(),
    )

    // Dynamic atmospheric bottom scrims (canvas #0A0908) with a 6-stop eased vertical falloff
    // so the top edge dissolves gently into bright scenes without a visible horizon band.
    val SCRIM_GLASS_COLORS: IntArray = intArrayOf(
        0x000A0908,
        0x040A0908,
        0x0F0A0908,
        0x220A0908,
        0x390A0908,
        0x470A0908,
    )
    val SCRIM_GLASS_POSITIONS: FloatArray = floatArrayOf(0f, 0.20f, 0.42f, 0.64f, 0.84f, 1f)

    val SCRIM_CINEMA_COLORS: IntArray = intArrayOf(
        0x000A0908,
        0x050A0908,
        0x160A0908,
        0x330A0908,
        0x560A0908,
        0x6B0A0908,
    )
    val SCRIM_CINEMA_POSITIONS: FloatArray = floatArrayOf(0f, 0.20f, 0.42f, 0.64f, 0.84f, 1f)

    const val PLATE_SHADOW_COLOR: Int = 0x52000000
    const val PLATE_RADIUS: Float = 12f
    const val PLATE_STEP_SNAP: Float = 20f
    const val PAD_TOP: Float = 7f
    const val PAD_H: Float = 18f
    const val PAD_BOTTOM: Float = 9f
    const val MAX_TEXT_WIDTH: Float = 1180f
    const val TRACKING: Float = 0.008f
    const val SCRIM_TOP_GLASS: Float = 700f
    const val SCRIM_TOP_CINEMA: Float = 660f
    const val STACK_GAP: Float = 10f
    const val SFX_SCALE: Float = 42f / 46f
    const val SPEAKER_SCALE: Float = 38f / 46f
}
