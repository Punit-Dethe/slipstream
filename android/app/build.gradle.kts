import java.util.Properties

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
    id("app.cash.paparazzi")
}

val keystorePropsFile: File? = run {
    val configured = System.getenv("SLIPSTREAM_KEYSTORE_PROPERTIES")?.takeIf { it.isNotBlank() }
        ?: System.getenv("CLOUDWIND_KEYSTORE_PROPERTIES")?.takeIf { it.isNotBlank() }
        ?: (findProperty("slipstream.keystoreProperties") as String?)?.takeIf { it.isNotBlank() }
    configured?.let { File(it) }?.takeIf { it.exists() }
}
val keystoreProps = Properties().apply {
    keystorePropsFile?.inputStream()?.use { load(it) }
}
fun signingProp(propName: String, vararg envNames: String): String? =
    envNames.firstNotNullOfOrNull { System.getenv(it)?.takeIf { v -> v.isNotBlank() } }
        ?: keystoreProps.getProperty(propName)?.takeIf { it.isNotBlank() }

// Slipstream push wake (docs/PUSH_WAKE_SETUP.md). Like the release keystore, google-services.json
// lives outside the repo and is read from a path in an env var (or Gradle property). Its values
// become BuildConfig fields and the app initialises Firebase from them at startup: the same values
// the google-services plugin would generate, without copying the file into the source tree.
// Debug builds can omit the file and relay URL to run with push wake off.
val appPackage = "dev.cloudwind.app"
val googleServicesFile: File? = run {
    val configured = System.getenv("SLIPSTREAM_GOOGLE_SERVICES_JSON")?.takeIf { it.isNotBlank() }
        ?: (findProperty("slipstream.googleServicesJson") as? String)?.takeIf { it.isNotBlank() }
    configured?.let { File(it) }?.also {
        require(it.isFile) { "SLIPSTREAM_GOOGLE_SERVICES_JSON must point to an existing file" }
    }
}
data class FirebaseValues(val appId: String, val apiKey: String, val projectId: String, val senderId: String)
@Suppress("UNCHECKED_CAST")
val firebaseValues: FirebaseValues? = googleServicesFile?.let { file ->
    try {
        val root = groovy.json.JsonSlurper().parse(file) as Map<String, Any?>
        val project = root["project_info"] as Map<String, Any?>
        val client = (root["client"] as List<Map<String, Any?>>).first { c ->
            val info = c["client_info"] as Map<String, Any?>
            (info["android_client_info"] as Map<String, Any?>)["package_name"] == appPackage
        }
        val clientInfo = client["client_info"] as Map<String, Any?>
        val apiKey = ((client["api_key"] as List<Map<String, Any?>>).first())["current_key"] as String
        FirebaseValues(
            appId = clientInfo["mobilesdk_app_id"] as String,
            apiKey = apiKey,
            projectId = project["project_id"] as String,
            senderId = requireNotNull(project["project_number"]).toString(),
        ).also {
            require(listOf(it.appId, it.apiKey, it.projectId, it.senderId).none(String::isBlank))
        }
    } catch (_: Exception) {
        error("SLIPSTREAM_GOOGLE_SERVICES_JSON must contain a valid Firebase configuration for $appPackage")
    }
}
val wakeRelayUrl: String = (System.getenv("SLIPSTREAM_WAKE_RELAY_URL")?.takeIf { it.isNotBlank() }
    ?: (findProperty("slipstream.wakeRelayUrl") as String?)?.takeIf { it.isNotBlank() }
    ?: "").trim()
val hubUrl = (System.getenv("SLIPSTREAM_HUB_URL")?.takeIf { it.isNotBlank() }
    ?: findProperty("slipstream.hubUrl") as? String).orEmpty().trim()
fun buildConfigString(value: String): String = "\"" + value.replace("\\", "\\\\").replace("\"", "\\\"") + "\""

