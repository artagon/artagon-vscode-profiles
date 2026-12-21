## ADDED Requirements

### Requirement: Modern Java Runtimes & JDK 28 EA Preview Support
The Java profile overrides (`_overrides/java-gradle.jsonc`, `_overrides/java-maven.jsonc`, `_overrides/java-spring.jsonc`) SHALL configure `java.configuration.runtimes` for LTS/GA releases (`JavaSE-25`, `JavaSE-21`, `JavaSE-17`) with `${command:jenv.javaHome}` or `JAVA_HOME` fallback, and support version-gated Javac JDT LS compilation (`java.jdt.ls.javac.enabled`, `java.completion.engine`) for JDK 28 EA previews.

#### Scenario: Standard LTS runtime resolution
- **WHEN** a Java workspace targeting Java 17, 21, or 25 is opened
- **THEN** VS Code Java language server matches the appropriate runtime without configuration warnings.

#### Scenario: JDK 28 EA preview compilation
- **WHEN** a workspace opts into JDK 28 EA preview features
- **THEN** Javac-backed compilation activates without breaking standard language server features.

### Requirement: Fast Java Building & Language Server Acceleration
The Java settings overrides SHALL configure high-throughput JDT LS performance settings: parallel GC and heap allocation (`java.jdt.ls.vmargs`), AppCDS and shared index caching (`java.jdt.ls.appcds.enabled`, `java.sharedIndexes.enabled`), non-blocking autobuild (`java.autobuild.enabled`, `java.maxConcurrentBuilds`), automatic null analysis (`java.compile.nullAnalysis.mode`), and `java.project.resourceFilters` excluding build/VCS churn.

#### Scenario: Incremental compilation
- **WHEN** Java source files are modified
- **THEN** incremental compilation triggers asynchronously without blocking UI or language features.

### Requirement: Modern Gradle Integration and Build Server
The `java-gradle` and `java-spring` profiles SHALL enforce official `vscjava.vscode-gradle` tooling, purge legacy `richardwillis.vscode-gradle`, enable `java.gradle.buildServer.enabled`, separate Gradle daemon JDK (21/25/26) from target toolchains, and configure parallel/cached execution (`java.import.gradle.arguments`) with dedicated daemon heap (`java.import.gradle.jvmArguments`).

#### Scenario: Gradle build acceleration
- **WHEN** Gradle projects are imported or synchronized
- **THEN** the Gradle Build Server utilizes build caching and parallel execution for fast sync and compilation.
