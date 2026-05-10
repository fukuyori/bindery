//! Stage 3: assemble EPUB 3 from an [`ExtractedDocument`]. See `docs/design.md` §8.
//!
//! Phase 1 scope: single-chapter, paragraphs + headings only. Figures,
//! footnotes, captions, and multi-chapter splitting land in Phase 2.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use std::collections::HashMap;

use bindery_ir::extracted::{Element, ExtractedDocument, FigureAssetId};
use bindery_ir::metadata::BookMetadata;
use serde::Deserialize;
use thiserror::Error;
use uuid::Uuid;
use zip::CompressionMethod;
use zip::write::{SimpleFileOptions, ZipWriter};

#[derive(Debug, Error)]
pub enum EpubError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("zip error: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("failed to parse {what}: {source}")]
    Parse {
        what: &'static str,
        #[source]
        source: serde_json::Error,
    },
    #[error("failed to parse metadata TOML: {0}")]
    Toml(#[from] toml::de::Error),
}

pub type Result<T, E = EpubError> = std::result::Result<T, E>;

/// User-facing build options for Stage 3.
#[derive(Debug, Default)]
pub struct EpubBuildOptions {
    pub metadata_override: BookMetadata,
    /// Optional directory holding Stage 1 page PNGs (`pages/pNNN.png`).
    /// Required for cover extraction; otherwise covers are skipped.
    pub layout_dir: Option<PathBuf>,
    pub covers: CoverOptions,
}

/// Selection of which rasterized pages to use as front and back covers.
///
/// `None` means "auto" — front defaults to page 1, back to the last page.
/// `Some(0)` disables the cover. `Some(n)` uses page `n` (1-indexed).
#[derive(Debug, Clone, Copy, Default)]
pub struct CoverOptions {
    pub front: CoverChoice,
    pub back: CoverChoice,
}

#[derive(Debug, Clone, Copy, Default)]
pub enum CoverChoice {
    #[default]
    Auto,
    None,
    Page(u32),
}

#[derive(Debug, Deserialize)]
struct MetadataFile {
    #[serde(default)]
    book: BookMetadata,
}

impl EpubBuildOptions {
    pub fn load_metadata_toml(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)?;
        let parsed: MetadataFile = toml::from_str(&raw)?;
        Ok(Self {
            metadata_override: parsed.book,
            ..Self::default()
        })
    }
}

/// Read `extracted.json` (and the figures dir) and write a complete EPUB to `out_path`.
pub fn build_epub(
    extracted_dir: &Path,
    out_path: &Path,
    opts: &EpubBuildOptions,
) -> Result<()> {
    let extracted_json_path = extracted_dir.join("extracted.json");
    let raw = fs::read_to_string(&extracted_json_path)?;
    let extracted: ExtractedDocument = serde_json::from_str(&raw).map_err(|source| {
        EpubError::Parse { what: "extracted.json", source }
    })?;

    let metadata = resolve_metadata(&extracted, &opts.metadata_override);
    let figure_hrefs = collect_figure_hrefs(&extracted);
    let chapters = build_chapters(&extracted, &figure_hrefs);
    let covers = resolve_covers(&extracted, opts);
    write_epub(out_path, &metadata, &chapters, &extracted, extracted_dir, &covers)?;
    Ok(())
}

#[derive(Debug)]
struct ResolvedCovers {
    front: Option<CoverImage>,
    back: Option<CoverImage>,
}

#[derive(Debug)]
struct CoverImage {
    /// Path to the source PNG on disk.
    src_path: PathBuf,
    /// File extension (`png`, `jpg`).
    ext: String,
}

fn resolve_covers(doc: &ExtractedDocument, opts: &EpubBuildOptions) -> ResolvedCovers {
    let last_page = doc.pages.iter().map(|p| p.page_num).max().unwrap_or(0);
    let layout_dir = opts.layout_dir.as_deref();
    ResolvedCovers {
        front: pick_cover(layout_dir, opts.covers.front, 1),
        back: pick_cover(layout_dir, opts.covers.back, last_page),
    }
}

fn pick_cover(layout_dir: Option<&Path>, choice: CoverChoice, default_page: u32) -> Option<CoverImage> {
    let layout_dir = layout_dir?;
    let page = match choice {
        CoverChoice::Auto => default_page,
        CoverChoice::None => return None,
        CoverChoice::Page(n) => n,
    };
    if page == 0 {
        return None;
    }
    let candidate = layout_dir
        .join("pages")
        .join(format!("p{:03}.png", page));
    if candidate.is_file() {
        Some(CoverImage { src_path: candidate, ext: "png".into() })
    } else {
        tracing::warn!(
            page,
            path = %candidate.display(),
            "cover page image not found; skipping"
        );
        None
    }
}

