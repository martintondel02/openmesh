//! HTML → OMPage sanitizer profile `omp-mirror-html/1` (pages-mirroring.md §4).
//!
//! This is a security boundary, not a browser. It uses the browser-grade HTML5 tree builder
//! from `html5ever` (Servo; MIT/Apache-2.0) with scripting disabled, then maps a conservative
//! allowlist of elements to OMPage blocks. Nothing is fetched or executed: no scripts, styles,
//! CSS, images, iframes, objects, forms or event handlers reach the output. Unknown elements are
//! transparent (their text is kept); active/interactive elements are dropped with their subtree.
//!
//! Determinism is normative (§4.1/§4.10): the same source bytes, charset, page path, source URL,
//! operator and output cap produce the same canonical-CBOR page bytes and block id. There is no
//! clock, no randomness and no iteration over a hash map in the output path.

use html5ever::tendril::TendrilSink;
use html5ever::{ParseOpts, parse_document};
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use serde::{Deserialize, Serialize};

use openmesh_core::pages::{
    Block, BlockId, CalloutVariant, ListVariant, Page, PageAddress, limits,
};
use unicode_normalization::UnicodeNormalization;

use crate::mirror::config::{MIRROR_SANITIZER, source_host};

/// Parser node cap (§4.1).
pub const MAX_NODES: usize = 100_000;
/// Parser nesting cap (§4.1).
pub const MAX_DEPTH: usize = 64;
/// Mandatory first callout title (§5.6).
pub const MIRRORED_COPY_TITLE: &str = "Mirrored copy";
/// Explicit truncation callout title (§4.9).
pub const SHORTENED_COPY_TITLE: &str = "Shortened copy";

const TRUNCATION_TEXT: &str =
    "This page was shortened to fit the mesh. The original page has the full text.";

/// One page's sanitizer input.
#[derive(Clone, Debug)]
pub struct SanitizeOptions {
    /// Target OMPage page path (operator configured; not derived from the URL).
    pub page_path: String,
    /// Canonical source URL (public provenance).
    pub source_url: String,
    /// Operator display label for the mandatory callout.
    pub operator: String,
    /// Every configured page's `(canonical source URL, page path)`, used for internal rewrites.
    pub same_site: Vec<(String, String)>,
    /// Effective output cap in bytes (`min(config.max_output_bytes, profile cap)`).
    pub max_output_bytes: usize,
}

/// Metadata-only sanitizer diagnostics (never page text).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SanitizerDiagnostics {
    /// Active/interactive/media subtrees dropped.
    pub dropped_active: usize,
    /// Boilerplate (`nav`, `footer`, `aside`) subtrees dropped.
    pub dropped_boilerplate: usize,
    /// Unknown/custom elements passed through as text.
    pub unknown_elements: usize,
    /// Links whose target was dropped or is not representable.
    pub blocked_links: usize,
    /// Content blocks omitted by a limit.
    pub omitted_blocks: usize,
    /// Nodes visited before the parser cap stopped traversal.
    pub nodes: usize,
    /// True when the node/depth cap stopped traversal.
    pub depth_limited: bool,
    /// True when the page was shortened to fit the output cap or a block limit.
    pub truncated: bool,
}

/// A fully rendered, validated and encoded mirrored page.
#[derive(Clone, Debug)]
pub struct SanitizedPage {
    /// Display title (from `<title>`, else first `<h1>`, else host+path).
    pub title: String,
    /// Validated OMPage document.
    pub page: Page,
    /// Exact canonical-CBOR bytes.
    pub bytes: Vec<u8>,
    /// `SHA-256(bytes)`.
    pub block_id: BlockId,
    /// True when content was dropped to fit a limit.
    pub truncated: bool,
    /// Metadata-only diagnostics.
    pub diagnostics: SanitizerDiagnostics,
}

/// A stable sanitizer error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SanitizeError {
    /// Stable machine-readable code.
    pub code: &'static str,
    /// Plain-language detail (never contains page text).
    pub message: String,
}

impl SanitizeError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for SanitizeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SanitizeError {}

/// Decode an HTML body using the declared charset (UTF-8 by default) and fail closed on invalid
/// bytes or an unsupported label.
pub fn decode_html(body: &[u8], charset: Option<&str>) -> Result<String, SanitizeError> {
    let encoding = match charset {
        Some(label) => {
            encoding_rs::Encoding::for_label(label.trim().as_bytes()).ok_or_else(|| {
                SanitizeError::new(
                    "unsupported_charset",
                    format!("declared charset '{label}' is not supported"),
                )
            })?
        }
        None => encoding_rs::UTF_8,
    };
    let (decoded, _, had_errors) = encoding.decode(body);
    if had_errors {
        return Err(SanitizeError::new(
            "invalid_encoding",
            "the source body is not valid in its declared charset",
        ));
    }
    Ok(decoded.into_owned())
}

