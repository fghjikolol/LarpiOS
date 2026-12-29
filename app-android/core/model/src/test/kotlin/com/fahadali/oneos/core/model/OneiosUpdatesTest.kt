package com.fahadali.oneos.core.model

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Automatic update checks ([OneiosAppReleases], [OneiosUpdates]) and one-tap bug report text ([OneiosBugReport]):
 * docs/oneios.md, 2026-11-28.
 */
class OneiosUpdatesTest {
    @Test
    fun appComesBeforeCachedRuntimeAndKernelUntilInstalledOrSnoozed() {
        val apk = OneiosAppReleases.parse(releaseJson())!!.update("a".repeat(64))
        val all = OneiosUpdates.of("0.1.41", "0.1.42", null, 249, apk, hostedKernelActive = true)
        fun priority(checking: Boolean = false, installing: Boolean = false, snoozed: String? = null, code: Int = 249) =
            OneiosUpdates.priority(checking, installing, AppUpdatePolicy.shouldShowBanner(apk, code, snoozed, false))

        val checking = priority(checking = true)
        assertEquals(OneiosUpdates.Priority.CHECKING, checking)
        assertFalse(all.copy(app = null).forPriority(checking).any)
        assertEquals(OneiosUpdates.Priority.APP, priority())
        assertEquals(OneiosUpdates.Available(app = "0.5.121"), all.forPriority(priority()))
        val later = AppUpdatePolicy.snoozeKey(apk)
        assertEquals(OneiosUpdates.Priority.APP, priority(installing = true, snoozed = later))
        assertEquals(OneiosUpdates.Priority.SYSTEM, priority(snoozed = later))
        assertEquals(all.copy(app = null), all.forPriority(priority(snoozed = later)))
        assertEquals(all.copy(app = null), all.forPriority(priority(code = apk.versionCode)))
        // A failed check without an APK or a runtime-only release must not strand a cached runtime.
        val runtime = OneiosUpdates.Available(runtime = "0.1.42")
        assertEquals(runtime, runtime.forPriority(OneiosUpdates.priority(false, false, false)))
    }

    private fun releaseJson(
        tag: String = "v0.1.42",
        apk: String = "OneOS-oneios-0.5.121-debug.apk",
        size: Long = 12_345_678L,
        body: String = "OneOS app: versionName **0.5.121**, versionCode **250**",
        includeSha: Boolean = true,
        repo: String = OneiosReleases.REPO,
    ): String {
        val base = "https://github.com/$repo/releases/download/$tag"
        val shaEntry = if (includeSha) """,{"name":"$apk.sha256","size":100,"browser_download_url":"$base/$apk.sha256"}""" else ""
        return """{"tag_name":"$tag","body":"$body","assets":[{"name":"$apk","size":$size,"browser_download_url":"$base/$apk"}$shaEntry]}"""
    }

    @Test
    fun prefersTheNewPackageAndRequiresOneUnambiguousApkAndItsChecksum() {
        val name = "OneiOS-0.5.251-debug.apk"
        val json = releaseJson(apk = name, body = "OneiOS APK versionCode **380**")
        fun withAssets(other: String) = json.replace("]}", "," + other.substringAfter("\"assets\":["))
        val mixed = withAssets(releaseJson())
        val parsed = requireNotNull(OneiosAppReleases.parse(mixed))
        assertEquals(name, parsed.assetName)
        assertEquals("0.5.251", parsed.versionName)
        assertEquals(380, parsed.versionCode)
        assertEquals(parsed.url + ".sha256", parsed.sha256Url)
        assertNull(OneiosAppReleases.parse(withAssets(releaseJson(apk = "OneiOS-0.5.252-debug.apk"))))
        assertNull(OneiosAppReleases.parse(releaseJson(apk = name, includeSha = false)))
        assertNull(OneiosAppReleases.parse(releaseJson(apk = "OneiOS-0.5.251-probe-debug.apk")))
        assertNull(OneiosAppReleases.parse(releaseJson(apk = "OneiOS-0.5.251-debug.apk.bak")))
    }

    @Test
    fun parsesOneiosAppReleaseAndRejectsIncompleteOrForeignAssets() {
        val r = OneiosAppReleases.parse(releaseJson())
        assertNotNull(r)
        assertEquals("v0.1.42", r!!.tag)
        assertEquals("0.5.121", r.versionName)
        assertEquals(250, r.versionCode)
        assertEquals("OneOS-oneios-0.5.121-debug.apk", r.assetName)
        assertEquals(12_345_678L, r.bytes)
        val u = r.update("A".repeat(64))
        assertEquals(250, u.versionCode)
        assertEquals("0.5.121", u.versionName)
        assertEquals("a".repeat(64), u.sha256)
        assertEquals("OneiOS release v0.1.42", u.notes)

        // Missing .sha256, missing versionCode in notes, or foreign repo: refused.
        assertNull(OneiosAppReleases.parse(releaseJson(includeSha = false)))
        assertNull(OneiosAppReleases.parse(releaseJson(body = "no version code here")))
        assertNull(OneiosAppReleases.parse(releaseJson(repo = "other/OneiOS")))
    }