/// Map each figure asset to the EPUB-internal href it'll be packaged at.
/// The href is relative to the package root, e.g. `images/p042-f01.png`.
fn collect_figure_hrefs(doc: &ExtractedDocument) -> HashMap<FigureAssetId, String> {
    let mut out = HashMap::new();
    for fig in &doc.figures {
        let file_name = fig
            .file_path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| format!("{}.bin", fig.id));
        out.insert(fig.id.clone(), format!("images/{}", file_name));
    }
    out
}

#[derive(Debug)]
struct ResolvedMetadata {
    title: String,
    author: String,
    language: String,
    identifier: String,
    publication_date: Option<String>,
    publisher: Option<String>,
}

fn resolve_metadata(doc: &ExtractedDocument, override_: &BookMetadata) -> ResolvedMetadata {
    ResolvedMetadata {
        title: override_
            .title
            .clone()
            .or_else(|| doc.metadata.embedded_title.clone())
            .or_else(|| {
                doc.metadata
                    .source_path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "Untitled".into()),
        author: override_
            .author
            .clone()
            .or_else(|| doc.metadata.embedded_author.clone())
            .unwrap_or_else(|| "Unknown".into()),
        language: override_.language.clone().unwrap_or_else(|| "en".into()),
        identifier: override_
            .identifier
            .clone()
            .unwrap_or_else(|| format!("urn:uuid:{}", Uuid::new_v4())),
        publication_date: override_.publication_date.clone(),
        publisher: override_.publisher.clone(),
    }
}

#[derive(Debug)]
struct Chapter {
    title: String,
    body_xhtml: String,
}

/// Phase 1: emit a single chapter containing all extracted paragraphs,
/// headings, and inline figures, in page order. Captions and footnotes
/// are dropped (Phase 2).
fn build_chapters(
    doc: &ExtractedDocument,
    figure_hrefs: &HashMap<FigureAssetId, String>,
) -> Vec<Chapter> {
    let mut body = String::new();
    let mut prev_paragraph_open = false;
    let mut prev_text_buf = String::new();

    let flush_paragraph = |buf: &mut String, body: &mut String| {
        if !buf.is_empty() {
            body.push_str("    <p>");
            body.push_str(&xml_escape(buf));
            body.push_str("</p>\n");
            buf.clear();
        }
    };

    for page in &doc.pages {
        for el in &page.elements {
            match el {
                Element::Heading { level_hint, text, .. } => {
                    if is_likely_garbage(text, true) {
                        continue;
                    }
                    flush_paragraph(&mut prev_text_buf, &mut body);
                    prev_paragraph_open = false;
                    let level = (*level_hint).clamp(1, 6);
                    body.push_str(&format!(
                        "    <h{level}>{}</h{level}>\n",
                        xml_escape(text),
                        level = level
                    ));
                }
                Element::Paragraph { text, ends_mid_sentence, .. } => {
                    if is_likely_garbage(text, false) {
                        continue;
                    }
                    if prev_paragraph_open && should_join(&prev_text_buf, text) {
                        prev_text_buf.push(' ');
                        prev_text_buf.push_str(text.trim_start());
                    } else {
                        flush_paragraph(&mut prev_text_buf, &mut body);
                        prev_text_buf.push_str(text);
                    }
                    prev_paragraph_open = *ends_mid_sentence;
                    if !ends_mid_sentence {
                        flush_paragraph(&mut prev_text_buf, &mut body);
                    }
                }
                Element::FigureRef { asset_id, .. } => {
                    flush_paragraph(&mut prev_text_buf, &mut body);
                    prev_paragraph_open = false;
                    if let Some(href) = figure_hrefs.get(asset_id) {
                        // Chapter XHTML lives at content/chXXX.xhtml; image
                        // is at images/<file>. The relative href therefore
                        // climbs one level.
                        body.push_str(&format!(
                            "    <figure><img src=\"../{}\" alt=\"\"/></figure>\n",
                            xml_attr_escape(href),
                        ));
                    }
                }
                // Phase 1: drop these
                Element::Caption { .. } | Element::Footnote { .. } => {}
            }
        }
    }
    flush_paragraph(&mut prev_text_buf, &mut body);

    vec![Chapter { title: "Body".into(), body_xhtml: body }]
}

fn should_join(prev: &str, next: &str) -> bool {
    let next_first = next.trim_start().chars().next();
    matches!(next_first, Some(c) if c.is_lowercase()) && !prev.is_empty()
}

/// Heuristic noise filter for residual OCR garbage that survives the
/// upstream pipeline (PDF-text-layer hybrid + TOC/Header drops). Designed
/// to cut single-letter "headings", page-number-only paragraphs, decorative
/// lines like `VV VV`, and stray drop-cap fragments.
fn is_likely_garbage(text: &str, is_heading: bool) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    let total = trimmed.chars().count();
    let alpha = trimmed.chars().filter(|c| c.is_alphabetic()).count();
    let digits = trimmed.chars().filter(|c| c.is_ascii_digit()).count();

    // Pure digits (e.g. printer countdowns "10987654321", page numbers).
    if alpha == 0 && digits > 0 {
        return true;
    }

    if is_heading {
        // Headings need at least one credible word.
        if alpha < 4 {
            return true;
        }
        if !contains_word_of_len(trimmed, 4) {
            return true;
        }
        // 50%+ alphabetic — block "VV VV" / "cP os ne" only weakly,
        // these still slip through and need future dictionary checks.
        if alpha * 2 < total {
            return true;
        }
    } else {
        if alpha < 5 {
            return true;
        }
        if alpha * 100 < total * 30 {
            return true;
        }
    }
    false
}

