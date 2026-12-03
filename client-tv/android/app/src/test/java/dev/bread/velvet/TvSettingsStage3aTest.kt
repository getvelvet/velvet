package dev.bread.velvet

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.InetAddress

/**
 * Stage 3A TV Settings polish (#80): Translate foreign dialogue plumbing and the manual Brain
 * address validators. Pure JVM; the dialog itself is Android UI.
 */
class TvSettingsStage3aTest {

    // ---- BrainUrls.normalize --------------------------------------------------------------

    @Test
    fun normalizeDefaultsBareHostsToHttpAndTheBrainPort() {
        assertEquals("http://192.168.1.50:7420", BrainUrls.normalize("192.168.1.50"))
        assertEquals("http://den.local:7420", BrainUrls.normalize(" den.local "))
        assertEquals("http://[fd00::5]:7420", BrainUrls.normalize("[fd00::5]"))
    }

    @Test
    fun normalizeKeepsExplicitPortsAndSchemeStandardPorts() {
        assertEquals("http://den.local:8080", BrainUrls.normalize("den.local:8080"))
        assertEquals("http://192.168.1.50:7420", BrainUrls.normalize("http://192.168.1.50:7420/"))
        assertEquals("http://[fd00::5]:9000", BrainUrls.normalize("[fd00::5]:9000"))
        // An explicit scheme keeps its standard port: the operator typed it on purpose.
        assertEquals("https://brain.example.com", BrainUrls.normalize("https://brain.example.com"))
        assertEquals("http://brain.lan", BrainUrls.normalize("http://brain.lan"))
        assertEquals("https://brain.example.com/velvet", BrainUrls.normalize("HTTPS://brain.example.com/velvet/?x=1#y"))
    }

    @Test
    fun normalizeRejectsUserInfoWhitespaceControlCharsAndOtherSchemes() {
        for (bad in listOf(
            "http://user:pass@192.168.1.50:7420",
            "http://user@192.168.1.50",
            "user:pass@192.168.1.50",
            "http://evil.com@192.168.1.50",
            "http://exa mple.com",
            "http://192.168.1.50\t:7420",
            "http://192.168.1.50\u0000",
            "http://192.168.1.50\\@evil.com",
            "ftp://brain:21",
            "file:///sdcard/x",
            "javascript://alert(1)",
            "http://",
            "",
            "   ",
            null,
        )) {
            assertNull(bad.toString(), BrainUrls.normalize(bad))
        }
    }

    @Test
    fun normalizeStillAcceptsLoopbackForAdbReverseAndTests() {
        assertEquals("http://127.0.0.1:7420", BrainUrls.normalize("http://127.0.0.1:7420"))
        assertEquals("http://localhost:7420", BrainUrls.normalize("localhost"))
    }

    // ---- ManualBrainUrl.parse -------------------------------------------------------------

    private fun ok(raw: String) = ManualBrainUrl.parse(raw) as ManualBrainUrl.Result.Ok

    private fun reason(raw: String?) = (ManualBrainUrl.parse(raw) as ManualBrainUrl.Result.Invalid).reason

    @Test
    fun manualAcceptsLanLiteralsHostnamesAndHttpsPublicAddresses() {
        assertEquals(ManualBrainUrl.Result.Ok("http://192.168.1.50:7420", needsResolve = false), ManualBrainUrl.parse("192.168.1.50"))
        assertEquals(ManualBrainUrl.Result.Ok("http://10.0.0.9:8080", needsResolve = false), ManualBrainUrl.parse("http://10.0.0.9:8080/"))
        assertEquals(ManualBrainUrl.Result.Ok("http://100.101.102.103:7420", needsResolve = false), ManualBrainUrl.parse("100.101.102.103"))
        assertEquals(ManualBrainUrl.Result.Ok("http://[fd7a:115c:a1e0::1]:7420", needsResolve = false), ManualBrainUrl.parse("[fd7a:115c:a1e0::1]"))
        assertEquals(ManualBrainUrl.Result.Ok("http://brain.local:7420", needsResolve = true), ManualBrainUrl.parse("brain.local"))
        assertEquals(ManualBrainUrl.Result.Ok("https://8.8.8.8", needsResolve = false), ManualBrainUrl.parse("https://8.8.8.8"))
        assertEquals("http://192.168.1.50:7420/velvet", ok("192.168.1.50/velvet/?token=x#frag").url)
    }

