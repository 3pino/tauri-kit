package dev.threepino.updaterestart

import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import java.security.MessageDigest

/**
 * What the provider and pinohub's client agree on. `call(method, arg)` answers a `Bundle` with the version `v` and
 * `reply`, a JSON object with `result`. The version is raised only when an old reader would misread.
 */
internal object Contract {
    const val VERSION = 1

    /** `{ result: "status", status }` */
    const val STATUS = "status"

    /** The argument is the `mark` of the status whose work the user agreed to interrupt. */
    const val PREPARE = "prepare"

    const val PINOHUB_PACKAGE = "dev.pinohub.app"

    /** The signing certificate of the genuine pinohub (SHA-256, lower-case hex). Same as tauri-plugin-pinohub's. */
    const val PINOHUB_CERT = "2b0856cd4386f55663dc70990758ed3e7ad82a8e59c2a1ef8b0e48983ce6ca96"

    fun authority(pkg: String): String = "$pkg.updaterestart"

    /**
     * Whether [caller] (`callingPackage`, which Android has checked against the caller's uid) is the genuine pinohub:
     * its package, and its signer among [signers] of that package.
     */
    fun isPinohub(caller: String?, signers: () -> List<String>): Boolean =
        caller == PINOHUB_PACKAGE && signers().any { it.equals(PINOHUB_CERT, ignoreCase = true) }

    /** The signing certificates (SHA-256, lower-case hex) of an installed package; empty if it is not installed. */
    fun signers(context: Context, pkg: String): List<String> = runCatching {
        val pm = context.packageManager
        val info = if (Build.VERSION.SDK_INT >= 33) {
            pm.getPackageInfo(pkg, PackageManager.PackageInfoFlags.of(PackageManager.GET_SIGNING_CERTIFICATES.toLong()))
        } else {
            @Suppress("DEPRECATION")
            pm.getPackageInfo(pkg, PackageManager.GET_SIGNING_CERTIFICATES)
        }
        val signing = info.signingInfo ?: return@runCatching emptyList()
        val signatures = if (signing.hasMultipleSigners()) signing.apkContentsSigners else signing.signingCertificateHistory
        signatures.map { signature ->
            MessageDigest.getInstance("SHA-256").digest(signature.toByteArray()).joinToString("") { "%02x".format(it) }
        }
    }.getOrDefault(emptyList())
}
