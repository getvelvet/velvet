# JNI symbol names are derived from this class and its external functions. `{ *; }` keeps every
# member, so all 22 native entry points (ProtocolV2Test lists them) survive R8 unrenamed.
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

# Media3 DefaultMediaSourceFactory loads format factories (e.g. HLS) reflectively by class name.
-keep class androidx.media3.exoplayer.hls.HlsMediaSource$Factory {
    public <init>(androidx.media3.datasource.DataSource$Factory);
}

# OkHttp optional JVM/Conscrypt/BouncyCastle platform probes do not exist on Android.
-dontwarn okhttp3.**
-dontwarn okio.**
-dontwarn org.conscrypt.**
-dontwarn org.bouncycastle.**
-dontwarn org.openjsse.**
-dontwarn javax.annotation.**