    @Test
    fun manualRejectsEmptyTooLongAndUnsafeCharacters() {
        assertEquals(ManualBrainUrl.Reason.EMPTY, reason(""))
        assertEquals(ManualBrainUrl.Reason.EMPTY, reason("  "))
        assertEquals(ManualBrainUrl.Reason.EMPTY, reason(null))
        assertEquals("the untouched prefill", ManualBrainUrl.Reason.EMPTY, reason("http://"))
        val longHost = "a".repeat(60) + "." + "b".repeat(60) // labels stay within DNS's 63
        assertEquals(ManualBrainUrl.Reason.TOO_LONG, reason("http://$longHost.lan:7420"))
        // 125 characters as typed, but 130 once the default port is added.
        val typed = "$longHost.lan"
        assertEquals(125, typed.length)
        assertEquals(ManualBrainUrl.Reason.TOO_LONG, reason(typed))
        assertEquals(ManualBrainUrl.Reason.BAD_CHARS, reason("http://192.168.1 .50"))
        assertEquals(ManualBrainUrl.Reason.BAD_CHARS, reason("http://192.168.1.50\n"  + "x"))
        assertEquals(ManualBrainUrl.Reason.BAD_CHARS, reason("http://192.168.1.50\u0007"))
        assertEquals(ManualBrainUrl.Reason.BAD_CHARS, reason("http:\\\\192.168.1.50"))
    }

    @Test
    fun manualRejectsSchemesUserInfoAndOddPaths() {
        assertEquals(ManualBrainUrl.Reason.BAD_SCHEME, reason("ftp://192.168.1.50"))
        assertEquals(ManualBrainUrl.Reason.BAD_SCHEME, reason("file:///etc/passwd"))
        assertEquals(ManualBrainUrl.Reason.BAD_SCHEME, reason("ws://192.168.1.50:7420"))
        assertEquals(ManualBrainUrl.Reason.USERINFO, reason("http://admin:hunter2@192.168.1.50:7420"))
        assertEquals(ManualBrainUrl.Reason.USERINFO, reason("admin@192.168.1.50"))
        assertEquals(ManualBrainUrl.Reason.USERINFO, reason("http://192.168.1.50@evil.example"))
        assertEquals(ManualBrainUrl.Reason.MALFORMED, reason("javascript:alert(1)"))
        assertEquals(ManualBrainUrl.Reason.MALFORMED, reason("http://:7420"))
        // Dot segments resolve before the checks, so the shown address is the one used.
        assertEquals("http://192.168.1.50:7420/admin", ok("http://192.168.1.50:7420/../admin").url)
        assertEquals(ManualBrainUrl.Reason.BAD_PATH, reason("http://192.168.1.50:7420/a~b;c"))
        assertEquals(ManualBrainUrl.Reason.BAD_PATH, reason("http://192.168.1.50:7420/a%2fb"))
    }

    @Test
    fun manualRejectsThisTvUnspecifiedMulticastAndLinkLocal() {
        assertEquals(ManualBrainUrl.Reason.LOOPBACK, reason("127.0.0.1"))
        assertEquals(ManualBrainUrl.Reason.LOOPBACK, reason("http://127.8.9.10:7420"))
        assertEquals(ManualBrainUrl.Reason.LOOPBACK, reason("localhost"))
        assertEquals(ManualBrainUrl.Reason.LOOPBACK, reason("http://brain.localhost:7420"))
        assertEquals(ManualBrainUrl.Reason.LOOPBACK, reason("[::1]"))
        assertEquals(ManualBrainUrl.Reason.LOOPBACK, reason("[::ffff:127.0.0.1]"))
        assertEquals(ManualBrainUrl.Reason.UNREACHABLE_KIND, reason("0.0.0.0"))
        assertEquals(ManualBrainUrl.Reason.UNREACHABLE_KIND, reason("[::]"))
        assertEquals(ManualBrainUrl.Reason.UNREACHABLE_KIND, reason("224.0.0.251"))
        assertEquals(ManualBrainUrl.Reason.UNREACHABLE_KIND, reason("[ff02::fb]"))
        assertEquals(ManualBrainUrl.Reason.UNREACHABLE_KIND, reason("255.255.255.255"))
        assertEquals(ManualBrainUrl.Reason.LINK_LOCAL, reason("[fe80::1%25wlan0]"))
        assertEquals(ManualBrainUrl.Reason.LINK_LOCAL, reason("[fe80::1]"))
    }

    @Test
    fun manualRequiresHttpsForPublicLiterals() {
        assertEquals(ManualBrainUrl.Reason.CLEARTEXT_PUBLIC, reason("8.8.8.8"))
        assertEquals(ManualBrainUrl.Reason.CLEARTEXT_PUBLIC, reason("http://1.1.1.1:7420"))
        assertEquals(ManualBrainUrl.Reason.CLEARTEXT_PUBLIC, reason("[2606:4700::1111]"))
        assertEquals(ManualBrainUrl.Result.Ok("https://[2606:4700::1111]:7420", needsResolve = false), ManualBrainUrl.parse("https://[2606:4700::1111]:7420"))
    }

