# JNI symbol names are derived from this class and its external functions. `{ *; }` keeps every
# member, so all 13 natives survive R8 even though only the engine view calls them.
-keep class dev.bread.velvet.VelvetNativeBridge { *; }