/// Sanitize one HTML document into a validated, canonical-CBOR OMPage page.
pub fn sanitize_html(
    body: &[u8],
    charset: Option<&str>,
    options: &SanitizeOptions,
) -> Result<SanitizedPage, SanitizeError> {
    let html = decode_html(body, charset)?;
    let dom = parse_document(
        RcDom::default(),
        ParseOpts {
            tree_builder: html5ever::tree_builder::TreeBuilderOpts {
                scripting_enabled: false,
                iframe_srcdoc: false,
                drop_doctype: true,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .one(html);

    let source_host = source_host(&options.source_url).unwrap_or("unknown");
    let title_from_document = document_title(&dom);
    let mut sanitizer = Sanitizer {
        options,
        blocks: Vec::new(),
        paragraph: String::new(),
        title_candidate: None,
        nodes: 0,
        stopped: false,
        diagnostics: SanitizerDiagnostics::default(),
    };
    sanitizer.walk_children(&dom.document, 0);
    sanitizer.flush_paragraph();

    let title = choose_title(
        title_from_document,
        sanitizer.title_candidate.take(),
        source_host,
        &options.source_url,
    );
    sanitizer.diagnostics.nodes = sanitizer.nodes;
    let content = sanitizer.blocks;
    let diagnostics = sanitizer.diagnostics;
    assemble_page(title, content, diagnostics, source_host, options)
}

/// Extract the first `<title>` element text from a parsed document.
fn document_title(dom: &RcDom) -> Option<String> {
    fn find(node: &Handle) -> Option<String> {
        if let NodeData::Element { name, .. } = &node.data {
            if name.local.to_string().eq_ignore_ascii_case("title") {
                let mut text = String::new();
                collect_raw_text(node, &mut text);
                let normalized = normalize_inline(&text);
                if !normalized.is_empty() {
                    return Some(normalized);
                }
            }
        }
        let children: Vec<Handle> = node.children.borrow().iter().cloned().collect();
        for child in children {
            if let Some(title) = find(&child) {
                return Some(title);
            }
        }
        None
    }
    find(&dom.document)
}

fn collect_raw_text(node: &Handle, out: &mut String) {
    let children: Vec<Handle> = node.children.borrow().iter().cloned().collect();
    for child in children {
        match &child.data {
            NodeData::Text { contents } => out.push_str(&contents.borrow()),
            NodeData::Element { name, .. } => {
                let tag = &*name.local;
                if matches!(
                    tag,
                    "script" | "style" | "template" | "noscript" | "iframe" | "svg"
                ) {
                    continue;
                }
                collect_raw_text(&child, out);
            }
            _ => {}
        }
    }
}

fn choose_title(
    document: Option<String>,
    first_h1: Option<String>,
    host: &str,
    source_url: &str,
) -> String {
    let candidate = document
        .or(first_h1)
        .unwrap_or_else(|| format!("{host}{}", source_path(source_url)));
    let (mut title, _) = truncate_chars(&candidate, limits::MAX_HEADING_CHARS);
    if title.is_empty() {
        title = host.to_string();
    }
    title
}

fn source_path(url: &str) -> &str {
    url.strip_prefix("https://")
        .and_then(|rest| rest.find('/').map(|index| &rest[index..]))
        .filter(|path| !path.is_empty())
        .unwrap_or("/")
}

struct Sanitizer<'a> {
    options: &'a SanitizeOptions,
    blocks: Vec<Block>,
    paragraph: String,
    title_candidate: Option<String>,
    nodes: usize,
    stopped: bool,
    diagnostics: SanitizerDiagnostics,
}

impl Sanitizer<'_> {
    fn walk_children(&mut self, node: &Handle, depth: usize) {
        let children: Vec<Handle> = node.children.borrow().iter().cloned().collect();
        for child in children {
            if self.stopped {
                break;
            }
            self.visit(&child, depth + 1);
        }
    }

    fn visit(&mut self, node: &Handle, depth: usize) {
        if !self.count_node(depth) {
            return;
        }
        match &node.data {
            NodeData::Text { contents } => {
                let text = contents.borrow().to_string();
                self.append_inline(&text);
            }
            NodeData::Element { name, attrs, .. } => {
                let tag: String = name.local.to_string();
                self.visit_element(node, &tag, &attrs.borrow(), depth);
            }
            _ => {}
        }
    }

    fn count_node(&mut self, depth: usize) -> bool {
        if depth > MAX_DEPTH {
            self.diagnostics.depth_limited = true;
            self.diagnostics.truncated = true;
            self.stopped = true;
            return false;
        }
        self.nodes += 1;
        if self.nodes > MAX_NODES {
            self.diagnostics.depth_limited = true;
            self.diagnostics.truncated = true;
            self.stopped = true;
            return false;
        }
        true
    }

    fn visit_element(
        &mut self,
        node: &Handle,
        tag: &str,
        attrs: &[html5ever::Attribute],
        depth: usize,
    ) {
        if is_dropped_active(tag) || has_hidden_attribute(attrs) {
            self.diagnostics.dropped_active += 1;
            return;
        }
        match tag {
            "script" | "style" | "template" | "noscript" | "iframe" | "object" | "embed"
            | "svg" | "canvas" | "video" | "audio" | "source" | "track" | "map" | "area"
            | "picture" | "frame" | "frameset" | "input" | "button" | "select" | "option"
            | "optgroup" | "textarea" | "datalist" | "output" | "progress" | "meter" => {
                self.diagnostics.dropped_active += 1;
            }
            "head" | "title" | "link" | "meta" | "base" => {}
            "nav" | "footer" | "aside" => {
                self.diagnostics.dropped_boilerplate += 1;
            }
            "h1" | "h2" | "h3" | "h4" => {
                self.flush_paragraph();
                let (text, was_truncated) =
                    truncate_chars(&self.collect_text(node, depth), limits::MAX_HEADING_CHARS);
                self.note_truncation(was_truncated);
                if !text.is_empty() {
                    if tag == "h1" && self.title_candidate.is_none() {
                        self.title_candidate = Some(text.clone());
                    }
                    let level = tag[1..].parse::<u8>().unwrap_or(1);
                    self.blocks.push(Block::Heading { level, text });
                }
            }
            "h5" | "h6" => {
                self.flush_paragraph();
                let (text, was_truncated) =
                    truncate_chars(&self.collect_text(node, depth), limits::MAX_PARAGRAPH_CHARS);
                self.note_truncation(was_truncated);
                if !text.is_empty() {
                    self.blocks.push(Block::Paragraph { text });
                }
            }
            "p" | "div" | "section" | "article" | "main" | "header" | "address" | "figure"
            | "details" => {
                self.flush_paragraph();
                self.walk_children(node, depth);
                self.flush_paragraph();
            }
            "figcaption" | "summary" | "caption" | "dt" | "dd" => {
                self.flush_paragraph();
                let (text, was_truncated) =
                    truncate_chars(&self.collect_text(node, depth), limits::MAX_PARAGRAPH_CHARS);
                self.note_truncation(was_truncated);
                if !text.is_empty() {
                    self.blocks.push(Block::Paragraph { text });
                }
            }
            "ul" | "ol" => {
                self.flush_paragraph();
                let variant = if tag == "ol" {
                    ListVariant::Number
                } else {
                    ListVariant::Bullet
                };
                let items = self.collect_list(node, depth);
                if !items.is_empty() {
                    self.blocks.push(Block::List { variant, items });
                }
            }
            "li" => {
                self.flush_paragraph();
                let (text, was_truncated) =
                    truncate_chars(&self.collect_text(node, depth), limits::MAX_LIST_ITEM_CHARS);
                self.note_truncation(was_truncated);
                if !text.is_empty() {
                    self.blocks.push(Block::Paragraph { text });
                }
            }
            "blockquote" => {
                self.flush_paragraph();
                let (text, was_truncated) =
                    truncate_chars(&self.collect_text(node, depth), limits::MAX_QUOTE_CHARS);
                self.note_truncation(was_truncated);
                if !text.is_empty() {
                    self.blocks.push(Block::Quote {
                        text,
                        attribution: None,
                    });
                }
            }
            "pre" => {
                self.flush_paragraph();
                let (text, was_truncated) = truncate_chars(
                    &self.collect_text_mode(node, depth, TextMode::Pre),
                    limits::MAX_CODE_CHARS,
                );
                self.note_truncation(was_truncated);
                if !text.is_empty() {
                    let lang = code_language(attrs);
                    self.blocks.push(Block::Code { text, lang });
                }
            }
            "code" => {
                let text = self.collect_text_mode(node, depth, TextMode::Inline);
                self.append_inline(&text);
            }
            "table" => {
                self.flush_paragraph();
                self.visit_table(node, depth);
            }
            "hr" => {
                self.flush_paragraph();
                self.blocks.push(Block::Divider);
            }
            "br" => self.append_inline("\u{2028}"),
            "a" => self.visit_link(node, attrs, depth),
            "img" => {
                self.flush_paragraph();
                let alt = attribute(attrs, "alt").unwrap_or_default();
                let (alt, was_truncated) = truncate_chars(&normalize_inline(&alt), 160);
                self.note_truncation(was_truncated);
                if !alt.is_empty() {
                    self.blocks.push(Block::Paragraph {
                        text: format!("[Image: {alt}]"),
                    });
                }
            }
            "form" => {
                // Drop the wrapper, keep text outside interactive controls (§4.3).
                self.walk_children(node, depth);
            }
            _ if is_inline_tag(tag) => {
                let text = self.collect_text_mode(node, depth, TextMode::Inline);
                self.append_inline(&text);
            }
            _ => {
                self.diagnostics.unknown_elements += 1;
                self.walk_children(node, depth);
            }
        }
    }

    fn visit_link(&mut self, node: &Handle, attrs: &[html5ever::Attribute], depth: usize) {
        let label = self.collect_text_mode(node, depth, TextMode::Inline);
        let Some(href) = attribute(attrs, "href") else {
            self.append_inline(&label);
            return;
        };
        let href = href.trim();
        if href.is_empty() {
            self.append_inline(&label);
            return;
        }
        // Fragment-only links are text: OMPage v1 has no anchors (§4.6 item 6).
        if href.starts_with('#') {
            self.append_inline(&label);
            return;
        }
        if href.starts_with("om://") {
            match PageAddress::parse(href) {
                Ok(address) => {
                    let (text, was_truncated) = link_text(&label, &address.to_canonical());
                    self.note_truncation(was_truncated);
                    self.flush_paragraph();
                    self.blocks.push(Block::Link {
                        text,
                        to: address.to_canonical(),
                    });
                }
                Err(_) => {
                    self.diagnostics.blocked_links += 1;
                    self.append_inline(&label);
                }
            }
            return;
        }
        let base = match url::Url::parse(&self.options.source_url) {
            Ok(base) => base,
            Err(_) => {
                self.diagnostics.blocked_links += 1;
                self.append_inline(&label);
                return;
            }
        };
        let resolved = match base.join(href) {
            Ok(url) => url,
            Err(_) => {
                self.diagnostics.blocked_links += 1;
                self.append_inline(&label);
                return;
            }
        };
        let scheme = resolved.scheme();
        if scheme != "https" {
            self.diagnostics.blocked_links += 1;
            self.append_inline(&label);
            return;
        }
        let mut without_fragment = resolved.clone();
        without_fragment.set_fragment(None);
        let target = canonical_link_url(&without_fragment);
        if let Some((_, path)) = self
            .options
            .same_site
            .iter()
            .find(|(source, _)| source == &target)
        {
            let (text, was_truncated) = link_text(&label, &target);
            self.note_truncation(was_truncated);
            self.flush_paragraph();
            self.blocks.push(Block::Link {
                text,
                to: path.clone(),
            });
            return;
        }
        // External HTTPS: label plus a non-clickable `external link:` attribution. The query and
        // fragment are omitted, and the whole paragraph is kept within the paragraph limit.
        let host = resolved.host_str().unwrap_or("unknown");
        let mut path = resolved.path().to_string();
        if path.is_empty() {
            path = "/".to_string();
        }
        if path.chars().count() > 400 {
            path = truncate_chars(&path, 400).0;
        }
        let label = if label.is_empty() {
            format!("{host}{path}")
        } else {
            label
        };
        let text = format!("{label} external link: {host}{path}");
        let (text, was_truncated) = truncate_chars(&text, limits::MAX_PARAGRAPH_CHARS);
        self.note_truncation(was_truncated);
        self.flush_paragraph();
        if !text.is_empty() {
            self.blocks.push(Block::Paragraph { text });
        }
    }

    fn collect_text(&mut self, node: &Handle, depth: usize) -> String {
        self.collect_text_mode(node, depth, TextMode::Inline)
    }

    fn collect_text_mode(&mut self, node: &Handle, depth: usize, mode: TextMode) -> String {
        let mut text = String::new();
        let children: Vec<Handle> = node.children.borrow().iter().cloned().collect();
        for child in children {
            if self.stopped {
                break;
            }
            self.collect_into(&child, depth + 1, &mut text);
        }
        match mode {
            TextMode::Inline => normalize_inline(&text),
            TextMode::Pre => normalize_pre(&text),
        }
    }

    fn collect_into(&mut self, node: &Handle, depth: usize, out: &mut String) {
        if !self.count_node(depth) {
            return;
        }
        match &node.data {
            NodeData::Text { contents } => out.push_str(&contents.borrow()),
            NodeData::Element { name, attrs, .. } => {
                let tag: String = name.local.to_string();
                if is_dropped_active(tag.as_str()) || has_hidden_attribute(&attrs.borrow()) {
                    return;
                }
                match tag.as_str() {
                    "br" => out.push('\u{2028}'),
                    "img" => {
                        let alt = attribute(&attrs.borrow(), "alt").unwrap_or_default();
                        let (alt, _) = truncate_chars(&normalize_inline(&alt), 160);
                        if !alt.is_empty() {
                            out.push_str(&format!(" [Image: {alt}] "));
                        }
                    }
                    "script" | "style" | "template" | "noscript" | "iframe" | "object"
                    | "embed" | "svg" | "canvas" | "video" | "audio" | "source" | "track"
                    | "map" | "area" | "picture" | "frame" | "frameset" | "input" | "button"
                    | "select" | "option" | "optgroup" | "textarea" | "datalist" | "output"
                    | "progress" | "meter" | "head" | "title" | "link" | "meta" | "base"
                    | "nav" | "footer" | "aside" | "ul" | "ol" | "table" => {}
                    "p" | "div" | "section" | "article" | "main" | "header" | "address" | "li"
                    | "blockquote" | "pre" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "tr"
                    | "td" | "th" => {
                        out.push('\u{2028}');
                        let children: Vec<Handle> =
                            node.children.borrow().iter().cloned().collect();
                        for child in children {
                            self.collect_into(&child, depth + 1, out);
                        }
                        out.push('\u{2028}');
                    }
                    _ => {
                        let children: Vec<Handle> =
                            node.children.borrow().iter().cloned().collect();
                        for child in children {
                            self.collect_into(&child, depth + 1, out);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn collect_list(&mut self, node: &Handle, depth: usize) -> Vec<String> {
        let mut items = Vec::new();
        self.collect_list_items(node, depth + 1, &mut items);
        items
    }

    fn collect_list_items(&mut self, node: &Handle, depth: usize, items: &mut Vec<String>) {
        let children: Vec<Handle> = node.children.borrow().iter().cloned().collect();
        for child in children {
            if self.stopped || items.len() >= limits::MAX_LIST_ITEMS {
                if items.len() >= limits::MAX_LIST_ITEMS {
                    self.note_truncation(true);
                }
                break;
            }
            let NodeData::Element { name, .. } = &child.data else {
                continue;
            };
            match &*name.local {
                "li" => {
                    let mut item_text = String::new();
                    let grandchildren: Vec<Handle> =
                        child.children.borrow().iter().cloned().collect();
                    for grandchild in &grandchildren {
                        if let NodeData::Element { name, .. } = &grandchild.data {
                            if matches!(&*name.local, "ul" | "ol") {
                                continue;
                            }
                        }
                        self.collect_into(grandchild, depth + 1, &mut item_text);
                    }
                    let (item, was_truncated) =
                        truncate_chars(&normalize_inline(&item_text), limits::MAX_LIST_ITEM_CHARS);
                    self.note_truncation(was_truncated);
                    if !item.is_empty() {
                        items.push(item);
                    }
                    // Nested lists follow the parent item, flattened in document order.
                    for grandchild in &grandchildren {
                        if let NodeData::Element { name, .. } = &grandchild.data {
                            if matches!(&*name.local, "ul" | "ol") {
                                self.collect_list_items(grandchild, depth + 1, items);
                            }
                        }
                    }
                }
                "ul" | "ol" => self.collect_list_items(&child, depth + 1, items),
                _ => {}
            }
        }
    }

    fn visit_table(&mut self, node: &Handle, depth: usize) {
        let mut caption = None;
        let mut rows: Vec<Vec<(String, bool)>> = Vec::new();
        collect_table_rows(node, depth, &mut caption, &mut rows);
        if let Some(caption_text) = caption {
            let (text, was_truncated) = truncate_chars(&caption_text, limits::MAX_PARAGRAPH_CHARS);
            self.note_truncation(was_truncated);
            if !text.is_empty() {
                self.blocks.push(Block::Paragraph { text });
            }
        }
        if rows.iter().all(Vec::is_empty) {
            return;
        }
        let max_columns = rows.iter().map(Vec::len).max().unwrap_or(0);
        if max_columns < limits::MIN_TABLE_COLUMNS {
            // Fewer than two columns becomes a list of cell texts (§4.7).
            let mut items = Vec::new();
            for row in &rows {
                for (cell, _) in row {
                    if items.len() >= limits::MAX_LIST_ITEMS {
                        self.note_truncation(true);
                        break;
                    }
                    let (cell, was_truncated) = truncate_chars(cell, limits::MAX_LIST_ITEM_CHARS);
                    self.note_truncation(was_truncated);
                    if !cell.is_empty() {
                        items.push(cell);
                    }
                }
            }
            if !items.is_empty() {
                self.blocks.push(Block::List {
                    variant: ListVariant::Bullet,
                    items,
                });
            }
            return;
        }
        let columns_count = max_columns.min(limits::MAX_TABLE_COLUMNS);
        if max_columns > limits::MAX_TABLE_COLUMNS {
            self.note_truncation(true);
        }
        let first_row_all_headers = rows
            .first()
            .is_some_and(|row| !row.is_empty() && row.iter().all(|(_, is_th)| *is_th));
        let (column_names, data_rows) = if first_row_all_headers && rows.len() > 1 {
            let mut columns = Vec::with_capacity(columns_count);
            for index in 0..columns_count {
                let text = rows[0]
                    .get(index)
                    .map(|(text, _)| text.as_str())
                    .unwrap_or("");
                let (text, was_truncated) = truncate_chars(text, limits::MAX_TABLE_CELL_CHARS);
                self.note_truncation(was_truncated);
                columns.push(text);
            }
            (columns, rows[1..].to_vec())
        } else {
            (vec![String::new(); columns_count], rows.clone())
        };
        let mut table_rows = Vec::new();
        for row in data_rows {
            if table_rows.len() >= limits::MAX_TABLE_ROWS {
                self.note_truncation(true);
                break;
            }
            let mut cells = Vec::with_capacity(columns_count);
            for index in 0..columns_count {
                let text = row.get(index).map(|(text, _)| text.as_str()).unwrap_or("");
                let (text, was_truncated) = truncate_chars(text, limits::MAX_TABLE_CELL_CHARS);
                self.note_truncation(was_truncated);
                cells.push(text);
            }
            table_rows.push(cells);
        }
        if table_rows.is_empty() {
            return;
        }
        self.blocks.push(Block::Table {
            columns: column_names,
            rows: table_rows,
        });
    }

    fn append_inline(&mut self, text: &str) {
        // Text nodes already carry the source's inter-word whitespace; inline element text is
        // appended verbatim so punctuation does not get an invented space ("Hello <b>world</b>.").
        self.paragraph.push_str(text);
    }

    fn flush_paragraph(&mut self) {
        if self.paragraph.is_empty() {
            return;
        }
        let text = normalize_inline(&self.paragraph);
        self.paragraph.clear();
        let (text, was_truncated) = truncate_chars(&text, limits::MAX_PARAGRAPH_CHARS);
        self.note_truncation(was_truncated);
        if !text.is_empty() {
            self.blocks.push(Block::Paragraph { text });
        }
    }

    fn note_truncation(&mut self, truncated: bool) {
        if truncated {
            self.diagnostics.truncated = true;
        }
    }
}

fn collect_table_rows(
    node: &Handle,
    depth: usize,
    caption: &mut Option<String>,
    rows: &mut Vec<Vec<(String, bool)>>,
) {
    if depth > MAX_DEPTH {
        return;
    }
    let children: Vec<Handle> = node.children.borrow().iter().cloned().collect();
    for child in children {
        let NodeData::Element { name, .. } = &child.data else {
            continue;
        };
        match &*name.local {
            "caption" => {
                let mut text = String::new();
                collect_raw_text(&child, &mut text);
                let text = normalize_inline(&text);
                if !text.is_empty() && caption.is_none() {
                    *caption = Some(text);
                }
            }
            "tr" => {
                let mut row = Vec::new();
                let cells: Vec<Handle> = child.children.borrow().iter().cloned().collect();
                for cell in cells {
                    let NodeData::Element { name, .. } = &cell.data else {
                        continue;
                    };
                    if matches!(&*name.local, "td" | "th") {
                        let mut text = String::new();
                        collect_cell_text(&cell, &mut text);
                        let text = normalize_inline(&text);
                        row.push((text, &*name.local == "th"));
                    }
                }
                rows.push(row);
            }
            "thead" | "tbody" | "tfoot" => {
                collect_table_rows(&child, depth + 1, caption, rows);
            }
            "table" => {
                // Nested tables are not flattened into the parent.
            }
            _ => {}
        }
    }
}

fn collect_cell_text(node: &Handle, out: &mut String) {
    let children: Vec<Handle> = node.children.borrow().iter().cloned().collect();
    for child in children {
        match &child.data {
            NodeData::Text { contents } => out.push_str(&contents.borrow()),
            NodeData::Element { name, .. } => {
                let tag = &*name.local;
                if is_dropped_active(tag) {
                    continue;
                }
                if matches!(tag, "br") {
                    out.push('\u{2028}');
                } else if matches!(tag, "ul" | "ol" | "table") {
                    continue;
                } else {
                    collect_cell_text(&child, out);
                }
            }
            _ => {}
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TextMode {
    Inline,
    Pre,
}

fn link_text(label: &str, fallback: &str) -> (String, bool) {
    let (text, truncated) = truncate_chars(label, limits::MAX_LINK_TEXT_CHARS);
    if text.is_empty() {
        truncate_chars(fallback, limits::MAX_LINK_TEXT_CHARS)
    } else {
        (text, truncated)
    }
}

fn canonical_link_url(url: &url::Url) -> String {
    let host = url.host_str().unwrap_or("unknown");
    let mut path = url.path().to_string();
    if path.is_empty() {
        path.push('/');
    }
    format!("https://{host}{path}")
}

fn code_language(attrs: &[html5ever::Attribute]) -> Option<String> {
    let class = attribute(attrs, "class")?;
    let language = class
        .split_whitespace()
        .find_map(|token| token.strip_prefix("language-"))?;
    let language: String = language
        .chars()
        .filter(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '_' | '+' | '-')
        })
        .take(limits::MAX_CODE_LANG_CHARS)
        .collect();
    (!language.is_empty()).then_some(language)
}

fn attribute(attrs: &[html5ever::Attribute], name: &str) -> Option<String> {
    attrs
        .iter()
        .find(|attribute| &*attribute.name.local == name)
        .map(|attribute| attribute.value.to_string())
}

fn has_hidden_attribute(attrs: &[html5ever::Attribute]) -> bool {
    attrs.iter().any(|attribute| {
        let name = &*attribute.name.local;
        if name == "hidden" {
            return true;
        }
        name == "aria-hidden" && attribute.value.trim().eq_ignore_ascii_case("true")
    })
}

fn is_dropped_active(tag: &str) -> bool {
    matches!(
        tag,
        "script"
            | "style"
            | "template"
            | "noscript"
            | "iframe"
            | "object"
            | "embed"
            | "svg"
            | "canvas"
            | "video"
            | "audio"
            | "source"
            | "track"
            | "map"
            | "area"
            | "picture"
            | "frame"
            | "frameset"
    )
}

fn is_inline_tag(tag: &str) -> bool {
    matches!(
        tag,
        "strong"
            | "b"
            | "em"
            | "i"
            | "u"
            | "s"
            | "small"
            | "mark"
            | "span"
            | "abbr"
            | "cite"
            | "time"
            | "dfn"
            | "kbd"
            | "samp"
            | "var"
            | "sub"
            | "sup"
            | "del"
            | "ins"
            | "bdi"
            | "bdo"
            | "q"
    )
}

fn is_forbidden(character: char) -> bool {
    matches!(
        character as u32,
        0x00..=0x08
            | 0x0B
            | 0x0C
            | 0x0E..=0x1F
            | 0x7F
            | 0x80..=0x9F
            | 0x061C
            | 0x200E
            | 0x200F
            | 0x202A..=0x202E
            | 0x2066..=0x2069
    )
}

/// Normalize paragraph/heading/list/cell text: NFC, remove forbidden controls and bidi marks,
/// convert the explicit `<br>` sentinel to `\n`, and collapse other whitespace to one space.
pub fn normalize_inline(raw: &str) -> String {
    let normalized: String = raw.nfc().collect();
    let mut out = String::with_capacity(normalized.len());
    let mut last_space = false;
    let mut last_newline = false;
    for character in normalized.chars() {
        if is_forbidden(character) {
            continue;
        }
        if character == '\u{2028}' || character == '\u{2029}' {
            while out.ends_with(' ') {
                out.pop();
            }
            if !last_newline && !out.is_empty() {
                out.push('\n');
            }
            last_newline = true;
            last_space = false;
            continue;
        }
        if character.is_whitespace() {
            if !last_space && !last_newline && !out.is_empty() {
                out.push(' ');
                last_space = true;
            }
            continue;
        }
        out.push(character);
        last_space = false;
        last_newline = false;
    }
    out.trim().to_string()
}

fn normalize_pre(raw: &str) -> String {
    let normalized: String = raw.nfc().collect();
    let mut out = String::with_capacity(normalized.len());
    let mut previous_cr = false;
    for character in normalized.chars() {
        if is_forbidden(character) {
            continue;
        }
        if character == '\r' {
            if previous_cr {
                continue;
            }
            out.push('\n');
            previous_cr = true;
            continue;
        }
        previous_cr = false;
        out.push(if character == '\u{2028}' || character == '\u{2029}' {
            '\n'
        } else {
            character
        });
    }
    let mut lines: Vec<&str> = out.lines().map(str::trim_end).collect();
    while lines.first().is_some_and(|line| line.is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

fn truncate_chars(text: &str, max: usize) -> (String, bool) {
    let mut out = String::with_capacity(text.len().min(max.saturating_mul(4)));
    for (index, character) in text.chars().enumerate() {
        if index >= max {
            return (out, true);
        }
        out.push(character);
    }
    (out, false)
}

fn assemble_page(
    title: String,
    mut content: Vec<Block>,
    mut diagnostics: SanitizerDiagnostics,
    host: &str,
    options: &SanitizeOptions,
) -> Result<SanitizedPage, SanitizeError> {
    let mut truncated = diagnostics.truncated;
    // Reserve the mandatory provenance callout and (when shortening) the truncation callout.
    let max_content = limits::MAX_BLOCKS_PER_PAGE.saturating_sub(2);
    if content.len() > max_content {
        diagnostics.omitted_blocks += content.len() - max_content;
        content.truncate(max_content);
        truncated = true;
    }
    let provenance = provenance_callout(host, &options.operator);
    let build = |content: &[Block], with_truncation: bool| {
        let mut blocks = Vec::with_capacity(content.len() + 2);
        blocks.push(provenance.clone());
        blocks.extend_from_slice(content);
        if with_truncation {
            blocks.push(truncation_callout());
        }
        Page::new(blocks)
    };
    let with_truncation = truncated && !content.is_empty();
    let mut page = build(&content, with_truncation);
    let mut bytes = page.to_cbor().map_err(|error| {
        SanitizeError::new(
            "output_invalid",
            format!("sanitized page failed OMPage validation: {error}"),
        )
    })?;
    if bytes.len() > options.max_output_bytes {
        truncated = true;
        let with_truncation = !content.is_empty();
        // Drop trailing content blocks until the page fits, always keeping at least one content
        // block when the source had any text (§4.9 item 4).
        while bytes.len() > options.max_output_bytes && content.len() > 1 {
            content.pop();
            diagnostics.omitted_blocks += 1;
            page = build(&content, with_truncation);
            bytes = page.to_cbor().map_err(|error| {
                SanitizeError::new(
                    "output_invalid",
                    format!("sanitized page failed OMPage validation: {error}"),
                )
            })?;
        }
        if bytes.len() > options.max_output_bytes {
            return Err(SanitizeError::new(
                "output_too_large",
                format!(
                    "the mandatory provenance callout, one content block and the truncation \
                     callout exceed the {}-byte output cap",
                    options.max_output_bytes
                ),
            ));
        }
    }
    if truncated {
        diagnostics.truncated = true;
    }
    let block_id = openmesh_core::pages::block_id(&bytes);
    Ok(SanitizedPage {
        title,
        page,
        bytes,
        block_id,
        truncated,
        diagnostics,
    })
}

fn provenance_callout(host: &str, operator: &str) -> Block {
    let (operator, _) = truncate_chars(operator, limits::MAX_MIRROR_OPERATOR_CHARS);
    let text = format!(
        "This is a copy of {host} mirrored by {operator}. It may be out of date and is not the \
         original site."
    );
    let (text, _) = truncate_chars(&text, limits::MAX_CALLOUT_TEXT_CHARS);
    Block::Callout {
        variant: CalloutVariant::Info,
        title: Some(MIRRORED_COPY_TITLE.to_string()),
        text,
    }
}

fn truncation_callout() -> Block {
    Block::Callout {
        variant: CalloutVariant::Warning,
        title: Some(SHORTENED_COPY_TITLE.to_string()),
        text: TRUNCATION_TEXT.to_string(),
    }
}

/// The sanitizer profile id this module implements.
pub fn sanitizer_profile() -> &'static str {
    MIRROR_SANITIZER
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(cap: usize) -> SanitizeOptions {
        SanitizeOptions {
            page_path: "index".into(),
            source_url: "https://example.org/trails".into(),
            operator: "oslo-backbone".into(),
            same_site: vec![
                ("https://example.org/trails".into(), "index".into()),
                ("https://example.org/notes".into(), "notes".into()),
            ],
            max_output_bytes: cap,
        }
    }

    fn blocks(html: &str) -> Vec<Block> {
        sanitize_html(html.as_bytes(), None, &options(16 * 1024))
            .unwrap()
            .page
            .blocks
    }

    #[test]
    fn mandatory_callout_is_first_and_text_is_mapped() {
        let blocks = blocks(
            "<html><head><title>Trail notes</title></head><body>\
             <h1>Trail notes</h1><p>Hello <strong>world</strong>.</p>\
             <ul><li>one</li><li>two<ul><li>two.a</li></ul></li></ul>\
             <blockquote>quoted</blockquote><pre class=\"language-rust\">fn main() {}</pre>\
             <hr><p>after</p></body></html>",
        );
        assert!(matches!(
            &blocks[0],
            Block::Callout {
                variant: CalloutVariant::Info,
                title: Some(title),
                ..
            } if title == MIRRORED_COPY_TITLE
        ));
        assert!(matches!(&blocks[1], Block::Heading { level: 1, text } if text == "Trail notes"));
        assert!(matches!(&blocks[2], Block::Paragraph { text } if text == "Hello world."));
        match &blocks[3] {
            Block::List { items, .. } => {
                assert_eq!(items, &vec!["one", "two", "two.a"]);
            }
            other => panic!("expected list, got {other:?}"),
        }
        assert!(matches!(&blocks[4], Block::Quote { text, .. } if text == "quoted"));
        assert!(
            matches!(&blocks[5], Block::Code { text, lang: Some(lang) } if text == "fn main() {}" && lang == "rust")
        );
        assert!(matches!(&blocks[6], Block::Divider));
    }

    #[test]
    fn active_and_interactive_content_is_dropped() {
        let page = sanitize_html(
            b"<html><body><script>alert(1)</script><style>body{}</style>\
              <iframe src=\"https://evil\"></iframe><svg><text>x</text></svg>\
              <form><p>kept</p><input value=\"secret\"><button>go</button></form>\
              <p onclick=\"x()\" style=\"display:none\">visible</p>\
              <a href=\"javascript:alert(1)\">bad</a>\
              <a href=\"data:text/html,x\">data</a></body></html>",
            None,
            &options(16 * 1024),
        )
        .unwrap();
        assert!(
            page.page
                .blocks
                .iter()
                .any(|block| matches!(block, Block::Paragraph { text } if text.contains("kept")))
        );
        assert!(
            page.page.blocks.iter().any(
                |block| matches!(block, Block::Paragraph { text } if text.contains("visible"))
            )
        );
        let rendered = format!("{:?}", page.page.blocks);
        assert!(!rendered.contains("alert(1)"));
        assert!(!rendered.contains("secret"));
        assert!(!rendered.contains("javascript"));
        assert!(!rendered.contains("evil"));
        assert!(!rendered.contains("data:text/html"));
        assert_eq!(page.diagnostics.blocked_links, 2);
    }

    #[test]
    fn links_rewrite_same_site_and_render_external_as_text() {
        let blocks = blocks(
            "<body><p><a href=\"/notes\">notes</a> and \
             <a href=\"https://other.org/a?x=1#frag\">outside</a></p>\
             <p><a href=\"om://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/a\">mesh</a></p></body>",
        );
        assert!(blocks.iter().any(
            |block| matches!(block, Block::Link { text, to } if text == "notes" && to == "notes")
        ));
        assert!(blocks.iter().any(|block| matches!(block, Block::Paragraph { text } if text.contains("outside external link: other.org/a"))));
        assert!(blocks.iter().any(|block| matches!(block, Block::Link { text, to } if text == "mesh" && to.starts_with("om://"))));
        assert!(!format!("{blocks:?}").contains("?x=1"));
        assert!(!format!("{blocks:?}").contains("#frag"));
    }

    #[test]
    fn tables_are_bounded_and_captions_precede() {
        let blocks = blocks(
            "<body><table><caption>Numbers</caption><tr><th>A</th><th>B</th></tr>\
             <tr><td>1</td><td>2</td></tr><tr><td>3</td></tr></table>\
             <table><tr><td>one</td></tr><tr><td>two</td></tr></table></body>",
        );
        assert!(matches!(&blocks[1], Block::Paragraph { text } if text == "Numbers"));
        match &blocks[2] {
            Block::Table { columns, rows } => {
                assert_eq!(columns, &vec!["A", "B"]);
                assert_eq!(rows, &vec![vec!["1", "2"], vec!["3", ""]]);
            }
            other => panic!("expected table, got {other:?}"),
        }
        assert!(matches!(&blocks[3], Block::List { items, .. } if items == &vec!["one", "two"]));
    }

    #[test]
    fn text_safety_and_entities_are_normalized() {
        let html = "<body><p>caf\u{0065}\u{0301} \u{202E}evil\u{202C} &amp; &lt;tag&gt;</p>\
             <p>a<br>b</p><p>\u{0000}\u{0007}clean</p></body>";
        let page = sanitize_html(html.as_bytes(), None, &options(16 * 1024)).unwrap();
        let rendered = format!("{:?}", page.page.blocks);
        assert!(rendered.contains("café"), "{rendered}");
        assert!(!rendered.contains('\u{202E}'));
        assert!(rendered.contains("& <tag>"), "{rendered}");
        assert!(rendered.contains("a\\nb"), "{rendered}");
    }

    #[test]
    fn oversized_output_has_explicit_truncation_callout() {
        let mut html = String::from("<body>");
        for index in 0..80 {
            html.push_str(&format!("<p>paragraph {index} {}</p>", "x".repeat(80)));
        }
        html.push_str("</body>");
        let page = sanitize_html(html.as_bytes(), None, &options(1200)).unwrap();
        assert!(page.truncated);
        assert!(matches!(
            page.page.blocks.first(),
            Some(Block::Callout { title: Some(title), .. }) if title == MIRRORED_COPY_TITLE
        ));
        assert!(matches!(
            page.page.blocks.last(),
            Some(Block::Callout { variant: CalloutVariant::Warning, title: Some(title), .. }) if title == SHORTENED_COPY_TITLE
        ));
        assert!(page.bytes.len() <= 1200);
        assert_eq!(page.bytes, page.page.to_cbor().unwrap());
    }

    #[test]
    fn output_too_large_is_an_explicit_error() {
        let error = sanitize_html(b"<body><p>hello</p></body>", None, &options(40)).unwrap_err();
        assert_eq!(error.code, "output_too_large");
    }

    #[test]
    fn same_input_produces_identical_bytes_and_block_id() {
        let html =
            b"<html><body><h1>Title</h1><p>Body</p><ul><li>a</li><li>b</li></ul></body></html>";
        let first = sanitize_html(html, None, &options(4096)).unwrap();
        let second = sanitize_html(html, None, &options(4096)).unwrap();
        assert_eq!(first.bytes, second.bytes);
        assert_eq!(first.block_id, second.block_id);
        assert_eq!(first.title, second.title);
    }

    #[test]
    fn unsupported_charset_and_invalid_utf8_fail_closed() {
        assert_eq!(
            decode_html(b"<p>x</p>", Some("definitely-not-a-charset"))
                .unwrap_err()
                .code,
            "unsupported_charset"
        );
        assert_eq!(
            decode_html(&[0xFF, 0xFE, 0x00], Some("utf-8"))
                .unwrap_err()
                .code,
            "invalid_encoding"
        );
    }

    #[test]
    fn hidden_nodes_and_boilerplate_are_dropped() {
        let page = sanitize_html(
            b"<body><nav>menu</nav><aside>x</aside><footer>f</footer>\
              <p hidden>hidden</p><p aria-hidden=\"true\">also hidden</p><p>shown</p></body>",
            None,
            &options(4096),
        )
        .unwrap();
        let rendered = format!("{:?}", page.page.blocks);
        assert!(!rendered.contains("menu"));
        assert!(!rendered.contains("hidden"));
        assert!(rendered.contains("shown"));
    }
}
