@file:Suppress("DEPRECATION") // The RUNNING_*, MODERATE and COMPLETE levels are still sent below API 34.

package tv.getvelvet

import android.content.ComponentCallbacks2.TRIM_MEMORY_BACKGROUND
import android.content.ComponentCallbacks2.TRIM_MEMORY_COMPLETE
import android.content.ComponentCallbacks2.TRIM_MEMORY_MODERATE
import android.content.ComponentCallbacks2.TRIM_MEMORY_RUNNING_CRITICAL
import android.content.ComponentCallbacks2.TRIM_MEMORY_RUNNING_LOW
import android.content.ComponentCallbacks2.TRIM_MEMORY_RUNNING_MODERATE
import android.content.ComponentCallbacks2.TRIM_MEMORY_UI_HIDDEN
import org.junit.Assert.assertEquals
import org.junit.Test

class MemoryTrimPolicyTest {
    @Test
    fun levelsMapToTiersDespiteAndroidsOrdering() {
        val expected = mapOf(
            0 to MemoryTrim.NONE,
            TRIM_MEMORY_RUNNING_MODERATE to MemoryTrim.NONE,
            TRIM_MEMORY_RUNNING_LOW to MemoryTrim.NONE,
            TRIM_MEMORY_RUNNING_CRITICAL to MemoryTrim.RELEASE,
            TRIM_MEMORY_UI_HIDDEN to MemoryTrim.STAGING,
            TRIM_MEMORY_BACKGROUND - 1 to MemoryTrim.STAGING,
            TRIM_MEMORY_BACKGROUND to MemoryTrim.RELEASE,
            TRIM_MEMORY_MODERATE to MemoryTrim.RELEASE,
            TRIM_MEMORY_COMPLETE to MemoryTrim.RELEASE,
        )
        for ((level, trim) in expected) assertEquals("level $level", trim, MemoryTrim.of(level))
    }
}
