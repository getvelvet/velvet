package dev.bread.velvet

import android.app.Activity
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.SharedPreferences
import android.util.Log
import org.json.JSONArray
import org.json.JSONObject

/**
 * How ADB sets up a release build: `brain_url` and `audio_output`, saved before the activity
 * starts (or applied straight away if it's already running).
 *
 * ```
 * adb shell am broadcast -a dev.bread.velvet.ACTION_PROVISION \
 *     -n dev.bread.velvet/.ProvisioningReceiver -f 0x20 --es brain_url http://192.168.1.50:7420
 * ```
 *
 * The launcher activity has to be exported, so any app on the TV can start it with extras,
 * and release builds ignore them. This receiver is exported too, but the manifest only lets
 * a sender holding `android.permission.DUMP` reach it. That permission is
 * signature|privileged|development: the ADB shell (UID 2000) holds it on every API level this
 * app supports, and a third-party app can't get it without someone granting it over ADB.
 *
 * A request is all or nothing: one invalid value means nothing is written. Preferences are
 * committed to disk before the result goes back, so an `am start` straight after sees them.
 * The result (`am broadcast` prints it) is `RESULT_OK` with
 * `{"ok":true,"applied":[...],"brain_url":...,"brain_source":...,"audio_output":...}`, or
 * `RESULT_CANCELED` with `{"ok":false,"error":"<code>","message":"..."}`.
 */
class ProvisioningReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val prefs = context.getSharedPreferences(MainActivity.PREFS, Context.MODE_PRIVATE)
        val parsed = if (intent.action == ACTION_PROVISION) {
            Provisioning.parse(intent)
        } else {
            Provisioning.Parsed.Invalid(Provisioning.UNSUPPORTED_ACTION, "Only $ACTION_PROVISION is accepted")
        }
        when (parsed) {
            is Provisioning.Parsed.Invalid -> reject(parsed.error, parsed.message)
            is Provisioning.Parsed.Valid -> {
                if (!Provisioning.save(prefs, parsed.request, durable = true)) {
                    reject(Provisioning.COMMIT_FAILED, "Couldn't save the settings; try again")
                    return
                }
                val state = Provisioning.state(prefs)
                VelvetStateLog.emit(
                    "provisioned",
                    "applied" to JSONArray(parsed.request.keys),
                    "brain_url" to state.opt("brain_url"),
                    "brain_source" to state.opt("brain_source"),
                    "audio_output" to state.opt("audio_output"),
                )
                finish(Activity.RESULT_OK, state.put("ok", true).put("applied", JSONArray(parsed.request.keys)))
            }
        }
    }

    private fun reject(error: String, message: String) {
        Log.w(TAG, "Provisioning rejected: $message")
        VelvetStateLog.emit("provision_rejected", "error" to error)
        finish(Activity.RESULT_CANCELED, JSONObject().put("ok", false).put("error", error).put("message", message))
    }

    /** A result only travels back on an ordered broadcast, which is what `am broadcast` sends. */
    private fun finish(code: Int, data: JSONObject) {
        if (isOrderedBroadcast) setResult(code, data.toString(), null)
    }

    companion object {
        const val ACTION_PROVISION = "dev.bread.velvet.ACTION_PROVISION"
        const val EXTRA_BRAIN_URL = "brain_url"
        const val EXTRA_AUDIO_OUTPUT = "audio_output"

        /** Either extra set to `auto`: forget it (zero-touch discovery, or the device's audio preset). */
        const val VALUE_AUTO = "auto"

        private const val TAG = "VelvetProvision"
    }
}

/**
 * Checks and saves `brain_url` / `audio_output`, for [ProvisioningReceiver] and for launch
 * extras in debug builds. It never decides who may provision; its callers do.
 */
internal object Provisioning {
    /** Longer than any real brain URL, short enough that nothing odd ends up in preferences. */
    private const val MAX_VALUE_CHARS = 2048

    // Error codes, as they appear in the result's `error` and in `provision_rejected`.
    const val INVALID_BRAIN_URL = "invalid_brain_url"
    const val INVALID_AUDIO_OUTPUT = "invalid_audio_output"
    const val NOTHING_TO_PROVISION = "nothing_to_provision"
    const val UNSUPPORTED_ACTION = "unsupported_action"
    const val UNREADABLE_EXTRAS = "unreadable_extras"
    const val COMMIT_FAILED = "commit_failed"

    /** One requested setting: back to automatic, or a specific value. */
    sealed class Setting<out T> {
        object Auto : Setting<Nothing>()

        data class To<T>(val value: T) : Setting<T>()
    }

    /** Null fields are left alone. */
    data class Request(val brainUrl: Setting<String>?, val audioOutput: Setting<AudioOutput>?) {
        val isEmpty: Boolean get() = brainUrl == null && audioOutput == null

        /** The extras this request sets, for logs and results. */
        val keys: List<String>
            get() = listOfNotNull(
                ProvisioningReceiver.EXTRA_BRAIN_URL.takeIf { brainUrl != null },
                ProvisioningReceiver.EXTRA_AUDIO_OUTPUT.takeIf { audioOutput != null },
            )
    }

    sealed class Parsed {
        data class Valid(val request: Request) : Parsed()

        data class Invalid(val error: String, val message: String) : Parsed()
    }

