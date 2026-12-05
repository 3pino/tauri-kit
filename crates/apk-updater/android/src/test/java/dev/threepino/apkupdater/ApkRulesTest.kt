package dev.threepino.apkupdater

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
}