android {
    namespace = "dev.cloudwind.app"
    compileSdk = 35

    defaultConfig {
        applicationId = "dev.cloudwind.app"
        minSdk = 30 // MediaStore.createDeleteRequest (batch delete with one prompt) needs Android 11
        targetSdk = 35
        versionCode = 10
        versionName = "0.1.7"
        // App strings are English-only; drop unused AndroidX / Play Services locale tables.
        resourceConfigurations += listOf("en")

        buildConfigField("String", "SLIPSTREAM_FIREBASE_APP_ID", buildConfigString(firebaseValues?.appId.orEmpty()))
        buildConfigField("String", "SLIPSTREAM_FIREBASE_API_KEY", buildConfigString(firebaseValues?.apiKey.orEmpty()))
        buildConfigField("String", "SLIPSTREAM_FIREBASE_PROJECT_ID", buildConfigString(firebaseValues?.projectId.orEmpty()))
        buildConfigField("String", "SLIPSTREAM_FIREBASE_SENDER_ID", buildConfigString(firebaseValues?.senderId.orEmpty()))
        buildConfigField("String", "SLIPSTREAM_WAKE_RELAY_URL", buildConfigString(wakeRelayUrl))
        buildConfigField("String", "SLIPSTREAM_HUB_URL", buildConfigString(hubUrl))
    }

    val releaseStorePath = signingProp("storeFile", "SLIPSTREAM_KEYSTORE_PATH", "CLOUDWIND_KEYSTORE_PATH")
    val releaseStorePass = signingProp("storePassword", "SLIPSTREAM_KEYSTORE_PASSWORD", "CLOUDWIND_KEYSTORE_PASSWORD")
    val releaseKeyAlias = signingProp("keyAlias", "SLIPSTREAM_KEY_ALIAS", "CLOUDWIND_KEY_ALIAS")
    val releaseKeyPass = signingProp("keyPassword", "SLIPSTREAM_KEY_PASSWORD", "CLOUDWIND_KEY_PASSWORD")

    signingConfigs {
        if (releaseStorePath != null && releaseStorePass != null && releaseKeyAlias != null && releaseKeyPass != null) {
            create("release") {
                val rawFile = File(releaseStorePath)
                storeFile = if (rawFile.isAbsolute) {
                    rawFile
                } else {
                    keystorePropsFile?.parentFile?.resolve(releaseStorePath) ?: file(releaseStorePath)
                }
                storePassword = releaseStorePass
                keyAlias = releaseKeyAlias
                keyPassword = releaseKeyPass
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro",
            )
            signingConfig = signingConfigs.findByName("release")
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }
    testOptions { unitTests.isIncludeAndroidResources = true }
    buildFeatures {
        compose = true
        buildConfig = true
    }
}

val releaseSettings = mapOf(
    "SLIPSTREAM_GOOGLE_SERVICES_JSON" to (firebaseValues != null),
    "SLIPSTREAM_WAKE_RELAY_URL" to wakeRelayUrl.isNotEmpty(),
    "SLIPSTREAM_HUB_URL" to hubUrl.isNotEmpty(),
)
val checkReleaseSettings = tasks.register("checkReleaseSettings") {
    doLast {
        val missing = releaseSettings.filterValues { !it }.keys
        check(missing.isEmpty()) { "Missing required release variables: ${missing.joinToString()}" }
    }
}
tasks.matching { it.name in setOf("packageRelease", "packageReleaseBundle") }.configureEach {
    dependsOn(checkReleaseSettings)
}

dependencies {
    implementation(project(":core"))
    implementation(platform("androidx.compose:compose-bom:2024.10.01"))
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.ui:ui-tooling-preview")
    implementation("androidx.activity:activity-compose:1.9.3")
    // Newer than the 1.1.0 that a transitive dependency pulls in; the notification-permission launcher in
    // MainActivity (registerForActivityResult) needs fragment >= 1.3.0 (lintVitalRelease).
    implementation("androidx.fragment:fragment-ktx:1.8.5")
    implementation("androidx.lifecycle:lifecycle-viewmodel-compose:2.8.7")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.8.7")
    implementation("androidx.work:work-runtime-ktx:2.10.0")
    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.core:core-splashscreen:1.0.1")
    implementation("com.google.android.gms:play-services-code-scanner:16.1.0")
    // Asks for access to the user's own Google Drive (docs/CLOUD.md). Play services keeps the tokens.
    implementation("com.google.android.gms:play-services-auth:21.4.0")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.9.0")
    // Slipstream push wake: FCM data messages only (no analytics). Initialised only when the build
    // has Firebase values (docs/PUSH_WAKE_SETUP.md).
    implementation(platform("com.google.firebase:firebase-bom:33.7.0"))
    implementation("com.google.firebase:firebase-messaging")

    testImplementation("junit:junit:4.13.2")
    // The pretended Drive.
    testImplementation(testFixtures(project(":core")))
    // Runs the phone database on Android's own SQLite classes.
    testImplementation("org.robolectric:robolectric:4.14.1")
}
