package dev.threepino.apkupdater

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class UrlRulesTest {
  private val rules = UrlRules("3pino/offsave")

  @Test
  fun releaseAssetsOfThisRepositoryAreAllowed() {
    assertTrue(rules.isAllowed("https://github.com/3pino/offsave/releases/download/v0.2.0/offsave_0.2.0_android-arm64.apk"))
  }

  @Test
  fun eachRepositoryAllowsOnlyItsOwnAssets() {
    val other = UrlRules("3pino/fixplor")
    assertTrue(other.isAllowed("https://github.com/3pino/fixplor/releases/download/v1/a.apk"))
    assertFalse(other.isAllowed("https://github.com/3pino/offsave/releases/download/v1/a.apk"))
    assertEquals("https://github.com/3pino/fixplor/releases/latest", other.latestUrl)
  }

  @Test
  fun tagIsReadFromTheLatestReleaseRedirect() {
    assertEquals("v0.3.5", rules.tagFromLocation("https://github.com/3pino/offsave/releases/tag/v0.3.5"))
    assertNull(rules.tagFromLocation(null))
    assertNull(rules.tagFromLocation("https://github.com/3pino/other/releases/tag/v1"))
    assertNull(rules.tagFromLocation("https://evil.example/3pino/offsave/releases/tag/v1"))
    assertNull(rules.tagFromLocation("https://github.com/3pino/offsave/releases/tag/v1/../x"))
    assertNull(rules.tagFromLocation("https://github.com/login?return_to=x"))
  }

  @Test
  fun aDotInTheRepositoryNameIsNotAWildcard() {
    val dotted = UrlRules("3pino/a.b")
    assertTrue(dotted.isAllowed("https://github.com/3pino/a.b/releases/download/v1/a.apk"))
    assertFalse(dotted.isAllowed("https://github.com/3pino/axb/releases/download/v1/a.apk"))
    assertNull(dotted.tagFromLocation("https://github.com/3pino/axb/releases/tag/v1"))
  }

  @Test
  fun everythingElseIsRejected() {
    assertFalse(rules.isAllowed("http://github.com/3pino/offsave/releases/download/v1/a.apk"))
    assertFalse(rules.isAllowed("https://github.com/3pino/other/releases/download/v1/a.apk"))
    assertFalse(rules.isAllowed("https://evil.example/3pino/offsave/releases/download/v1/a.apk"))
    assertFalse(rules.isAllowed("https://github.com/3pino/offsave/releases/download/v1/a.exe"))
    assertFalse(rules.isAllowed("https://github.com/3pino/offsave/releases/download/../../x/y/a.apk"))
    assertFalse(rules.isAllowed("https://github.com/3pino/offsave/releases/download/@evil.example/a.apk"))
    assertFalse(rules.isAllowed("https://github.com/3pino/offsave/releases/download/v1/a b.apk"))
  }

  @Test
  fun aBadRepositoryIsRefused() {
    for (bad in listOf("", "offsave", "3pino/", "/offsave", "3pino/offsave/x", "../offsave", "3pino/..", "3pino/a b", "3pino/a@b")) {
      assertThrows(bad, IllegalArgumentException::class.java) { UrlRules(bad) }
    }
  }

  @Test
  fun theTagOfAnAllowedApk() {
    assertEquals("v0.2.0", rules.tagOf("https://github.com/3pino/offsave/releases/download/v0.2.0/offsave_0.2.0_android-arm64.apk"))
    assertEquals("v0.4.0-beta.2", rules.tagOf("https://github.com/3pino/offsave/releases/download/v0.4.0-beta.2/offsave_0.4.0-beta.2_android-arm64.apk"))
    assertNull(rules.tagOf("https://github.com/3pino/fixplor/releases/download/v0.2.0/a.apk"))
    assertNull(rules.tagOf("https://github.com/3pino/offsave/releases/download/latest/a.apk"))
    assertNull(rules.tagOf("https://github.com/3pino/offsave/releases/download/v1.0.0/x/a.apk"))
  }
}
