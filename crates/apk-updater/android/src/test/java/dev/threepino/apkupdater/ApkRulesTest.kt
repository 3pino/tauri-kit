package dev.threepino.apkupdater

import java.io.File
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ApkRulesTest {
  @Test
  fun aZipHeadIsAnApk() {
    assertTrue(ApkRules.looksLikeApk(byteArrayOf('P'.code.toByte(), 'K'.code.toByte(), 3, 4, 9)))
  }

  @Test
  fun anythingElseIsNot() {
    assertFalse(ApkRules.looksLikeApk("<html>".toByteArray()))
    assertFalse(ApkRules.looksLikeApk(byteArrayOf('P'.code.toByte(), 'K'.code.toByte())))
    assertFalse(ApkRules.looksLikeApk(byteArrayOf()))
  }

  @Test
  fun aDownloadClearedFromTheCacheIsGone() {
    val apk = File.createTempFile("update", ".apk")
    assertTrue(ApkRules.stillThere(apk))
    assertTrue(apk.delete())
    assertFalse(ApkRules.stillThere(apk))
  }
}
