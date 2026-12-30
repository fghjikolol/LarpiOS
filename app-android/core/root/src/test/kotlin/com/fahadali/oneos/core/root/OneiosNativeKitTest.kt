package com.fahadali.oneos.core.root

import com.fahadali.oneos.core.model.OneiosEngine
import com.fahadali.oneos.core.model.OneiosPatches
import com.fahadali.oneos.core.root.OneiosRoot.Verb
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.IOException

class OneiosNativeKitTest {
    private val installed = OneiosStatus.parse(
        listOf(
            "runtime 0.1.110 1 bin/xnuhost 1 0", "image 1 27.3 24C69 18900000000",
            "engine ikernel 1 1", "session none never",
        ),
    )

    private fun report(vararg changes: Pair<String, String>) = OneiosPatches.IDS.map { id ->
        "patch $id ${changes.toMap()[id] ?: "applied"} test"
    }

    // Both reports come from the 24C69 scan before any kit has been staged.
    private val noAddon = report(
        "addon" to "missing", "sapd-service" to "unknown", "sapd-mescal" to "unknown", "sapd-assets" to "unknown",
    )
    private val gpuOnly = report("sapd-service" to "missing", "sapd-mescal" to "missing", "sapd-assets" to "unknown")

    @Test
    fun phoneBuiltImageUsesTheVerifiedStageAndNeverRewritesTheImage() {
        for (build in listOf("24B156", "24C69")) for (before in listOf(noAddon, gpuOnly)) {
            val status = installed.copy(image = installed.image!!.copy(build = build))
            val calls = mutableListOf<Verb>()
            val line = OneiosNativeKit.ensure(status) { verb, args ->
                calls += verb
                when (verb) {
                    Verb.PATCHES -> {
                        assertTrue(args.isEmpty())
                        if (calls.size == 1) before else report()
                    }
                    Verb.SAPD_KIT -> {
                        assertEquals(listOf(OneiosRoot.SAPD_KIT_DIR), args)
                        listOf("kit placed 14 files in sapd-kit")
                    }
                    else -> error("unexpected $verb")
                }
            }
            assertEquals("kit placed 14 files in sapd-kit", line)
            assertEquals(listOf(Verb.PATCHES, Verb.SAPD_KIT, Verb.PATCHES), calls)
        }
    }

    @Test
    fun noWritesOutsideStoppedSupportedNativeInstalls() {
        for (st in listOf(
            installed.copy(image = null), installed.copy(runtime = null), installed.copy(checking = true),
            installed.copy(runtime = installed.runtime!!.copy(placeholder = true)),
            installed.copy(engine = OneiosEngine.XNU), installed.copy(engine = OneiosEngine.GUNYAH),
            installed.copy(image = installed.image!!.copy(build = "20F66")),
            installed.copy(ikernelAvailable = false), installed.copy(ikernelGpuHostAvailable = false),
            installed.copy(sessionOpen = true),
        )) {
            assertNull(OneiosNativeKit.ensure(st) { verb, _ -> error("unexpected $verb") })
        }
    }

    @Test
    fun existingPartialDisabledAndIndeterminateSourcesSurvive() {
        for (before in listOf(
            report(), report("sapd-assets" to "missing"), report("sapd-service" to "missing"),
            gpuOnly.map { it.replace("conf applied", "conf missing") },
            gpuOnly.map { it.replace("conf applied", "conf unknown") },
            noAddon.map { it.replace("addon missing", "addon unknown") },
        )) {
            assertNull(OneiosNativeKit.ensure(installed) { verb, _ ->
                assertEquals(Verb.PATCHES, verb)
                before
            })
        }
    }

    @Test
    fun badInventoryRefusalAndFailedVerificationNeverClaimSuccess() {
        for ((before, fetched, after) in listOf(
            Triple(noAddon.dropLast(1), emptyList(), report()),
            Triple(noAddon, listOf("kit none unavailable"), report()),
            Triple(noAddon, emptyList(), report()),
            Triple(gpuOnly, listOf("kit placed 14 files in sapd-kit"), report("sapd-assets" to "missing")),
        )) {
            var reads = 0
            val result = runCatching {
                OneiosNativeKit.ensure(installed) { verb, _ ->
                    when (verb) {
                        Verb.PATCHES -> if (reads++ == 0) before else after
                        Verb.SAPD_KIT -> fetched
                        else -> error("unexpected $verb")
                    }
                }
            }
            assertTrue(result.exceptionOrNull() is IOException)
        }
    }

    @Test
    fun staleKitMissingAnisettedTriggersAtomicReplace() {
        val stale = OneiosPatches.IDS.map { id ->
            if (id == "sapd-service") "patch sapd-service missing sapd-kit/oneios-anisetted is missing (refresh the SAPD kit for Apple ID)"
            else "patch $id applied test"
        }
        val calls = mutableListOf<Pair<Verb, List<String>>>()
        val line = OneiosNativeKit.ensure(installed) { verb, args ->
            calls += verb to args
            when (verb) {
                Verb.PATCHES -> if (calls.size == 1) stale else report()
                Verb.SAPD_KIT -> listOf("kit placed 15 files in sapd-kit")
                else -> error("unexpected $verb")
            }
        }
        assertEquals("kit placed 15 files in sapd-kit", line)
        assertEquals(
            listOf(
                Verb.PATCHES to emptyList(),
                Verb.SAPD_KIT to listOf(OneiosRoot.SAPD_KIT_DIR, "replace"),
                Verb.PATCHES to emptyList(),
            ),
            calls,
        )
    }

