# Applied by R8 in the app that consumes the AAR. JNA finds structures, callbacks
# and native methods by reflection, by name.
-keep class com.sun.jna.** { *; }
-keepclassmembers class * extends com.sun.jna.** { public *; }
-keep class io.github.r1b2ns.stackcore.** { *; }
# Desktop-only parts of JNA.
-dontwarn java.awt.**
