//! Phase 1 minimal text post-processing. See `docs/design.md` §7.5.

use bindery_ir::layout::RegionType;

/// Apply the Phase 1 cleanups to a single region's OCR output.
pub fn clean_text(raw: &str, rt: &RegionType) -> String {
    let normalized = normalize_whitespace(raw);
    match rt {
        RegionType::Heading { .. } => collapse_lines(&normalized),
        _ => join_hyphenated_lines(&normalized),
    }
}

fn normalize_whitespace(s: &str) -> String {
    // Collapse runs of intra-line whitespace, keep \n boundaries.
    s.lines()
        .map(|l| {
            let mut out = String::with_capacity(l.len());
            let mut prev_space = false;
            for c in l.chars() {
                if c.is_whitespace() {
                    if !prev_space {
                        out.push(' ');
                    }
                    prev_space = true;
                } else {
                    out.push(c);
                    prev_space = false;
                }
            }
            out.trim().to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim_matches('\n')
        .to_owned()
}

fn collapse_lines(s: &str) -> String {
    s.split('\n')
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Phase 1 hyphenation: if a line ends in `-` and the next line starts with
/// a lowercase ASCII letter, treat the hyphen as a soft line-break and
/// concatenate the two halves with no space.
fn join_hyphenated_lines(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let lines: Vec<&str> = s.split('\n').collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim_end();
        if line.ends_with('-') && i + 1 < lines.len() {
            let next = lines[i + 1].trim_start();
            if next.chars().next().is_some_and(|c| c.is_ascii_lowercase()) {
                let head = &line[..line.len() - 1];
                out.push_str(head);
                out.push_str(next);
                i += 2;
                if i < lines.len() {
                    out.push(' ');
                }
                continue;
            }
        }
        out.push_str(line);
        i += 1;
        if i < lines.len() {
            out.push(' ');
        }
    }
    out.trim().to_owned()
}

/// Heuristic check: does this paragraph look like a TOC entry or a stitched
/// concatenation of TOC entries?
///
/// A TOC entry typically has a label, a run of leader characters
/// (often OCR-mangled: `....`, `....+s+++++:`, `..---`, etc.), and a
/// trailing page number. After OCR the leader run is unreliable and
/// multiple TOC lines often get joined into one paragraph (so the trailing
/// digit no longer survives at the end of the text). We accept the text
/// as TOC-like if EITHER:
///
/// - it ends in a digit AND has at least one run of repeated punctuation
///   characters of length >= 3; OR
/// - it has at least two such repeated-punctuation runs anywhere (typical
///   of multiple TOC entries stitched into a single OCR paragraph).
pub fn looks_like_toc_entry(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return false;
    }
    let runs = count_repeated_punct_runs(t, 3);
    let has_digit = t.chars().any(|c| c.is_ascii_digit());
    // A long-leader run plus any digit anywhere is a strong TOC signal,
    // even when multiple TOC lines are stitched into one OCR paragraph
    // and the trailing page number is no longer at the very end.
    if runs >= 1 && has_digit {
        return true;
    }
    if runs >= 2 {
        return true;
    }
    false
}

fn count_repeated_punct_runs(s: &str, min_len: usize) -> usize {
    let bytes = s.as_bytes();
    let mut count = 0;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if !c.is_ascii_alphanumeric() && c != b' ' {
            let mut run = 1;
            while i + run < bytes.len() && bytes[i + run] == c {
                run += 1;
            }
            if run >= min_len {
                count += 1;
            }
            i += run;
        } else {
            i += 1;
        }
    }
    count
}

/// Pull a leading footnote marker (e.g. "1.", "*", "†") off the text.
pub fn extract_footnote_marker(text: &str) -> Option<String> {
    let trimmed = text.trim_start();
    let mut chars = trimmed.chars();
    let first = chars.next()?;
    if matches!(first, '*' | '†' | '‡' | '§') {
        return Some(first.to_string());
    }
    if first.is_ascii_digit() {
        let mut marker = String::from(first);
        for c in chars {
            if c.is_ascii_digit() {
                marker.push(c);
            } else {
                break;
            }
        }
        return Some(marker);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_simple_hyphen() {
        let input = "exam-\nple of word break";
        let out = join_hyphenated_lines(input);
        assert_eq!(out, "example of word break");
    }

    #[test]
    fn preserve_legitimate_hyphen() {
        let input = "well-known\nphrase";
        let out = join_hyphenated_lines(input);
        // line-internal hyphen unchanged, lines joined with space
        assert_eq!(out, "well-known phrase");
    }

    #[test]
    fn no_join_when_next_line_capitalized() {
        let input = "Sentence-\nNext starts capitalized";
        let out = join_hyphenated_lines(input);
        assert_eq!(out, "Sentence- Next starts capitalized");
    }

    #[test]
    fn whitespace_normalization() {
        let input = "  hello   world\n  next   line  ";
        assert_eq!(normalize_whitespace(input), "hello world\nnext line");
    }

    #[test]
    fn footnote_marker_digit() {
        assert_eq!(extract_footnote_marker("1. See also"), Some("1".into()));
        assert_eq!(extract_footnote_marker("12. Two digits"), Some("12".into()));
    }

    #[test]
    fn footnote_marker_symbol() {
        assert_eq!(extract_footnote_marker("* note"), Some("*".into()));
        assert_eq!(extract_footnote_marker("† dagger"), Some("†".into()));
    }

    #[test]
    fn heading_collapse() {
        let out = clean_text("Chapter\nOne\n", &RegionType::Heading { level_hint: 1 });
        assert_eq!(out, "Chapter One");
    }

    #[test]
    fn toc_entry_detection() {
        assert!(looks_like_toc_entry("Acknowledgments .......... 13"));
        assert!(looks_like_toc_entry("Introduction by Lord British ..... 17"));
        assert!(looks_like_toc_entry("Chapter 1 ........+s+++++: 25"));
        assert!(looks_like_toc_entry("CASTLE ___ 42"));
        assert!(!looks_like_toc_entry("This is a normal paragraph that ends with year 1992."));
        assert!(!looks_like_toc_entry("Hello world"));
        assert!(!looks_like_toc_entry(""));
    }

    #[test]
    fn toc_concatenated_entries_detected() {
        let stitched = "Part |  A Decade in the Dungeons: Ten Years of Ultima. From the \
            Lone Star State to Sosarian Shores ........... The Closet Game Designer \
            ........s.:sssssessessssss";
        assert!(looks_like_toc_entry(stitched));
        let stitched2 = "Backstage at the Castle: The Design and Development of Ultima \
            V1.........s0000s000008 89 Visinig Of A DNC We NV";
        assert!(looks_like_toc_entry(stitched2));
    }
}
