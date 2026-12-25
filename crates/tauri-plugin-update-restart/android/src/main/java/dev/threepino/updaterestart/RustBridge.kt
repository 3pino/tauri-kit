package dev.threepino.updaterestart

/** The JNI functions of the Rust side (`src/android.rs`), in the app's library. */
internal object RustBridge : RustSide {
    /** The Kotlin plugin has been made, which only the loaded library does: missing functions are then a fault. */
    @Volatile
    var pluginMade = false

    private external fun nativeStatus(): String?

    private external fun nativePrepare(confirmed: String): String?

    override fun status(): String? = whenLoaded { nativeStatus() }

    override fun prepare(confirmed: String): String? = whenLoaded { nativePrepare(confirmed) }

    /** Null while the library is not loaded: no screen has been made in this process, so there is nothing to ask. */
    private fun whenLoaded(call: () -> String?): String? = try {
        call()
    } catch (e: UnsatisfiedLinkError) {
        check(!pluginMade) { "the plugin's native functions are missing: ${e.message}" }
        null
    }
}