    /** Reads the two extras off [intent]. An extra that's there but isn't a string is invalid. */
    fun parse(intent: Intent): Parsed = try {
        parse(
            hasBrainUrl = intent.hasExtra(ProvisioningReceiver.EXTRA_BRAIN_URL),
            brainUrl = intent.getStringExtra(ProvisioningReceiver.EXTRA_BRAIN_URL),
            hasAudioOutput = intent.hasExtra(ProvisioningReceiver.EXTRA_AUDIO_OUTPUT),
            audioOutput = intent.getStringExtra(ProvisioningReceiver.EXTRA_AUDIO_OUTPUT),
        )
    } catch (_: RuntimeException) {
        // A Bundle that won't unparcel (an unknown Parcelable, say) throws on first access.
        Parsed.Invalid(UNREADABLE_EXTRAS, "The intent extras couldn't be read")
    }

    fun parse(hasBrainUrl: Boolean, brainUrl: String?, hasAudioOutput: Boolean, audioOutput: String?): Parsed {
        val brain = if (!hasBrainUrl) {
            null
        } else {
            val raw = brainUrl?.trim()
                ?: return Parsed.Invalid(INVALID_BRAIN_URL, "brain_url must be a string (use --es)")
            when {
                raw.equals(ProvisioningReceiver.VALUE_AUTO, ignoreCase = true) -> Setting.Auto
                raw.length > MAX_VALUE_CHARS -> return Parsed.Invalid(INVALID_BRAIN_URL, "brain_url is too long")
                else -> Setting.To(
                    BrainUrls.normalize(raw)
                        ?: return Parsed.Invalid(INVALID_BRAIN_URL, "brain_url must be an http(s) URL or \"auto\""),
                )
            }
        }
        val audio = if (!hasAudioOutput) {
            null
        } else {
            val raw = audioOutput?.trim()
                ?: return Parsed.Invalid(INVALID_AUDIO_OUTPUT, "audio_output must be a string (use --es)")
            if (raw.equals(ProvisioningReceiver.VALUE_AUTO, ignoreCase = true)) {
                Setting.Auto
            } else {
                Setting.To(
                    AudioOutput.fromWire(raw.lowercase())
                        ?: return Parsed.Invalid(
                            INVALID_AUDIO_OUTPUT,
                            "audio_output must be one of ${AudioOutput.entries.joinToString { it.wire }} or \"auto\"",
                        ),
                )
            }
        }
        val request = Request(brain, audio)
        if (request.isEmpty) {
            return Parsed.Invalid(
                NOTHING_TO_PROVISION,
                "Pass --es ${ProvisioningReceiver.EXTRA_BRAIN_URL} and/or --es ${ProvisioningReceiver.EXTRA_AUDIO_OUTPUT}",
            )
        }
        return Parsed.Valid(request)
    }

    /**
     * Saves [request]. An explicit brain URL forgets the discovered brain's name and ID, and
     * `auto` forgets the brain altogether so discovery runs again.
     *
     * A [durable] save is committed before this returns and bumps [MainActivity.PREF_PROVISION_SEQ],
     * which a running activity listens for. Otherwise it's an in-memory `apply()` for the
     * activity's own launch extras, which it re-reads itself. Returns false if the commit failed.
     */
    fun save(prefs: SharedPreferences, request: Request, durable: Boolean): Boolean {
        val editor = prefs.edit()
        when (val brain = request.brainUrl) {
            null -> Unit
            Setting.Auto -> editor.remove(MainActivity.PREF_BRAIN_URL)
                .remove(MainActivity.PREF_BRAIN_SOURCE)
                .remove(MainActivity.PREF_BRAIN_NAME)
                .remove(MainActivity.PREF_BRAIN_ID)
                .remove(MainActivity.PREF_BRAIN_MANUAL)
                .remove(MainActivity.PREF_BRAIN_MANUAL_PIN)
            // Not typed on the TV (it may be `adb reverse` loopback): no manual address policy.
            is Setting.To -> editor.putString(MainActivity.PREF_BRAIN_URL, brain.value)
                .putString(MainActivity.PREF_BRAIN_SOURCE, BrainSource.EXPLICIT.wire)
                .remove(MainActivity.PREF_BRAIN_NAME)
                .remove(MainActivity.PREF_BRAIN_ID)
                .remove(MainActivity.PREF_BRAIN_MANUAL)
                .remove(MainActivity.PREF_BRAIN_MANUAL_PIN)
        }
        when (val audio = request.audioOutput) {
            null -> Unit
            Setting.Auto -> editor.remove(MainActivity.PREF_AUDIO_OUTPUT)
            is Setting.To -> editor.putString(MainActivity.PREF_AUDIO_OUTPUT, audio.value.wire)
        }
        if (!durable) {
            editor.apply()
            return true
        }
        // Only this DUMP-guarded path may retarget a TV that already pinned a Brain identity:
        // the next Brain to verify replaces the pin (see VelvetBrainClient.start).
        if (request.brainUrl != null) editor.putBoolean(MainActivity.PREF_BRAIN_REPIN, true)
        editor.putLong(MainActivity.PREF_PROVISION_SEQ, prefs.getLong(MainActivity.PREF_PROVISION_SEQ, 0L) + 1)
        return editor.commit()
    }

    /** What's saved now: `brain_url` (null when unset), `brain_source`, and `audio_output` (`auto` when unset). */
    fun state(prefs: SharedPreferences): JSONObject {
        val url = prefs.getString(MainActivity.PREF_BRAIN_URL, null)
        return JSONObject()
            .put("brain_url", url ?: JSONObject.NULL)
            .put("brain_source", BrainSource.of(url, prefs.getString(MainActivity.PREF_BRAIN_SOURCE, null)).wire)
            .put("audio_output", prefs.getString(MainActivity.PREF_AUDIO_OUTPUT, null) ?: ProvisioningReceiver.VALUE_AUTO)
    }
}
