plugins {
    id("com.android.library") version "8.9.2"
}

android {
    namespace = "org.openprox"
    compileSdk = 36
    defaultConfig {
        minSdk = 29
        consumerProguardFiles("consumer-rules.pro")
        ndk { abiFilters += listOf("arm64-v8a", "x86_64") }
    }
    externalNativeBuild {
        cmake { path = file("src/main/cpp/CMakeLists.txt") }
    }
}

// Keep the standalone build independent of Play services.
if (providers.gradleProperty("openproxNearby").orNull == "true") {
    android.sourceSets.getByName("main").java.srcDir("src/nearby/java")
    android.sourceSets.matching { it.name == "debug" || it.name == "release" }.configureEach {
        manifest.srcFile("src/nearby/AndroidManifest.xml")
    }
    dependencies { api("com.google.android.gms:play-services-nearby:19.5.1") }
}
