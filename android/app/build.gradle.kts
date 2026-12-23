plugins {
    id("com.android.application") version "9.4.1"
}

android {
    namespace = "app.vano"
    compileSdk = 37
    defaultConfig {
        applicationId = "app.vano"
        minSdk = 35
        targetSdk = 37
        versionCode = 1
        versionName = "0.1"
    }
    sourceSets["main"].jniLibs.srcDir(layout.buildDirectory.dir("rust").get().asFile)
}

val rust = tasks.register<Exec>("rust") {
    val output = layout.buildDirectory.dir("rust")
    workingDir(rootProject.projectDir)
    environment("PATH", System.getenv("HOME") + "/.cargo/bin:" + System.getenv("PATH"))
    val ndk = androidComponents.sdkComponents.sdkDirectory.get().dir("ndk/29.0.14206865").asFile.absolutePath
    environment("ANDROID_NDK_HOME", ndk)
    environment("ANDROID_NDK", ndk)
    // Compilar Opus para cada ABI, sin buscar bibliotecas del equipo de compilación.
    environment("OPUS_STATIC", "1")
    environment("OPUS_NO_PKG", "1")
    environment("CMAKE_POLICY_VERSION_MINIMUM", "3.5")
    commandLine("cargo", "ndk", "-t", "arm64-v8a", "-t", "x86_64", "-P", "35",
        "-o", output.get().asFile, "build", "--locked", "-p", "vano-android")
    if (project.hasProperty("vanoTone")) args("--features", "test-tone")
}
tasks.named("preBuild") { dependsOn(rust) }

dependencies {
    testImplementation("junit:junit:4.13.2")
    testImplementation("org.mockito:mockito-core:5.18.0")
}
