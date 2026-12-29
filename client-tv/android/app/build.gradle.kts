plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

// Override at build time with -PvelvetBrainUrl=http://host:7420. The default works with
// `adb reverse tcp:7420 tcp:7420`. At runtime a provisioned brain_url wins and is remembered
// (ProvisioningReceiver over ADB; debug builds also take `--es brain_url` on launch).
val defaultBrainUrl: String =
    (project.findProperty("velvetBrainUrl") as String?) ?: "http://127.0.0.1:7420"
val appVersionName: String =
    (project.findProperty("velvetVersionName") as String?)?.takeIf { it.isNotBlank() } ?: "0.7.0"
val appVersionCode: Int =
    (project.findProperty("velvetVersionCode") as String?)?.toIntOrNull()?.coerceAtLeast(1) ?: 1

// Stage the repository license notices into APK assets without duplicating them under client-tv/android/.
// LICENSE is AGPL-3.0-only (the app); docs/legal/LICENSE-MIT covers the velvet-proto wire protocol and wit/ plugin ABI.
abstract class StageLicenseAssetsTask : DefaultTask() {
    @get:InputFile
    @get:PathSensitive(PathSensitivity.NONE)
    abstract val licenseFile: RegularFileProperty

    @get:InputFile
    @get:PathSensitive(PathSensitivity.NONE)
    abstract val mitLicenseFile: RegularFileProperty

    @get:InputFile
    @get:PathSensitive(PathSensitivity.NONE)
    abstract val noticesFile: RegularFileProperty

    @get:OutputDirectory
    abstract val outputDir: DirectoryProperty

    @TaskAction
    fun stage() {
        val out = outputDir.get().asFile
        out.deleteRecursively()
        val licensesDir = out.resolve("licenses")
        licensesDir.mkdirs()
        licenseFile.get().asFile.copyTo(licensesDir.resolve("LICENSE"), overwrite = true)
        mitLicenseFile.get().asFile.copyTo(licensesDir.resolve("LICENSE-MIT"), overwrite = true)
        noticesFile.get().asFile.copyTo(licensesDir.resolve("THIRD_PARTY_NOTICES.md"), overwrite = true)
    }
}

val repoRoot = rootProject.layout.projectDirectory.dir("../..")

android {
    namespace = "tv.getvelvet"
    compileSdk = 35
    buildToolsVersion = "35.0.0"
    ndkVersion = "27.2.12479018"

    defaultConfig {
        applicationId = "tv.getvelvet"
        minSdk = 25
        // Keep the target paired with compileSdk until the next SDK upgrade.
        //noinspection OldTargetApi
        targetSdk = 35
        versionCode = appVersionCode
        versionName = appVersionName
        buildConfigField("String", "DEFAULT_BRAIN_URL", "\"$defaultBrainUrl\"")
        ndk {
            // Fire TV AFTDCT31 is 32-bit only; sabrina runs either.
            // The Zig engine ships only for ARM TVs.
            //noinspection ChromeOsAbiSupport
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
        isCoreLibraryDesugaringEnabled = true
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
            // Tests read these shared fixtures by path; undeclared, an edit would reuse old results.
            it.inputs.files(fileTree(repoRoot.dir("testdata")) { include("**/*.json") })
                .withPropertyName("sharedTestdata")
                .withPathSensitivity(PathSensitivity.RELATIVE)
            // Fan Robolectric/JVM suites across half the available cores (2 forks on 4-vCPU CI),
            // but only when Robolectric's ~/.m2 jar cache is already warm: MavenArtifactFetcher
            // is not multi-process safe when multiple forks download the same SDK jar concurrently.
            val robolectricCache = File(
                System.getProperty("user.home"),
                ".m2/repository/org/robolectric/android-all-instrumented",
            )
            val cachedRobolectricSdks = robolectricCache.listFiles()
                ?.count { dir -> dir.isDirectory && dir.list()?.any { name -> name.endsWith(".jar") } == true }
                ?: 0
            if (cachedRobolectricSdks >= 4) {
                it.maxParallelForks = (Runtime.getRuntime().availableProcessors() / 2).coerceAtLeast(1)
            }
        }
    }
}

androidComponents {
    onVariants { variant ->
        val taskName = "stage${variant.name.replaceFirstChar { it.uppercase() }}LicenseAssets"
        val stageTask = tasks.register<StageLicenseAssetsTask>(taskName) {
            licenseFile.set(repoRoot.file("LICENSE"))
            mitLicenseFile.set(repoRoot.file("docs/legal/LICENSE-MIT"))
            noticesFile.set(repoRoot.file("docs/legal/THIRD_PARTY_NOTICES.md"))
        }
        variant.sources.assets?.addGeneratedSourceDirectory(
            stageTask,
            StageLicenseAssetsTask::outputDir,
        )
    }
}

// Zero Google Play Services: keep GMS/Firebase off every classpath, even transitively.
configurations.configureEach {
    exclude(group = "com.google.android.gms")
    exclude(group = "com.google.firebase")
}

dependencies {
    coreLibraryDesugaring("com.android.tools:desugar_jdk_libs:2.1.5")

    val media3 = "1.9.5" // newest 1.9.x line on compileSdk 35 / AGP 8.7.3 (adds Matroska DTS-HD detection)
    implementation("androidx.media3:media3-exoplayer:$media3")
    implementation("androidx.media3:media3-exoplayer-hls:$media3")
    // OkHttpDataSource: the player's HTTP goes through PlaybackHttp's DNS and redirect guards.
    implementation("androidx.media3:media3-datasource-okhttp:$media3")
    implementation("androidx.media3:media3-ui:$media3") // AspectRatioFrameLayout
    implementation("com.squareup.okhttp3:okhttp:4.12.0")

    testImplementation("junit:junit:4.13.2")
    testImplementation("org.json:json:20240303") // android.jar ships stubs only
    testImplementation("org.robolectric:robolectric:4.14.1")
    testImplementation("com.squareup.okhttp3:mockwebserver:4.12.0")
    testImplementation("androidx.media3:media3-test-utils:$media3")
    testImplementation("androidx.media3:media3-test-utils-robolectric:$media3")
}
