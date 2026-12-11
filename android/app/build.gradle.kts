plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

val releaseSigning = listOf(
    providers.environmentVariable("ANDROID_KEYSTORE_PATH").orNull,
    providers.environmentVariable("ANDROID_KEYSTORE_PASSWORD").orNull,
    providers.environmentVariable("ANDROID_KEY_ALIAS").orNull,
    providers.environmentVariable("ANDROID_KEY_PASSWORD").orNull,
)
val hasReleaseSigning = releaseSigning.all { !it.isNullOrBlank() }
val releaseRequested = gradle.startParameter.taskNames.any { it.contains("release", ignoreCase = true) }
val generatedLicenseAssets = layout.buildDirectory.dir("generated/projectLicenseAssets")
val copyProjectLicense by tasks.registering(Copy::class) {
    from(rootProject.file("../LICENSE"))
    into(generatedLicenseAssets)
    rename { "LICENSE.txt" }
}

if (releaseRequested && !hasReleaseSigning) {
    error("Release builds require ANDROID_KEYSTORE_PATH, ANDROID_KEYSTORE_PASSWORD, ANDROID_KEY_ALIAS, and ANDROID_KEY_PASSWORD")
}

gradle.taskGraph.whenReady {
    val createsReleaseArtifact = allTasks.any { task ->
        task.name in setOf("assembleRelease", "bundleRelease", "packageRelease") ||
            task.name.startsWith("packageRelease")
    }
    if (createsReleaseArtifact && !hasReleaseSigning) {
        error("Release artifacts require ANDROID_KEYSTORE_PATH, ANDROID_KEYSTORE_PASSWORD, ANDROID_KEY_ALIAS, and ANDROID_KEY_PASSWORD")
    }
}

android {
    namespace = "dev.secondscreen.client"
    compileSdk = 36

    defaultConfig {
        applicationId = "dev.secondscreen.client"
        minSdk = 29
        targetSdk = 36
        versionCode = 1
        versionName = "0.1.0"
    }

    sourceSets {
        getByName("main") {
            assets.srcDir(generatedLicenseAssets)
        }
    }

    signingConfigs {
        create("release") {
            if (hasReleaseSigning) {
                storeFile = file(releaseSigning[0]!!)
                storePassword = releaseSigning[1]
                keyAlias = releaseSigning[2]
                keyPassword = releaseSigning[3]
            }
        }
    }

    buildTypes {
        getByName("release") {
            if (hasReleaseSigning) signingConfig = signingConfigs.getByName("release")
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }
}

dependencies {
    testImplementation("junit:junit:4.13.2")
}

tasks.named("preBuild").configure {
    dependsOn(copyProjectLicense)
}