    @Test
    fun legacyImageSidecarMissingNacAndHyphenStrippedDetailTriggerAtomicReplace() {
        for (detail in listOf(
            "image/kernel.kc.gpuaddon is missing oneios-anisetted, oneios-fairplayd or AOSKit_x86_64 (refresh the SAPD kit for Apple ID)",
            "image/kernel.kc.gpuaddon is missing oneiosanisetted, oneiosfairplayd or AOSKit_x86_64 (refresh the SAPD kit for Apple ID)",
        )) {
            val stale = OneiosPatches.IDS.map { id ->
                if (id == "sapd-service") "patch sapd-service missing $detail"
                else "patch $id applied test"
            }
            val calls = mutableListOf<Pair<Verb, List<String>>>()
            val line = OneiosNativeKit.ensure(installed) { verb, args ->
                calls += verb to args
                when (verb) {
                    Verb.PATCHES -> if (calls.size == 1) stale else report()
                    Verb.SAPD_KIT -> listOf("kit placed 16 files in sapd-kit")
                    else -> error("unexpected $verb")
                }
            }
            assertEquals("kit placed 16 files in sapd-kit", line)
            assertEquals(
                listOf(
                    Verb.PATCHES to emptyList(),
                    Verb.SAPD_KIT to listOf(OneiosRoot.SAPD_KIT_DIR, "replace"),
                    Verb.PATCHES to emptyList(),
                ),
                calls,
            )
        }
    }

    // iOS 27.3 alone in the native root, without an image set beside it.
    private val nativeOnly = installed.copy(image = null, nativeVersion = "27.3", nativeBuild = "24C69")

    private fun importKit(st: OneiosStatus, kit: List<String>, patches: List<String> = report()): Pair<String, List<Verb>> {
        val calls = mutableListOf<Verb>()
        val text = OneiosNativeKit.importKit(st) { verb, args ->
            calls += verb
            when (verb) {
                Verb.SAPD_KIT -> kit.also { assertEquals(listOf(OneiosRoot.SAPD_KIT_DIR, "replace"), args) }
                Verb.PATCHES -> patches
                Verb.SAPD_PLACE -> listOf("sapd placed kernel.kc.gpuaddon 1").also { assertEquals(listOf(OneiosRoot.SAPD_KIT_DIR), args) }
                else -> error("unexpected $verb")
            }
        }
        return text to calls
    }

    @Test
    fun askedImportGoesWhereTheSessionReadsIt() {
        val kit = listOf("kit placed 16 files in sapd-kit")
        fun service(detail: String) = report().map { if (it.startsWith("patch sapd-service ")) "patch sapd-service applied $detail" else it }
        val fromKit = service("sapd-kit/sapd-ios is staged for native iKernel")
        val fromImage = service("image/kernel.kc.gpuaddon carries sapd")
        // A native installation without an image: the kit alone, and nothing asks for a set that is not there.
        val (text, calls) = importKit(nativeOnly, kit)
        assertTrue(text, "(16 files)" in text && "iCloud" !in text)
        assertEquals(listOf(Verb.SAPD_KIT), calls)
        // iKernel beside an image: into the image only when that carries a service iKernel would use first.
        assertEquals(listOf(Verb.SAPD_KIT, Verb.PATCHES), importKit(installed, kit, fromKit).second)
        assertEquals(listOf(Verb.SAPD_KIT, Verb.PATCHES, Verb.SAPD_PLACE), importKit(installed, kit, fromImage).second)
        // Hosted XNU reads the image alone.
        assertEquals(
            listOf(Verb.SAPD_KIT, Verb.PATCHES, Verb.SAPD_PLACE),
            importKit(installed.copy(engine = OneiosEngine.XNU), kit, fromKit).second,
        )
    }

    @Test
    fun askedImportSaysWhatWillNotWork() {
        val kit = listOf("kit placed 15 files in sapd-kit", "kit-note no-icloud")
        assertTrue("iCloud sign-in is refused" in importKit(nativeOnly, kit).first)
        val off = report("conf" to "missing")
        assertTrue("turned off in Switches" in importKit(installed, kit, off).first)
        for (none in listOf(listOf("kit none no kit release"), emptyList())) {
            assertTrue(runCatching { importKit(nativeOnly, none) }.exceptionOrNull() is IOException)
        }
    }

    @Test
    fun askedImportNeedsAStoppedIosWithItsRuntime() {
        assertTrue(OneiosNativeKit.canImport(nativeOnly) && OneiosNativeKit.canImport(installed))
        for (st in listOf(
            installed.copy(image = null), nativeOnly.copy(runtime = null), nativeOnly.copy(sessionOpen = true),
            nativeOnly.copy(checking = true),
            installed.copy(engine = OneiosEngine.GUNYAH), installed.copy(runtime = installed.runtime!!.copy(placeholder = true)),
        )) {
            assertTrue(!OneiosNativeKit.canImport(st))
            assertTrue(runCatching { OneiosNativeKit.importKit(st) { verb, _ -> error("unexpected $verb") } }.exceptionOrNull() is IOException)
        }
    }
}