fn contains_word_of_len(s: &str, min_len: usize) -> bool {
    let mut run = 0;
    for c in s.chars() {
        if c.is_alphabetic() {
            run += 1;
            if run >= min_len {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

fn write_epub(
    out_path: &Path,
    meta: &ResolvedMetadata,
    chapters: &[Chapter],
    extracted: &ExtractedDocument,
    extracted_dir: &Path,
    covers: &ResolvedCovers,
) -> Result<()> {
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let file = File::create(out_path)?;
    let mut zip = ZipWriter::new(file);

    // mimetype: STORED, must be first entry, exact bytes.
    zip.start_file(
        "mimetype",
        SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
    )?;
    zip.write_all(b"application/epub+zip")?;

    let deflate = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    zip.start_file("META-INF/container.xml", deflate)?;
    zip.write_all(container_xml().as_bytes())?;

    zip.start_file("EPUB/styles/main.css", deflate)?;
    zip.write_all(default_css().as_bytes())?;

    let mut manifest_items: Vec<ManifestItem> = Vec::new();
    let mut spine: Vec<SpineEntry> = Vec::new();

    manifest_items.push(ManifestItem {
        id: "css".into(),
        href: "styles/main.css".into(),
        media_type: "text/css".into(),
        properties: None,
    });

    // Front cover (must be early in spine; the cover image gets the
    // EPUB 3 cover-image property so reading systems show it as the thumbnail).
    if let Some(front) = &covers.front {
        let img_href = format!("images/cover-front.{}", front.ext);
        let mut data = Vec::new();
        File::open(&front.src_path)?.read_to_end(&mut data)?;
        zip.start_file(format!("EPUB/{}", img_href), deflate)?;
        zip.write_all(&data)?;
        manifest_items.push(ManifestItem {
            id: "cover-image".into(),
            href: img_href.clone(),
            media_type: guess_image_media_type(&img_href).into(),
            properties: Some("cover-image".into()),
        });
        let xhtml_href = "content/cover-front.xhtml".to_string();
        zip.start_file(format!("EPUB/{}", xhtml_href), deflate)?;
        zip.write_all(cover_xhtml(meta, &img_href, "Cover").as_bytes())?;
        manifest_items.push(ManifestItem {
            id: "cover-front".into(),
            href: xhtml_href,
            media_type: "application/xhtml+xml".into(),
            properties: None,
        });
        spine.push(SpineEntry { idref: "cover-front".into(), linear: true });
    }

    // Chapters
    for (i, ch) in chapters.iter().enumerate() {
        let id = format!("ch{:03}", i + 1);
        let href = format!("content/{}.xhtml", id);
        zip.start_file(format!("EPUB/{}", href), deflate)?;
        zip.write_all(chapter_xhtml(&ch.title, &ch.body_xhtml, meta).as_bytes())?;
        manifest_items.push(ManifestItem {
            id: id.clone(),
            href,
            media_type: "application/xhtml+xml".into(),
            properties: None,
        });
        spine.push(SpineEntry { idref: id, linear: true });
    }

    // Back cover, appended at the end of the spine.
    if let Some(back) = &covers.back {
        let img_href = format!("images/cover-back.{}", back.ext);
        let mut data = Vec::new();
        File::open(&back.src_path)?.read_to_end(&mut data)?;
        zip.start_file(format!("EPUB/{}", img_href), deflate)?;
        zip.write_all(&data)?;
        manifest_items.push(ManifestItem {
            id: "cover-back-image".into(),
            href: img_href.clone(),
            media_type: guess_image_media_type(&img_href).into(),
            properties: None,
        });
        let xhtml_href = "content/cover-back.xhtml".to_string();
        zip.start_file(format!("EPUB/{}", xhtml_href), deflate)?;
        zip.write_all(cover_xhtml(meta, &img_href, "Back Cover").as_bytes())?;
        manifest_items.push(ManifestItem {
            id: "cover-back".into(),
            href: xhtml_href,
            media_type: "application/xhtml+xml".into(),
            properties: None,
        });
        spine.push(SpineEntry { idref: "cover-back".into(), linear: true });
    }

    // Phase 1: figures aren't placed inline, but copy them into the package
    // anyway so the `figures/` referenced in extracted.json don't dangle.
    let figures_src = extracted_dir.join("figures");
    if figures_src.is_dir() {
        for fig in &extracted.figures {
            let src = if fig.file_path.is_absolute() {
                fig.file_path.clone()
            } else {
                extracted_dir.join(&fig.file_path)
            };
            if !src.exists() {
                continue;
            }
            let file_name = src
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| format!("{}.bin", fig.id));
            let href = format!("images/{}", file_name);
            let mut data = Vec::new();
            File::open(&src)?.read_to_end(&mut data)?;
            zip.start_file(format!("EPUB/{}", href), deflate)?;
            zip.write_all(&data)?;
            manifest_items.push(ManifestItem {
                id: format!("img-{}", fig.id),
                href,
                media_type: guess_image_media_type(&file_name).into(),
                properties: None,
            });
        }
    }

    // Navigation document (EPUB 3)
    zip.start_file("EPUB/nav.xhtml", deflate)?;
    zip.write_all(nav_xhtml(meta, chapters).as_bytes())?;
    manifest_items.push(ManifestItem {
        id: "nav".into(),
        href: "nav.xhtml".into(),
        media_type: "application/xhtml+xml".into(),
        properties: Some("nav".into()),
    });

    // package.opf
    zip.start_file("EPUB/package.opf", deflate)?;
    zip.write_all(package_opf(meta, &manifest_items, &spine).as_bytes())?;

    zip.finish()?;
    Ok(())
}

#[derive(Debug)]
struct ManifestItem {
    id: String,
    href: String,
    media_type: String,
    properties: Option<String>,
}

#[derive(Debug)]
struct SpineEntry {
    idref: String,
    linear: bool,
}

fn container_xml() -> &'static str {
    r#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="EPUB/package.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>
"#
}

fn default_css() -> &'static str {
    r#"body { margin: 0 1em; line-height: 1.5; }
h1, h2, h3 { line-height: 1.2; }
p { margin: 0.4em 0; text-indent: 1.2em; }
p:first-of-type, h1 + p, h2 + p, h3 + p { text-indent: 0; }
"#
}

fn chapter_xhtml(title: &str, body: &str, meta: &ResolvedMetadata) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops" xml:lang="{lang}" lang="{lang}">
<head>
  <meta charset="utf-8"/>
  <title>{title}</title>
  <link rel="stylesheet" type="text/css" href="../styles/main.css"/>
</head>
<body>
{body}</body>
</html>
"#,
        lang = xml_attr_escape(&meta.language),
        title = xml_escape(title),
        body = body,
    )
}

