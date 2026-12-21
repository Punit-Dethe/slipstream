plugins {
    `java-test-fixtures`
    id("org.jetbrains.kotlin.jvm")
    id("org.jetbrains.kotlin.plugin.serialization")
}

kotlin { compilerOptions { jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17) } }
java {
    sourceCompatibility = JavaVersion.VERSION_17
    targetCompatibility = JavaVersion.VERSION_17
}

dependencies {
    implementation("org.jetbrains.kotlinx:kotlinx-serialization-json:1.7.3")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-core:1.9.0")
    testFixturesImplementation("org.jetbrains.kotlinx:kotlinx-serialization-json:1.7.3")
    testImplementation(kotlin("test"))
    // The SQLite of Android 11, the oldest supported version, so the tests accept nothing newer.
    testImplementation("org.xerial:sqlite-jdbc:3.28.0")
}

tasks.test {
    useJUnitPlatform()
    // The wire examples are shared with the computers.
    val fixtures = rootProject.projectDir.resolve("../docs/fixtures")
    inputs.dir(fixtures)
    systemProperty("wireFixtures", fixtures.canonicalPath)
    System.getProperty("fixtureDir")?.let { systemProperty("fixtureDir", it) }
    testLogging { events("passed", "failed"); exceptionFormat = org.gradle.api.tasks.testing.logging.TestExceptionFormat.FULL }
}