    @Test
    fun manualVetsWhatAHostnameResolvesTo() {
        fun addr(s: String) = InetAddress.getByName(s) // literals only: no DNS
        assertNull(ManualBrainUrl.checkResolved("http://brain.local:7420", listOf(addr("192.168.1.50"))))
        assertNull(ManualBrainUrl.checkResolved("https://brain.example.com", listOf(addr("93.184.216.34"))))
        assertEquals(
            ManualBrainUrl.Reason.CLEARTEXT_PUBLIC,
            ManualBrainUrl.checkResolved("http://brain.example.com:7420", listOf(addr("192.168.1.50"), addr("93.184.216.34"))),
        )
        assertEquals(ManualBrainUrl.Reason.LOOPBACK, ManualBrainUrl.checkResolved("http://sneaky.lan:7420", listOf(addr("127.0.0.1"))))
        assertEquals(ManualBrainUrl.Reason.LOOPBACK, ManualBrainUrl.checkResolved("https://sneaky.example", listOf(addr("::1"))))
        assertEquals(ManualBrainUrl.Reason.UNREACHABLE_KIND, ManualBrainUrl.checkResolved("http://zero.lan:7420", listOf(addr("0.0.0.0"))))
        assertEquals(ManualBrainUrl.Reason.UNRESOLVED, ManualBrainUrl.checkResolved("http://nowhere.lan:7420", emptyList()))
    }

    @Test
    fun everyReasonHasViewerFacingCopyWithoutJargon() {
        for (r in ManualBrainUrl.Reason.entries) {
            assertTrue(r.name, r.message.isNotBlank() && r.message.length <= 90)
            assertTrue(r.name, !r.message.contains("Exception") && !r.message.contains("null"))
        }
    }

    // ---- EngineCommand + CaptionSettings --------------------------------------------------

    @Test
    fun parsesEditBrainUrl() {
        assertEquals(EngineCommand.EditBrainUrl, EngineCommand.parse("""{"cmd":"edit_brain_url"}"""))
    }

    @Test
    fun translateForeignParsesAndDefaultsToAutoForOlderEngines() {
        val off = EngineCommand.parse(
            """{"cmd":"set_subtitle_settings","style":"minimal","size":"default","stream_styling":"velvet","translate_foreign":false}""",
        ) as EngineCommand.SetSubtitleSettings
        assertEquals(false, off.translateForeign)
        val on = EngineCommand.parse(
            """{"cmd":"set_subtitle_settings","style":"minimal","size":"default","stream_styling":"velvet","translate_foreign":true}""",
        ) as EngineCommand.SetSubtitleSettings
        assertEquals(true, on.translateForeign)
        val legacy = EngineCommand.parse(
            """{"cmd":"set_subtitle_settings","style":"minimal","size":"default","stream_styling":"velvet"}""",
        ) as EngineCommand.SetSubtitleSettings
        assertEquals("an older .so never sends the key", true, legacy.translateForeign)
    }

    @Test
    fun captionSettingsRoundTripThroughTheEngineCommand() {
        val settings = CaptionSettings(
            style = CaptionStyle.HIGH_CONTRAST,
            color = CaptionColor.GOLD,
            size = CaptionSize.LARGE,
            streamStyling = StreamStyling.AS_AUTHORED,
            reducedMotion = true,
            defaultMode = SubtitleDefaultMode.FORCED_ONLY,
            language = SubtitleLanguagePref.fromWire("ja")!!,
            opacity = CaptionOpacity.fromWire("solid")!!,
            position = CaptionPosition.fromWire("raised")!!,
            speakerSfxStyling = false,
            translateForeign = false,
        )
        // The exact shape the Zig engine emits for set_subtitle_settings.
        val wire = JSONObject()
            .put("cmd", "set_subtitle_settings")
            .put("style", settings.style.wire)
            .put("color", settings.color.wire)
            .put("size", settings.size.wire)
            .put("stream_styling", settings.streamStyling.wire)
            .put("reduced_motion", settings.reducedMotion)
            .put("default_mode", settings.defaultMode.wire)
            .put("lang", settings.language.wire)
            .put("opacity", settings.opacity.wire)
            .put("position", settings.position.wire)
            .put("speaker_sfx", settings.speakerSfxStyling)
            .put("translate_foreign", settings.translateForeign)
            .toString()
        val parsed = EngineCommand.parse(wire) as EngineCommand.SetSubtitleSettings
        assertEquals(settings, parsed.toCaptionSettings())
        assertEquals(true, CaptionSettings().translateForeign)
    }

    @Test
    fun brainSourceDisplayWireMatchesTheEngine() {
        assertEquals("explicit", MainActivity.brainSourceDisplayWire(BrainSource.EXPLICIT))
        assertEquals("discovered", MainActivity.brainSourceDisplayWire(BrainSource.DISCOVERED))
        assertEquals("default", MainActivity.brainSourceDisplayWire(BrainSource.DEFAULT))
    }
}
