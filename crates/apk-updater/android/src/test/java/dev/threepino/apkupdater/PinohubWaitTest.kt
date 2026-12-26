package dev.threepino.apkupdater

import dev.threepino.apkupdater.PinohubWait.Step
import org.junit.Assert.assertEquals
import org.junit.Test

class PinohubWaitTest {
  @Test
  fun waitsWhileItDownloads() {
    assertEquals(Step.Wait, PinohubWait.step("downloading", "", 0))
  }

  @Test
  fun aHeldDownloadIsItsOwnStep() {
    assertEquals(Step.Downloaded, PinohubWait.step("downloaded", "", 0))
  }

  @Test
  fun installingEndsTheWait() {
    assertEquals(Step.Installing, PinohubWait.step("installing", "", 0))
    assertEquals(Step.Installing, PinohubWait.step("done", "", 0))
  }

  @Test
  fun aFailureGivesItsReason() {
    assertEquals(Step.Failed("bad_signature"), PinohubWait.step("failed", "bad_signature", 0))
    assertEquals(Step.Failed("install_failed"), PinohubWait.step("failed", "", 0))
  }

  @Test
  fun aFewMissedAnswersAreWaitedOut() {
    assertEquals(Step.Wait, PinohubWait.step(null, null, 1))
    assertEquals(Step.Wait, PinohubWait.step(null, null, PinohubWait.MAX_MISSES - 1))
    assertEquals(Step.Failed("no_answer"), PinohubWait.step(null, null, PinohubWait.MAX_MISSES))
  }

  @Test
  fun aForgottenInstallIsLost() {
    assertEquals(Step.Failed("lost"), PinohubWait.step("", "", 0))
  }
}
