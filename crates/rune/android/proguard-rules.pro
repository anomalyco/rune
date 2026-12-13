# Default R8 / ProGuard keep rules shipped by Rune's Android host.
# JNI (RegisterNatives / callbacks) and Android framework entry points
# access dev.rune.** classes and members indirectly.
-keep class dev.rune.** { *; }

# Kotlin emits compile-only JetBrains nullability annotations that are not
# dexed into Android runtime artifacts.
-dontwarn org.jetbrains.annotations.**