fn cover_xhtml(meta: &ResolvedMetadata, image_href: &str, title: &str) -> String {
    // Cover page sits at content/cover-*.xhtml; image is at images/...
    // so the relative href climbs one level.
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops" xml:lang="{lang}" lang="{lang}">
<head>
  <meta charset="utf-8"/>
  <title>{title}</title>
  <style type="text/css">
    body {{ margin: 0; padding: 0; text-align: center; }}
    img {{ max-width: 100%; max-height: 100vh; }}
  </style>
</head>
<body epub:type="cover">
  <img src="../{img}" alt="{title}"/>
</body>
</html>
"#,
        lang = xml_attr_escape(&meta.language),
        title = xml_escape(title),
        img = xml_attr_escape(image_href),
    )
}

fn nav_xhtml(meta: &ResolvedMetadata, chapters: &[Chapter]) -> String {
    let mut items = String::new();
    for (i, ch) in chapters.iter().enumerate() {
        let href = format!("content/ch{:03}.xhtml", i + 1);
        items.push_str(&format!(
            "      <li><a href=\"{}\">{}</a></li>\n",
            href,
            xml_escape(&ch.title),
        ));
    }
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops" xml:lang="{lang}" lang="{lang}">
<head>
  <meta charset="utf-8"/>
  <title>{title}</title>
</head>
<body>
  <nav epub:type="toc" id="toc">
    <h1>{title}</h1>
    <ol>
{items}    </ol>
  </nav>
</body>
</html>
"#,
        lang = xml_attr_escape(&meta.language),
        title = xml_escape(&meta.title),
        items = items,
    )
}