    @Test
    fun stableRuntimeAndApkAreSelectedIndependently() {
        fun flagged(json: String, key: String) = json.dropLast(1) + ",\"$key\":true}"
        val runtimeOnly = releaseJson(tag = "v0.1.69", apk = "oneios-runtime-0.1.69-arm64.tar.zst")
        val olderApk = releaseJson(tag = "v0.1.64")
        val laterTagButLowerApk = releaseJson(tag = "v0.1.67", body = "versionCode **249**")
        val newApk = releaseJson(tag = "v0.1.70", body = "versionCode **251**")
        val prerelease = flagged(newApk, "prerelease")
        val draft = flagged(newApk, "draft")
        val result = OneiosAppReleases.recent("[$draft,$prerelease,$runtimeOnly,$laterTagButLowerApk,$olderApk]").getOrThrow()
        assertEquals("0.1.69", result.runtime?.version)
        assertEquals("v0.1.64", result.app?.tag)
        assertEquals(250, result.app?.versionCode)
        val appOnly = OneiosAppReleases.recent("[$newApk,$runtimeOnly]").getOrThrow()
        assertEquals("0.1.69", appOnly.runtime?.version)
        assertEquals(251, appOnly.app?.versionCode)
        assertNull(OneiosAppReleases.recent("[$runtimeOnly]").getOrThrow().app)
        assertTrue(OneiosAppReleases.recent("{}").isFailure)
        assertNull(OneiosAppReleases.parse(olderApk.replace("/download/v0.1.64/", "/download/v0.1.63/")))
    }

    @Test
    fun combinesRuntimeKernelAndAppUpdatesAndRateLimitsHourly() {
        val apk = OneiosAppReleases.parse(releaseJson())!!.update("a".repeat(64))
        // All three due (newer runtime implies kernel may need rebuild too).
        val all = OneiosUpdates.of("0.1.41", "0.1.42", null, 249, apk, hostedKernelActive = true)
        assertTrue(all.any)
        assertTrue(all.needsPage)
        assertEquals("0.1.42", all.runtime)
        assertEquals(OneiosUpdates.KERNEL_NEXT, all.kernel)
        assertEquals("0.5.121", all.app)
        assertTrue(all.line!!, all.line!!.contains("runtime 0.1.42") && all.line!!.contains("kernel") && all.line!!.contains("app 0.5.121"))

        // Only app newer -> does not need iOS page.
        val appOnly = OneiosUpdates.of("0.1.42", "0.1.42", null, 249, apk, hostedKernelActive = true)
        assertTrue(appOnly.any)
        assertFalse(appOnly.needsPage)
        assertEquals("Update available: app 0.5.121", appOnly.line)

        // Only kernel due.
        val kernelOnly = OneiosUpdates.of("0.1.42", "0.1.42", "xnu-12377", 250, apk, hostedKernelActive = true)
        assertTrue(kernelOnly.any)
        assertTrue(kernelOnly.needsPage)
        assertEquals("Update available: kernel xnu-12377", kernelOnly.line)

        // Nothing due.
        val none = OneiosUpdates.of("0.1.42", "0.1.42", null, 250, apk, hostedKernelActive = true)
        assertFalse(none.any)
        assertNull(none.line)

        val native = OneiosUpdates.of("0.1.41", "0.1.42", "xnu-12377", 249, apk, hostedKernelActive = false)
        assertEquals(listOf("runtime 0.1.42", "app 0.5.121"), native.parts)
        assertTrue(native.needsPage)
        assertFalse(OneiosUpdates.of("0.1.42", "0.1.42", "xnu-12377", 250, apk, hostedKernelActive = false).any)

        // Hourly rate limit + 10 min failure backoff.
        val t0 = 10_000_000L
        assertFalse(OneiosUpdates.checkDue(t0 + 59 * 60_000L, t0, 0L))
        assertTrue(OneiosUpdates.checkDue(t0 + OneiosUpdates.CHECK_EVERY_MS, t0, 0L))
        assertFalse(OneiosUpdates.checkDue(t0 + OneiosUpdates.CHECK_EVERY_MS, 0L, t0 + OneiosUpdates.CHECK_EVERY_MS + 1))
        assertTrue(OneiosUpdates.checkDue(t0 + 1000L, t0, t0 + 999_999L, force = true))
        // Paused by the user: never due by itself, not even at the first start; their tap still looks.
        assertFalse(OneiosUpdates.checkDue(t0 + OneiosUpdates.CHECK_EVERY_MS, t0, 0L, paused = true))
        assertFalse(OneiosUpdates.checkDue(t0 + OneiosUpdates.CHECK_EVERY_MS, 0L, 0L, paused = true))
        assertTrue(OneiosUpdates.checkDue(t0 + 1000L, t0, t0 + 999_999L, force = true, paused = true))
    }

    @Test
    fun bugReportFormatsVersionsAndSessionSummaryWithoutPersonalData() {
        val v = OneiosBugReport.Versions(
            appName = "0.5.121",
            appCode = 250,
            phoneModel = "SM-S928B",
            phoneDevice = "e3q",
            androidRelease = "15",
            androidBuild = "AP3A.240905.015",
            runtimeVersion = "0.1.42",
            imageVersion = "27.0.1",
            imageBuild = "24A446",
            imageKernel = "xnu-old",
            runtimeKernel = "xnu-new",
        )
        val lines = OneiosBugReport.versionLines(v)
        assertTrue(lines.any { it.contains("OneiOS 0.5.121 (versionCode 250)") })
        assertTrue(lines.any { it.contains("SM-S928B (e3q)") })
        assertTrue(lines.any { it.contains("Runtime: 0.1.42") })
        assertTrue(lines.any { it.contains("Image: iOS 27.0.1 (24A446)") })
        assertTrue(lines.any { it.contains("Kernel: image xnu-old, runtime xnu-new") })

        val summary = OneiosLogs.summarize(listOf("xnuhost: boot ok", "xnuhost: exit 0"))
        val md = OneiosBugReport.issueMarkdown(v, summary, logName = "xnuhost-session.log", iosLogIncluded = true)
        assertTrue(md.contains("### Environment"))
        assertTrue(md.contains("### Last session summary"))
        assertTrue(md.contains("`xnuhost-session.log`"))
        assertTrue(md.contains("ioslog-last-boot.txt"))
    }
}
