package org.openmesh.android.data.pages

/**
 * `om://` addressing and link-target classification (pages.md §5.1, §7.1, §4.6).
 *
 * This is the only entry point for a mesh address. It is deliberately strict: the full 64-hex
 * Ed25519 site key is required, page paths use the normative grammar, and every other URL scheme
 * is refused with plain-language copy. Links that pass this parser are the only links the
 * Compose renderer may make clickable; everything else stays inert text.
 */

const val OM_SCHEME = "om://"
const val DEFAULT_INDEX_PATH = "index"
const val ADDRESS_HELP_TOPIC = "pages"

data class OmAddress(
    /** Canonical rendering, e.g. `om://<64 hex>/about`. */
    val raw: String,
    /** Full lowercase site key. */
    val site: String,
    /** Validated page path, or null when the address names the site index. */
    val path: String?,
)

sealed interface AddressParseResult {
    data class Ok(val address: OmAddress) : AddressParseResult
    data class Failure(
        val reason: AddressFailureReason,
        val message: String,
        val helpTopic: String = ADDRESS_HELP_TOPIC,
    ) : AddressParseResult
}

enum class AddressFailureReason { EMPTY, HTTP, SCHEME, SITE_KEY, PATH, TOO_LONG }

private val SITE_KEY_RE = Regex("^[0-9a-f]{64}$")
private val PAGE_PATH_RE = Regex("^[a-z0-9_-][a-z0-9._-]{0,31}(?:/[a-z0-9_-][a-z0-9._-]{0,31})*$")
private val SCHEME_RE = Regex("^[a-z][a-z0-9+.-]*:", RegexOption.IGNORE_CASE)
private val HTTP_RE = Regex("^https?://", RegexOption.IGNORE_CASE)
private val OM_RE = Regex("^om://", RegexOption.IGNORE_CASE)

fun isValidSiteKey(value: String): Boolean = SITE_KEY_RE.matches(value)

/** Lowercase and trim a site key; null when it is not exactly 64 hex characters. */
fun normalizeSiteKey(value: String): String? {
    val normalized = value.trim().lowercase()
    return if (isValidSiteKey(normalized)) normalized else null
}

fun isValidPagePath(value: String): Boolean {
    if (value.isEmpty() || value.length > PageLimits.MAX_PAGE_PATH_BYTES) return false
    if (!PAGE_PATH_RE.matches(value)) return false
    // The regex already excludes empty segments and leading dots; be explicit about `.`/`..`.
    if (value.split('/').any { it == "." || it == ".." }) return false
    return true
}

/** Display-only short form; never accepted as address input (pages.md §5.1). */
fun shortSiteKey(site: String): String = if (site.length > 8) "${site.take(8)}…" else site

fun formatOmAddress(site: String, path: String? = null): String =
    if (path.isNullOrEmpty()) "$OM_SCHEME$site" else "$OM_SCHEME$site/$path"

/** Parse and canonicalise an address typed into the Pages address bar. */
fun parseOmAddress(input: String): AddressParseResult {
    val value = input.trim()
    if (value.isEmpty()) {
        return AddressParseResult.Failure(
            AddressFailureReason.EMPTY,
            "Enter a mesh site address, like om://<site-key>/about.",
        )
    }
    if (HTTP_RE.containsMatchIn(value)) {
        return AddressParseResult.Failure(
            AddressFailureReason.HTTP,
            "This is a mesh address bar; open web links in your browser.",
        )
    }
    if (!OM_RE.containsMatchIn(value)) {
        val looksLikeScheme = SCHEME_RE.containsMatchIn(value)
        return AddressParseResult.Failure(
            if (looksLikeScheme) AddressFailureReason.SCHEME else AddressFailureReason.SITE_KEY,
            if (looksLikeScheme) {
                "Only om:// mesh addresses work here. Open other links in a browser."
            } else {
                "A mesh site address starts with om:// and then the full 64-character site key."
            },
        )
    }
    if (value.length > PageLimits.MAX_ADDRESS_CHARS) {
        return AddressParseResult.Failure(
            AddressFailureReason.TOO_LONG,
            "That address is too long. A mesh site address is at most 135 characters.",
        )
    }
    if (value.contains('?') || value.contains('#')) {
        return AddressParseResult.Failure(
            AddressFailureReason.PATH,
            "Mesh addresses do not use ? or #. Use a page path such as /about.",
        )
    }

    val rest = value.substring(OM_SCHEME.length)
    val slash = rest.indexOf('/')
    val sitePart = if (slash < 0) rest else rest.substring(0, slash)
    val pathPart = if (slash < 0) "" else rest.substring(slash + 1)

    val site = normalizeSiteKey(sitePart)
        ?: return AddressParseResult.Failure(
            AddressFailureReason.SITE_KEY,
            "The site key must be the full 64 hexadecimal characters. Copy it from the site " +
                "owner; a short key is display-only.",
        )

    if (pathPart.isEmpty()) {
        return AddressParseResult.Ok(OmAddress(formatOmAddress(site), site, null))
    }
    if (!isValidPagePath(pathPart)) {
        return AddressParseResult.Failure(
            AddressFailureReason.PATH,
            "That page path is not valid. Use lowercase letters, digits, dots, underscores or " +
                "hyphens, separated by single slashes.",
        )
    }
    return AddressParseResult.Ok(OmAddress(formatOmAddress(site, pathPart), site, pathPart))
}

/** Classify a `link.to` value into something the renderer may activate (pages.md §4.6). */
fun parsePageLinkTarget(raw: String): PageLinkTarget {
    if (raw.isEmpty() || raw.length > PageLimits.MAX_ADDRESS_CHARS) {
        return PageLinkTarget.Blocked(BlockedLinkReason.INVALID, raw.take(PageLimits.MAX_ADDRESS_CHARS))
    }
    if (OM_RE.containsMatchIn(raw)) {
        return when (val parsed = parseOmAddress(raw)) {
            is AddressParseResult.Ok -> PageLinkTarget.Mesh(
                site = parsed.address.site,
                path = parsed.address.path,
                address = parsed.address.raw,
            )
            is AddressParseResult.Failure ->
                PageLinkTarget.Blocked(BlockedLinkReason.SCHEME, raw)
        }
    }
    if (isValidPagePath(raw)) return PageLinkTarget.SameSite(raw)
    if (HTTP_RE.containsMatchIn(raw)) {
        return PageLinkTarget.Blocked(BlockedLinkReason.EXTERNAL, raw)
    }
    if (SCHEME_RE.containsMatchIn(raw)) {
        return PageLinkTarget.Blocked(BlockedLinkReason.SCHEME, raw)
    }
    return PageLinkTarget.Blocked(BlockedLinkReason.INVALID, raw)
}