fn package_opf(
    meta: &ResolvedMetadata,
    items: &[ManifestItem],
    spine_entries: &[SpineEntry],
) -> String {
    let mut manifest = String::new();
    for item in items {
        let props = item
            .properties
            .as_deref()
            .map(|p| format!(" properties=\"{}\"", xml_attr_escape(p)))
            .unwrap_or_default();
        manifest.push_str(&format!(
            "    <item id=\"{}\" href=\"{}\" media-type=\"{}\"{}/>\n",
            xml_attr_escape(&item.id),
            xml_attr_escape(&item.href),
            xml_attr_escape(&item.media_type),
            props,
        ));
    }
    let mut spine = String::new();
    for entry in spine_entries {
        let linear = if entry.linear { "" } else { " linear=\"no\"" };
        spine.push_str(&format!(
            "    <itemref idref=\"{}\"{}/>\n",
            xml_attr_escape(&entry.idref),
            linear,
        ));
    }
    let date = meta
        .publication_date
        .clone()
        .unwrap_or_else(|| current_iso8601_date());
    let publisher = meta
        .publisher
        .as_deref()
        .map(|p| format!("    <dc:publisher>{}</dc:publisher>\n", xml_escape(p)))
        .unwrap_or_default();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="pub-id" xml:lang="{lang}">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:identifier id="pub-id">{id}</dc:identifier>
    <dc:title>{title}</dc:title>
    <dc:creator>{author}</dc:creator>
    <dc:language>{lang}</dc:language>
    <dc:date>{date}</dc:date>
{publisher}    <meta property="dcterms:modified">{date}T00:00:00Z</meta>
  </metadata>
  <manifest>
{manifest}  </manifest>
  <spine>
{spine}  </spine>
</package>
"#,
        lang = xml_attr_escape(&meta.language),
        id = xml_escape(&meta.identifier),
        title = xml_escape(&meta.title),
        author = xml_escape(&meta.author),
        date = xml_escape(&date),
        publisher = publisher,
        manifest = manifest,
        spine = spine,
    )
}

fn current_iso8601_date() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Days since 1970-01-01
    let days = secs / 86_400;
    let (y, m, d) = days_to_ymd(days as i64);
    format!("{:04}-{:02}-{:02}", y, m, d)
}

