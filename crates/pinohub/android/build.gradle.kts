import org.jetbrains.kotlin.gradle.dsl.JvmTarget
import java.util.Properties

plugins {
    id("com.android.library")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "dev.threepino.pinohub"
    compileSdk = 36

    defaultConfig {
        minSdk = 24
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_1_8
        targetCompatibility = JavaVersion.VERSION_1_8
    }

    testOptions {
        unitTests.isReturnDefaultValues = true
    }
}

kotlin {
    compilerOptions {
        jvmTarget = JvmTarget.JVM_1_8
    }
}

// Library versions live in gradle-versions.properties at the crate root
val versions = Properties().apply { file("../gradle-versions.properties").inputStream().use { load(it) } }

dependencies {
    implementation("androidx.core:core-ktx:${versions.getProperty("androidx.core")}")
    implementation(project(":tauri-android"))
    testImplementation("junit:junit:${versions.getProperty("junit")}")
    // org.json is only stubs in the unit tests of Android; the real one is for the parsing tests
    testImplementation("org.json:json:${versions.getProperty("json")}")
}
