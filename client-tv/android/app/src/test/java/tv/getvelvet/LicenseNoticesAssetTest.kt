package tv.getvelvet

import android.content.Context
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config

/**
 * Verifies the repository-root licenses (AGPL-3.0-only app + MIT protocol/plugin ABI) and
 * third-party notices are staged into APK assets.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28], qualifiers = "w960dp-h540dp-land-xhdpi")
class LicenseNoticesAssetTest {
    private val context: Context
        get() = RuntimeEnvironment.getApplication()

    @Test
    fun licensesAndThirdPartyNoticesArePackagedInAssets() {
        val listed = context.assets.list("licenses")?.toSet().orEmpty()
        assertTrue("Expected assets/licenses/LICENSE, found $listed", "LICENSE" in listed)
        assertTrue("Expected assets/licenses/LICENSE-MIT, found $listed", "LICENSE-MIT" in listed)
        assertTrue(
            "Expected assets/licenses/THIRD_PARTY_NOTICES.md, found $listed",
            "THIRD_PARTY_NOTICES.md" in listed,
        )

        val licenseText = context.assets.open("licenses/LICENSE").bufferedReader().use { it.readText() }
        assertTrue("Expected non-empty LICENSE asset", licenseText.isNotBlank())
        assertTrue(
            "Expected GNU AGPL v3 heading in LICENSE asset",
            licenseText.contains("GNU AFFERO GENERAL PUBLIC LICENSE") && licenseText.contains("Version 3"),
        )

        val mitText = context.assets.open("licenses/LICENSE-MIT").bufferedReader().use { it.readText() }
        assertTrue("Expected MIT License heading in LICENSE-MIT asset", mitText.contains("MIT License"))

        val noticesText =
            context.assets.open("licenses/THIRD_PARTY_NOTICES.md").bufferedReader().use { it.readText() }
        assertTrue("Expected non-empty THIRD_PARTY_NOTICES.md asset", noticesText.isNotBlank())
        assertTrue("Expected Third-Party Notices heading", noticesText.contains("# Third-Party Notices"))
        assertTrue("Expected AGPL-3.0-only reference", noticesText.contains("AGPL-3.0-only"))
        assertTrue("Expected MIT reference", noticesText.contains("MIT License"))
        assertTrue("Expected Clay attribution", noticesText.contains("Clay") && noticesText.contains("zlib/libpng"))
        assertTrue(
            "Expected SIL OFL attribution and license text",
            noticesText.contains("SIL Open Font License, Version 1.1") &&
                noticesText.contains("SIL OPEN FONT LICENSE Version 1.1"),
        )
        assertTrue("Expected Plus Jakarta Sans font attribution", noticesText.contains("Plus Jakarta Sans"))
        assertTrue("Expected Fraunces font attribution", noticesText.contains("Fraunces"))
        assertTrue("Expected JetBrains Mono font attribution", noticesText.contains("JetBrains Mono"))
        assertTrue("Expected Newsreader font attribution", noticesText.contains("Newsreader"))
        assertTrue("Expected Noto Sans font attribution", noticesText.contains("Noto Sans"))
        assertTrue(
            "Expected Android Media3 & OkHttp runtime dependency notices",
            noticesText.contains("androidx.media3:media3-exoplayer") &&
                noticesText.contains("com.squareup.okhttp3:okhttp"),
        )
        assertTrue(
            "Expected Rust dependency notices and Apache-2.0 / CDLA full texts",
            noticesText.contains("`wasmtime`") &&
                noticesText.contains("`turso`") &&
                noticesText.contains("Version 2.0, January 2004") &&
                noticesText.contains("Community Data License Agreement - Permissive - Version 2.0"),
        )
    }
}
