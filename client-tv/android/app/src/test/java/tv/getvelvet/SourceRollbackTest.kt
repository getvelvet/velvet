package tv.getvelvet

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File

/** Replays `testdata/contract/source_rollback.json`, which `source-rollback.js` replays too. */
class SourceRollbackTest {
    private val contract = JSONObject(File("../../../testdata/contract/source_rollback.json").readText())

    @Test
    fun `constants and notices match the contract`() {
        val timing = contract.getJSONObject("timing")
        assertEquals(timing.getLong("tick_ms"), SourceRollback.TICK_MS)
        assertEquals(timing.getLong("prove_ms"), SourceRollback.PROVE_MS)
        assertEquals(timing.getLong("stall_ms"), SourceRollback.STALL_MS)
        assertEquals(timing.getLong("max_gap_ms"), SourceRollback.MAX_GAP_MS)
        val copy = contract.getJSONObject("copy")
        assertEquals(copy.getString("decode"), SourceRollback.notice(SourceRollback.Reason.DECODE))
        assertEquals(copy.getString("start"), SourceRollback.notice(SourceRollback.Reason.START))
        assertEquals(copy.getString("failed"), SourceRollback.FAILED_NOTICE)
    }

    @Test
    fun `source identity, saved candidate and arming match the contract`() {
        for (case in contract.getJSONArray("same_source").objects()) {
            val (a, b) = case.getJSONObject("a") to case.getJSONObject("b")
            val name = case.getString("name")
            assertEquals(name, case.getBoolean("same"), SourceRollback.sameSource(a, b))
            assertEquals("$name (swapped)", case.getBoolean("same"), SourceRollback.sameSource(b, a))
        }
        val offer = contract.getJSONObject("saved_candidate")
        val candidate = offer.getJSONObject("candidate")
        val before = candidate.toString()
        assertTrue(offer.getJSONObject("saved").similar(SourceRollback.savedCandidate(candidate)))
        assertEquals("the list's own candidate is untouched", before, candidate.toString())
        for (case in contract.getJSONArray("arming").objects()) {
            val armed = SourceRollback.canArm(
                case.getBoolean("rendered"), case.getBoolean("replayable"),
                case.getBoolean("same_unit"), case.getBoolean("same_source"),
            )
            assertEquals(case.getString("name"), case.getBoolean("armed"), armed)
        }
    }

    @Test
    fun `every contract trace leaves the same states and effects`() {
        val traces = contract.getJSONArray("traces").objects().toList()
        assertTrue(traces.size >= 15)
        for (trace in traces) {
            val machine = SourceRollback<String>()
            var now = 1000L
            var position = 0L
            trace.getJSONArray("steps").objects().forEachIndexed { i, step ->
                val at = "${trace.getString("name")}, step $i (${step.getString("event")})"
                var effect = SourceRollback.Effect.NONE
                when (step.getString("event")) {
                    "arm" -> machine.arm("previous", trace.optBoolean("saved_local"), now)
                    "ticks" -> repeat(step.getInt("count")) {
                        assertEquals("$at acted early", SourceRollback.Effect.NONE, effect)
                        now += step.optLong("gap_ms", SourceRollback.TICK_MS)
                        position += step.optLong("advance", 0L)
                        effect = machine.tick(now, position, step.optBoolean("frame"), step.optBoolean("playing", true))
                    }
                    "suspend" -> machine.suspend()
                    "resume" -> machine.resume(now)
                    "outage" -> effect = machine.outage(step.getBoolean("no_internet"))
                    "fail" -> effect = machine.fail(SourceRollback.Reason.valueOf(step.getString("reason").uppercase()))
                    "restarting" -> machine.restarting()
                    "cancel" -> machine.cancel()
                    else -> error("unknown event at $at")
                }
                assertEquals(at, step.optString("effect", "none"), effect.name.lowercase())
                assertEquals(at, step.getString("state"), machine.state.name.lowercase())
                if (step.has("reason_after")) assertEquals(at, step.getString("reason_after"), machine.reason.name.lowercase())
                assertEquals(at, machine.active, machine.saved != null)
            }
        }
    }

    @Test
    fun `a late reply sees that its attempt is over`() {
        val machine = SourceRollback<String>()
        machine.arm("a", false, 0L)
        machine.fail(SourceRollback.Reason.START)
        val attempt = machine.token
        machine.cancel()
        assertTrue(machine.token != attempt)
        machine.arm("b", false, 0L)
        assertTrue(machine.token != attempt)
    }
}
