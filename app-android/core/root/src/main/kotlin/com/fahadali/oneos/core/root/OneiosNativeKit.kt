package com.fahadali.oneos.core.root

import com.fahadali.oneos.core.model.OneiosEngine
import com.fahadali.oneos.core.model.OneiosPatches
import com.fahadali.oneos.core.model.OneiosPatches.State
import java.io.IOException

/** Native iKernel can read a verified kit beside the image without rewriting the hosted sidecar. */
object OneiosNativeKit {
    private val pieces = listOf("sapd-service", "sapd-mescal", "sapd-assets")

    /**
     * Use root's current status on the staging worker. Phone-built images have no file-picker receipt.
     * The caller reports optional failures separately from the completed runtime or image installation.
     */
    fun ensure(
        status: OneiosStatus,
        root: (OneiosRoot.Verb, List<String>) -> List<String>,
    ): String? {
        if (status.sessionOpen || status.checking || status.runtime?.placeholder != false ||
            status.engine != OneiosEngine.IKERNEL || !status.ikernelReady ||
            status.image?.build !in setOf("24B156", "24C69")
        ) return null

        fun read() = OneiosPatches.parse(root(OneiosRoot.Verb.PATCHES, emptyList()))
            ?.takeIf { report -> report.items.map { it.id } == OneiosPatches.IDS }
            ?: throw IOException("The native service inventory was incomplete.")

        val before = read()
        if (before.item("conf")?.state != State.APPLIED) return null
        // With no sidecar the scanner cannot inspect any members. With a GPU-only
        // add-on it sees the two missing components and cannot inspect the assets.
        // Also refresh a stale sapd-kit or legacy image add-on/overlay that lacks oneios-anisetted,
        // oneios-fairplayd, or NAC slices (AOSKit_x86_64 / AppleAccount_26A434). Match both
        // hyphenated and hyphen-stripped tokens in case an older oneios_root.sh ran clean_text.
        val staleAnisette = before.item("sapd-service")?.let {
            it.state == State.MISSING && (
                it.detail.contains("oneios-anisetted") ||
                    it.detail.contains("oneiosanisetted") ||
                    it.detail.contains("oneios-fairplayd") ||
                    it.detail.contains("oneiosfairplayd") ||
                    it.detail.contains("AOSKit_x86_64") ||
                    it.detail.contains("refresh the SAPD kit")
                )
        } == true
        val absent = when (before.item("addon")?.state) {
            State.MISSING -> pieces.all { before.item(it)?.state == State.UNKNOWN }
            State.APPLIED -> before.item("sapd-service")?.state == State.MISSING &&
                before.item("sapd-mescal")?.state == State.MISSING && before.item("sapd-assets")?.state != State.APPLIED
            else -> false
        }
        if (!absent && !staleAnisette) return null

        val kitArgs = if (staleAnisette) listOf(OneiosRoot.SAPD_KIT_DIR, "replace") else listOf(OneiosRoot.SAPD_KIT_DIR)
        val results = root(OneiosRoot.Verb.SAPD_KIT, kitArgs)
        val fetched = results.singleOrNull { it.startsWith("kit placed ") }
            ?: throw IOException(OneiosPatches.notPlaced(results) ?: "The service kit download was not confirmed.")
        val after = read()
        if (pieces.any { after.item(it)?.state != State.APPLIED }) {
            throw IOException("The native service kit was downloaded but could not be verified. Check Patches.")
        }
        return fetched
    }
}
