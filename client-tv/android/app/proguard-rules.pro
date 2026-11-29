# JNI symbol names are derived from this class and its external functions. `{ *; }` keeps every
# member, so all 19 native entry points survive R8 even though only the shell calls them.
-keep class dev.bread.velvet.VelvetNativeBridge { *; }
-keepclasseswithmembernames class * {
    native <methods>;
}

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