fn days_to_ymd(mut days: i64) -> (i32, u32, u32) {
    // Civil-from-days, Howard Hinnant.
    days += 719_468;
    let era = if days >= 0 { days } else { days - 146_096 } / 146_097;
    let doe = (days - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = (y + if m <= 2 { 1 } else { 0 }) as i32;
    (y, m, d)
}

fn guess_image_media_type(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else if lower.ends_with(".gif") {
        "image/gif"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else if lower.ends_with(".svg") {
        "image/svg+xml"
    } else {
        "application/octet-stream"
    }
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

fn xml_attr_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}

#[allow(dead_code)]
fn _path_is_absolute(p: &PathBuf) -> bool {
    p.is_absolute()
}

#[cfg(test)]
mod tests {
    use super::*;
    use bindery_ir::extracted::{ExtractedDocument, ExtractedPage};
    use bindery_ir::layout::RegionId;
    use bindery_ir::metadata::SourceMetadata;
    use std::path::PathBuf;

    fn fixture_doc() -> ExtractedDocument {
        ExtractedDocument {
            metadata: SourceMetadata {
                source_path: PathBuf::from("test.pdf"),
                page_count: 1,
                embedded_title: Some("Test Book".into()),
                embedded_author: None,
                embedded_creation_date: None,
            },
            pages: vec![ExtractedPage {
                page_num: 1,
                elements: vec![
                    Element::Heading {
                        level_hint: 1,
                        text: "Chapter 1".into(),
                        source_region: RegionId::new(1, 0),
                    },
                    Element::Paragraph {
                        text: "Hello world.".into(),
                        source_region: RegionId::new(1, 1),
                        ends_mid_sentence: false,
                    },
                    Element::Paragraph {
                        text: "Sentence broken across".into(),
                        source_region: RegionId::new(1, 2),
                        ends_mid_sentence: true,
                    },
                    Element::Paragraph {
                        text: "pages here.".into(),
                        source_region: RegionId::new(2, 0),
                        ends_mid_sentence: false,
                    },
                ],
            }],
            figures: vec![],
        }
    }

    #[test]
    fn chapter_join_paragraphs_across_break() {
        let chs = build_chapters(&fixture_doc(), &HashMap::new());
        assert_eq!(chs.len(), 1);
        let body = &chs[0].body_xhtml;
        assert!(body.contains("<h1>Chapter 1</h1>"));
        assert!(body.contains("<p>Hello world.</p>"));
        assert!(body.contains("<p>Sentence broken across pages here.</p>"));
    }

    #[test]
    fn chapter_emits_figure_inline() {
        let mut doc = fixture_doc();
        let fig_id = FigureAssetId::new(1, 0);
        doc.figures.push(bindery_ir::extracted::FigureAsset {
            id: fig_id.clone(),
            file_path: std::path::PathBuf::from("figures/p001-f00.png"),
            original_bbox: bindery_ir::layout::BBox { x_min: 0, y_min: 0, x_max: 10, y_max: 10 },
            page_num: 1,
        });
        doc.pages[0].elements.insert(
            1,
            Element::FigureRef {
                asset_id: fig_id.clone(),
                source_region: bindery_ir::layout::RegionId::new(1, 99),
            },
        );
        let mut hrefs = HashMap::new();
        hrefs.insert(fig_id, "images/p001-f00.png".to_string());
        let chs = build_chapters(&doc, &hrefs);
        let body = &chs[0].body_xhtml;
        assert!(body.contains("<figure><img src=\"../images/p001-f00.png\""));
    }

    #[test]
    fn xml_escape_basics() {
        assert_eq!(xml_escape("a & b <c>"), "a &amp; b &lt;c&gt;");
    }

    #[test]
    fn garbage_filter_blocks_obvious_junk() {
        // Pure digits
        assert!(is_likely_garbage("10987654321", false));
        // Single colon heading
        assert!(is_likely_garbage(":", true));
        // Tiny fragment "ima"
        assert!(is_likely_garbage("ima", false));
        // "VV VV" — no 4-letter run
        assert!(is_likely_garbage("VV VV", true));
        // Page-number-only paragraph
        assert!(is_likely_garbage("135", false));
    }

    #[test]
    fn garbage_filter_keeps_real_text() {
        assert!(!is_likely_garbage("Hello, this is a real sentence.", false));
        assert!(!is_likely_garbage("PART I", true));
        assert!(!is_likely_garbage("CHAPTER 1", true));
        assert!(!is_likely_garbage(
            "Acknowledgments and notes from the editor follow this preface.",
            false
        ));
    }

    #[test]
    fn build_epub_writes_valid_zip_structure() {
        let tmp = tempdir();
        let extracted_dir = tmp.join("extracted");
        fs::create_dir_all(&extracted_dir).unwrap();
        let json = serde_json::to_string(&fixture_doc()).unwrap();
        fs::write(extracted_dir.join("extracted.json"), json).unwrap();
        let out = tmp.join("out.epub");
        build_epub(&extracted_dir, &out, &EpubBuildOptions::default()).unwrap();
        // First file in zip must be `mimetype`, STORED, with exact content.
        let bytes = fs::read(&out).unwrap();
        // local file header: 0x04034b50; filename starts at offset 30
        assert_eq!(&bytes[0..4], b"PK\x03\x04");
        let name_len = u16::from_le_bytes([bytes[26], bytes[27]]) as usize;
        let name = std::str::from_utf8(&bytes[30..30 + name_len]).unwrap();
        assert_eq!(name, "mimetype");
        // Compression method == 0 (stored)
        assert_eq!(u16::from_le_bytes([bytes[8], bytes[9]]), 0);
    }

    fn tempdir() -> PathBuf {
        let base = std::env::temp_dir().join(format!("bindery-epub-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&base).unwrap();
        base
    }
}
