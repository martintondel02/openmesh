package org.openmesh.android.ui.pages

import org.openmesh.android.data.pages.CatalogHint
import org.openmesh.android.data.pages.PageFetchErrorKind
import org.openmesh.android.data.pages.PageFetchStage
import org.openmesh.android.data.pages.PageFetchState
import org.openmesh.android.data.pages.PageView
import org.openmesh.android.data.pages.shortSiteKey

/**
 * Pure UI-state/copy mapping for the Pages screen (pages.md §7.3–7.5, pages-catalog.md §7).
 * Keeping the labels here lets JVM tests assert the honest cached/verified/unverified states
 * without Compose or an emulator.
 */
data class PageStateCopy(
    val title: String,
    val detail: String,
    val actionLabel: String = "Try again",
    val helpLabel: String = "Pages help",
)

object PageUiState {
    const val UNVERIFIED_HINT_BADGE = "unverified hint"
    const val VERIFIED_BADGE = "checked"

    fun statusBadge(page: PageView): String = when {
        page.privateSessionOnly -> "session only"
        page.fromCache -> "saved"
        else -> VERIFIED_BADGE
    }

    fun sourceLine(page: PageView, nowMs: Long = System.currentTimeMillis()): String {
        val time = page.cachedAtMs?.let { ageLabel(nowMs - it) }
        return when {
            page.fromCache && page.privateSessionOnly ->
                "From this session only · not saved to the device · no radio use"
            page.fromCache && time != null -> "Saved $time · read offline · no radio use"
            page.fromCache -> "Saved on this device · read offline · no radio use"
            page.privateSessionOnly -> "Fetched now · kept for this session only"
            !page.savedToCache -> "Fetched now · not saved on this device"
            else -> "Fetched now · saved on this device"
        }
    }

    fun provenanceLine(page: PageView): String = "From site ${shortSiteKey(page.siteKey)}"

    /** Visible mirror label (ADR-0019): signed by the mirror key, copied from a source URL. */
    fun mirrorLabel(page: PageView): String? = page.mirror?.let { "Mirrored copy · ${it.operator}" }

    fun mirrorDetail(page: PageView): String? {
        val mirror = page.mirror ?: return null
        val source = page.sourceUrl ?: return "Signed by this mirror key; copied from a web page."
        return "Signed by this mirror key; copied from $source (${mirror.sanitizer}). The source " +
            "did not sign this OMPage copy."
    }

    fun stageLabel(stage: PageFetchStage): String = when (stage) {
        PageFetchStage.CHECKING_CACHE -> "Checking saved pages"
        PageFetchStage.SELECTING_PEER -> "Choosing a peer"
        PageFetchStage.REQUESTING_MANIFEST -> "Asking for the site"
        PageFetchStage.WAITING_FOR_MANIFEST -> "Waiting for the site"
        PageFetchStage.REQUESTING_BLOCK -> "Asking for the page"
        PageFetchStage.WAITING_FOR_BLOCK -> "Waiting for the page"
        PageFetchStage.VERIFYING -> "Checking the signature and hashes"
        PageFetchStage.SAVING -> "Saving the page"
    }

    fun fetchingCopy(state: PageFetchState.Fetching): PageStateCopy {
        val peer = state.peer?.let { " with ${it.name.ifBlank { it.nodeId.take(8) }}" } ?: ""
        val detail = buildString {
            append(stageLabel(state.stage))
            append(peer)
            state.detail?.let { append(" · $it") }
            append(". The answer is checked on this device before anything is shown.")
        }
        return PageStateCopy(
            title = "Fetching the page…",
            detail = detail,
            actionLabel = "Cancel",
            helpLabel = "Pages help",
        )
    }

    fun failureCopy(failed: PageFetchState.Failed): PageStateCopy {
        val title = when (failed.kind) {
            PageFetchErrorKind.NO_PEER -> "No peer can be asked for this site"
            PageFetchErrorKind.UNKNOWN_PEER -> "That peer is not known yet"
            PageFetchErrorKind.NO_ANSWER -> "No answer from this peer"
            PageFetchErrorKind.RATE_LIMITED -> "Too many page requests"
            PageFetchErrorKind.ENGINE_UNAVAILABLE -> "This build cannot ask the mesh for pages"
            PageFetchErrorKind.WRONG_SITE -> "This page belongs to a different site"
            PageFetchErrorKind.TAMPERED -> "This page failed its security check"
            PageFetchErrorKind.UNSUPPORTED -> "This site needs a newer version of OpenMesh"
            PageFetchErrorKind.UNSAFE_TEXT -> "This page contains unsafe text"
            PageFetchErrorKind.SECURITY_FAILED -> "This site failed its security check"
            PageFetchErrorKind.ROLLBACK -> "The copy you have is newer"
            PageFetchErrorKind.EQUIVOCATION -> "This site published two different versions"
            PageFetchErrorKind.PAGE_NOT_IN_SITE -> "This site has no such page"
            PageFetchErrorKind.BAD_RESPONSE -> "This site could not be read"
            PageFetchErrorKind.INVALID_ADDRESS -> "That mesh address is not valid"
        }
        return PageStateCopy(
            title = failed.title.ifBlank { title },
            detail = failed.detail,
            actionLabel = if (failed.kind == PageFetchErrorKind.UNSUPPORTED) {
                "Open the example site"
            } else {
                "Try again"
            },
            helpLabel = "How checking works",
        )
    }

    fun cacheSummary(stats: org.openmesh.android.data.pages.PageCache.PageCacheStats): String {
        val sites = stats.totalSiteCount
        return "$sites saved ${if (sites == 1) "site" else "sites"} · " +
            "${formatBytes(stats.totalBytesUsed)} of ${formatBytes(stats.globalQuotaBytes)}" +
            if (stats.sessionSiteCount > 0) " · ${stats.sessionSiteCount} session-only" else ""
    }

    fun hintTitle(hint: CatalogHint): String = hint.title

    fun hintSummary(hint: CatalogHint, nowMs: Long = System.currentTimeMillis()): String {
        val age = ageLabel((nowMs - hint.updatedMs).coerceAtLeast(0))
        return "Version ${hint.version} · ${hint.pages} page${if (hint.pages == 1) "" else "s"} · " +
            "${formatBytes(hint.bytes.toLong())} · updated $age"
    }

    fun hintDescription(hint: CatalogHint): String? = hint.description

    fun hintSource(hint: CatalogHint): String =
        "From a Public Mesh catalog — not verified yet. Open to check the site's signature."

    fun ageLabel(ageMs: Long): String = when {
        ageMs < 60_000 -> "just now"
        ageMs < 3_600_000 -> "${ageMs / 60_000} min ago"
        ageMs < 86_400_000 -> "${ageMs / 3_600_000} h ago"
        else -> "${ageMs / 86_400_000} d ago"
    }

    fun formatBytes(bytes: Long): String = when {
        bytes >= 1024L * 1024 * 1024 -> String.format(java.util.Locale.US, "%.1f GiB", bytes / (1024.0 * 1024 * 1024))
        bytes >= 1024L * 1024 -> String.format(java.util.Locale.US, "%.1f MiB", bytes / (1024.0 * 1024))
        bytes >= 1024L -> String.format(java.util.Locale.US, "%.1f KiB", bytes / 1024.0)
        else -> "$bytes B"
    }
}
