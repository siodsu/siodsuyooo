# Keep the native bridge entry points (they are looked up by name from JNI).
-keepclasseswithmembers class * {
    native <methods>;
}
