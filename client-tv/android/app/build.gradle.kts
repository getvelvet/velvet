plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

// Override at build time with -PvelvetBrainUrl=http://host:7420. The default works with
// `adb reverse tcp:7420 tcp:7420`. At runtime a provisioned brain_url wins and is remembered
// (ProvisioningReceiver over ADB; debug builds also take `--es brain_url` on launch).
val defaultBrainUrl: String =
    (project.findProperty("velvetBrainUrl") as String?) ?: "http://127.0.0.1:7420"

android {
    namespace = "dev.bread.velvet"
    compileSdk = 34
    buildToolsVersion = "34.0.0"
    ndkVersion = "27.2.12479018"

    defaultConfig {
        applicationId = "dev.bread.velvet"
        minSdk = 28
        targetSdk = 34
        versionCode = 1
        versionName = "0.1.0"
        buildConfigField("String", "DEFAULT_BRAIN_URL", "\"$defaultBrainUrl\"")
        ndk {
            // Fire TV AFTDCT31 is 32-bit only; sabrina runs either.
            abiFilters += listOf("armeabi-v7a", "arm64-v8a")
        }
    }

    buildTypes {
        release {
            // Sideloadable TV release build signed with the local debug keystore.
            signingConfig = signingConfigs.getByName("debug")
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro",
            )
        }
    }

    buildFeatures {
        buildConfig = true
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }

    testOptions {
        unitTests.isIncludeAndroidResources = true // Robolectric boots the real manifest + theme
        unitTests.all {
            // Robolectric unpacks native libraries; keep that out of a shared, quota-bound /tmp.
            val scratch = layout.buildDirectory.dir("tmp/unit-test-io").get().asFile
            it.doFirst { scratch.mkdirs() }
            it.systemProperty("java.io.tmpdir", scratch.absolutePath)
        }
    }
}

// Zero Google Play Services: keep GMS/Firebase off every classpath, even transitively.
configurations.configureEach {
    exclude(group = "com.google.android.gms")
    exclude(group = "com.google.firebase")
}

dependencies {
    val media3 = "1.4.1" // newest line that still builds against compileSdk 34
    implementation("androidx.media3:media3-exoplayer:$media3")
    implementation("androidx.media3:media3-exoplayer-hls:$media3")
    // OkHttpDataSource: the player's HTTP goes through PlaybackHttp's DNS and redirect guards.
    implementation("androidx.media3:media3-datasource-okhttp:$media3")
    implementation("androidx.media3:media3-ui:$media3") // AspectRatioFrameLayout + SubtitleView
    implementation("com.squareup.okhttp3:okhttp:4.12.0")

    testImplementation("junit:junit:4.13.2")
    testImplementation("org.json:json:20240303") // android.jar ships stubs only
    testImplementation("org.robolectric:robolectric:4.13")
    testImplementation("com.squareup.okhttp3:mockwebserver:4.12.0")
}
