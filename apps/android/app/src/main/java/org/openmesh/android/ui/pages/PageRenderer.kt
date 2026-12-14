package org.openmesh.android.ui.pages

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowForward
import androidx.compose.material.icons.filled.ErrorOutline
import androidx.compose.material.icons.filled.Image
import androidx.compose.material.icons.filled.Info
import androidx.compose.material.icons.filled.Lightbulb
import androidx.compose.material.icons.filled.Link
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.unit.dp
import org.openmesh.android.data.pages.CalloutVariant
import org.openmesh.android.data.pages.ListVariant
import org.openmesh.android.data.pages.PageBlock
import org.openmesh.android.data.pages.PageDocument
import org.openmesh.android.data.pages.PageLinkTarget
import org.openmesh.android.data.pages.blockedLinkReason
import org.openmesh.android.ui.theme.MeshOnSurfaceVariant
import org.openmesh.android.ui.theme.MeshOutline
import org.openmesh.android.ui.theme.MeshPrimary
import org.openmesh.android.ui.theme.MeshSecondary
import org.openmesh.android.ui.theme.MeshSurfaceHigh
import org.openmesh.android.ui.theme.MeshTertiary

/**
 * Native Compose renderer for the ten OMPage v1 block types (pages.md §4.2).
 *
 * Presentation ships with the app: headings, text, lists, quotes, code, tables, images, links,
 * dividers and callouts all use the existing OpenMesh design system. Page text is passed only to
 * `Text`; there is no HTML sink, WebView, iframe or remote content. Unknown blocks become a
 * counted "newer block" placeholder, malformed known blocks an inline fallback, and blocked links
 * are inert text with an explanation.
 */
@Composable
fun PageRenderer(
    document: PageDocument,
    onOpenLink: (PageLinkTarget) -> Unit,
    onOpenHelp: (String) -> Unit,
    modifier: Modifier = Modifier,
) {
    val unknownCount = document.unknownBlocks
    Column(
        modifier = modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        document.blocks.forEach { block ->
            when (block) {
                is PageBlock.Heading -> HeadingBlock(block)
                is PageBlock.Paragraph -> Text(
                    text = block.text,
                    style = MaterialTheme.typography.bodyLarge,
                )
                is PageBlock.ListBlock -> ListBlock(block)
                is PageBlock.Quote -> QuoteBlock(block)
                is PageBlock.Code -> CodeBlock(block)
                is PageBlock.Table -> TableBlock(block)
                is PageBlock.Image -> ImagePlaceholder(block, onOpenHelp)
                is PageBlock.Link -> LinkBlock(block, onOpenLink, onOpenHelp)
                PageBlock.Divider -> HorizontalDivider(color = MeshOutline)
                is PageBlock.Callout -> CalloutBlock(block)
                is PageBlock.Unknown -> UnknownBlock(block, unknownCount)
                is PageBlock.Invalid -> InvalidBlock(block)
            }
        }
    }
}

@Composable
private fun HeadingBlock(block: PageBlock.Heading) {
    val style = when (block.level) {
        1 -> MaterialTheme.typography.headlineSmall
        2 -> MaterialTheme.typography.titleLarge
        3 -> MaterialTheme.typography.titleMedium
        else -> MaterialTheme.typography.titleMedium
    }
    Text(
        text = block.text,
        style = style,
        fontWeight = if (block.level <= 2) FontWeight.SemiBold else FontWeight.Medium,
        modifier = Modifier.padding(top = if (block.level == 1) 0.dp else 4.dp),
    )
}

@Composable
private fun ListBlock(block: PageBlock.ListBlock) {
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        block.items.forEachIndexed { index, item ->
            Row(Modifier.fillMaxWidth()) {
                Text(
                    text = when (block.variant) {
                        ListVariant.BULLET -> "•"
                        ListVariant.NUMBER -> "${index + 1}."
                    },
                    style = MaterialTheme.typography.bodyLarge,
                    color = MeshPrimary,
                    modifier = Modifier.width(30.dp),
                )
                Text(
                    text = item,
                    style = MaterialTheme.typography.bodyLarge,
                    modifier = Modifier.weight(1f),
                )
            }
        }
    }
}

