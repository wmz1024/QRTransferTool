# Release builds do not shrink in this project (minifyEnabled false); the JNI class and
# its native methods are reached directly by name, so keep this empty instead of risking
# a future R8 pass renaming `com.qrtransfer.nativeapp.NativeReceiver`.
