# JNI symbol names are derived from this class and its external functions. `{ *; }` keeps every
# member, so all 29 native entry points (scripts/check-contracts.py verifies them) survive R8 unrenamed.
-keep class dev.bread.velvet.VelvetNativeBridge { *; }
-keepclasseswithmembernames class * {
    native <methods>;
}

# The ADB provisioning entry point is named in the manifest (and AAPT keeps manifest components),
# and `am broadcast -n dev.bread.velvet/.ProvisioningReceiver` addresses it by class name.
-keep class dev.bread.velvet.ProvisioningReceiver { <init>(); }

# Everything else on the wire (Brain/remote protocol, NavSoundConfig, SettingsConfig, telemetry,
# P-256 identity) is parsed by hand with org.json and java.security by algorithm name: no
# reflection over app classes, so R8 may shrink and rename it freely.
# Media3 (HlsMediaSource$Factory, etc.) and OkHttp ship their own consumer ProGuard rules.