@Composable
private fun QuoteBlock(block: PageBlock.Quote) {
    Surface(
        color = MeshSurfaceHigh,
        shape = RoundedCornerShape(12.dp),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(
            Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Text(block.text, style = MaterialTheme.typography.bodyLarge)
            block.attribution?.let {
                Text(
                    "— $it",
                    style = MaterialTheme.typography.bodySmall,
                    color = MeshOnSurfaceVariant,
                )
            }
        }
    }
}

@Composable
private fun CodeBlock(block: PageBlock.Code) {
    Surface(
        color = MeshSurfaceHigh,
        shape = RoundedCornerShape(12.dp),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            block.lang?.let {
                Text(
                    it.uppercase(),
                    style = MaterialTheme.typography.labelSmall,
                    color = MeshOnSurfaceVariant,
                )
            }
            Text(
                text = block.text,
                style = MaterialTheme.typography.bodyMedium.copy(fontFamily = FontFamily.Monospace),
                modifier = Modifier.horizontalScroll(rememberScrollState()),
            )
        }
    }
}

@Composable
private fun TableBlock(block: PageBlock.Table) {
    Column(
        Modifier
            .fillMaxWidth()
            .horizontalScroll(rememberScrollState()),
    ) {
        Row(Modifier.background(MeshSurfaceHigh)) {
            block.columns.forEach { column ->
                Text(
                    text = column,
                    style = MaterialTheme.typography.labelMedium,
                    fontWeight = FontWeight.SemiBold,
                    modifier = Modifier
                        .width(132.dp)
                        .padding(horizontal = 10.dp, vertical = 8.dp),
                )
            }
        }
        block.rows.forEachIndexed { rowIndex, row ->
            HorizontalDivider(color = MeshOutline)
            Row(
                Modifier.background(
                    if (rowIndex % 2 == 0) Color.Transparent else MeshSurfaceHigh.copy(alpha = 0.55f),
                ),
            ) {
                row.forEach { cell ->
                    Text(
                        text = cell,
                        style = MaterialTheme.typography.bodyMedium,
                        modifier = Modifier
                            .width(132.dp)
                            .padding(horizontal = 10.dp, vertical = 8.dp),
                    )
                }
            }
        }
    }
}

@Composable
private fun ImagePlaceholder(block: PageBlock.Image, onOpenHelp: (String) -> Unit) {
    Surface(
        color = MeshSurfaceHigh,
        shape = RoundedCornerShape(12.dp),
        border = BorderStroke(1.dp, MeshOutline),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Icon(Icons.Filled.Image, contentDescription = null, tint = MeshTertiary)
                Spacer(Modifier.width(8.dp))
                Text("Image not loaded", style = MaterialTheme.typography.titleMedium)
            }
            Text(block.alt, style = MaterialTheme.typography.bodyMedium)
            block.caption?.let {
                Text(it, style = MaterialTheme.typography.bodySmall, color = MeshOnSurfaceVariant)
            }
            Text(
                "Mesh-site images are not available in this version. The image description " +
                    "above is the page's alt text.",
                style = MaterialTheme.typography.bodySmall,
                color = MeshOnSurfaceVariant,
            )
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(
                    "block ${block.block.take(8)}… · image tier deferred",
                    style = MaterialTheme.typography.labelSmall,
                    color = MeshOnSurfaceVariant,
                )
                TextButton(onClick = { onOpenHelp("pages") }) { Text("Why?") }
            }
        }
    }
}

