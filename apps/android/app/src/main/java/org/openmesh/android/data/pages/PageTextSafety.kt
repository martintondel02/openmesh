package org.openmesh.android.data.pages

/**
 * Shared text-safety rule for OMPage v1 documents and page-catalog hints (pages.md §4.3,
 * pages-catalog.md §4.2): reject C0 controls except `\n`/`\t`, C1 controls, DEL, unpaired
 * surrogates and Unicode bidi-control characters. Page and catalog text is never stripped or
 * normalised silently; one forbidden character rejects the whole document/entry.
 */
object PageTextSafety {
    fun isSafe(text: String): Boolean {
        var index = 0
        while (index < text.length) {
            val character = text[index]
            if (Character.isHighSurrogate(character)) {
                if (index + 1 >= text.length || !Character.isLowSurrogate(text[index + 1])) {
                    return false
                }
                index += 2
                continue
            }
            if (Character.isLowSurrogate(character)) return false
            val code = character.code
            val forbidden = code in 0x00..0x08 ||
                code == 0x0B || code == 0x0C ||
                code in 0x0E..0x1F ||
                code == 0x7F ||
                code in 0x80..0x9F ||
                code == 0x061C || code == 0x200E || code == 0x200F ||
                code in 0x202A..0x202E ||
                code in 0x2066..0x2069
            if (forbidden) return false
            index += 1
        }
        return true
    }

    /** Number of Unicode scalar values, matching the schema limits. */
    fun codePointCount(text: String): Int = text.codePointCount(0, text.length)
}