@Composable
private fun LinkBlock(
    block: PageBlock.Link,
    onOpenLink: (PageLinkTarget) -> Unit,
    onOpenHelp: (String) -> Unit,
) {
    val target = block.target
    if (target is PageLinkTarget.Blocked) {
        Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(
                text = block.text,
                style = MaterialTheme.typography.bodyLarge,
                color = MeshOnSurfaceVariant,
                textDecoration = TextDecoration.LineThrough,
            )
            Row(verticalAlignment = Alignment.CenterVertically) {
                Icon(
                    Icons.Filled.ErrorOutline,
                    contentDescription = null,
                    tint = MaterialTheme.colorScheme.error,
                    modifier = Modifier.size(14.dp),
                )
                Spacer(Modifier.width(4.dp))
                Text(
                    blockedLinkReason(target.reason),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.error,
                )
                TextButton(onClick = { onOpenHelp("pages") }) { Text("Help") }
            }
        }
    } else {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(10.dp))
                .clickable { onOpenLink(target) }
                .padding(horizontal = 10.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(Icons.Filled.Link, contentDescription = null, tint = MeshSecondary, modifier = Modifier.size(18.dp))
            Spacer(Modifier.width(8.dp))
            Text(
                text = block.text,
                style = MaterialTheme.typography.bodyLarge,
                color = MeshSecondary,
                modifier = Modifier.weight(1f),
            )
            Icon(
                Icons.AutoMirrored.Filled.ArrowForward,
                contentDescription = "Open in OpenMesh",
                tint = MeshOnSurfaceVariant,
                modifier = Modifier.size(18.dp),
            )
        }
    }
}

@Composable
private fun CalloutBlock(block: PageBlock.Callout) {
    val (color, icon) = when (block.variant) {
        CalloutVariant.INFO -> MeshSecondary to Icons.Filled.Info
        CalloutVariant.TIP -> MeshPrimary to Icons.Filled.Lightbulb
        CalloutVariant.WARNING -> MeshTertiary to Icons.Filled.Warning
    }
    Surface(
        color = color.copy(alpha = 0.12f),
        shape = RoundedCornerShape(12.dp),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Row(Modifier.padding(14.dp), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            Icon(icon, contentDescription = null, tint = color, modifier = Modifier.size(20.dp))
            Column(verticalArrangement = Arrangement.spacedBy(3.dp)) {
                block.title?.let {
                    Text(it, style = MaterialTheme.typography.titleMedium)
                }
                Text(block.text, style = MaterialTheme.typography.bodyMedium)
            }
        }
    }
}

@Composable
private fun UnknownBlock(block: PageBlock.Unknown, unknownCount: Int) {
    Surface(
        color = MeshSurfaceHigh,
        shape = RoundedCornerShape(12.dp),
        border = BorderStroke(1.dp, MeshOutline),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Text(
                "Newer block · ${block.index + 1}",
                style = MaterialTheme.typography.labelMedium,
                color = MeshTertiary,
            )
            Text(
                "This page uses a block this app does not support yet.",
                style = MaterialTheme.typography.bodyMedium,
            )
            Text(
                "Update OpenMesh to see it. $unknownCount newer " +
                    (if (unknownCount == 1) "block was" else "blocks were") + " skipped on this page.",
                style = MaterialTheme.typography.bodySmall,
                color = MeshOnSurfaceVariant,
            )
        }
    }
}

@Composable
private fun InvalidBlock(block: PageBlock.Invalid) {
    Surface(
        color = MeshSurfaceHigh,
        shape = RoundedCornerShape(12.dp),
        border = BorderStroke(1.dp, MeshOutline),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Row(Modifier.padding(14.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Icon(
                Icons.Filled.ErrorOutline,
                contentDescription = null,
                tint = MeshOnSurfaceVariant,
                modifier = Modifier.size(18.dp),
            )
            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text("This block could not be shown", style = MaterialTheme.typography.titleMedium)
                Text(
                    "Block ${block.index + 1} had fields this app could not read. The rest of the " +
                        "page is unchanged.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MeshOnSurfaceVariant,
                )
            }
        }
    }
}
