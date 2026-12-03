//! Markdown-structure-aware chunking with fenced code block preservation,
//! bilingual section tagging, exact 1-based line spans, and deterministic
//! offline token estimation.

use serde::{Deserialize, Serialize};

use crate::knowledge::document::KnowledgeDocument;

const ENGLISH_MARKER: &str = "<!-- lbc:en -->";
const THAI_MARKER: &str = "<!-- lbc:th -->";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChunkKind {
    Preamble,
    Section,
    Code,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Chunk {
    pub chunk_id: String,
    pub source_id: String,
    pub chunk_index: usize,
    pub heading_path: Vec<String>,
    pub start_line: usize,
    pub end_line: usize,
    pub kind: ChunkKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language_hint: Option<String>,
    pub text: String,
    pub token_estimate: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding: Option<Vec<f32>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkConfig {
    pub target_tokens: usize,
    pub max_tokens: usize,
    pub overlap_tokens: usize,
}

impl Default for ChunkConfig {
    fn default() -> Self {
        Self {
            target_tokens: 350,
            max_tokens: 512,
            overlap_tokens: 40,
        }
    }
}

/// Deterministic offline token estimator tuned for English, code symbols, and
/// Thai/CJK scripts without requiring an external tokenizer crate.
pub fn estimate_tokens(text: &str) -> usize {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum RunKind {
        None,
        AsciiWord,
        AsciiPunct,
        NonAscii,
    }

    let mut total = 0usize;
    let mut run_kind = RunKind::None;
    let mut run_len = 0usize;

    let flush = |kind: RunKind, len: usize, total: &mut usize| {
        if len == 0 {
            return;
        }
        *total += match kind {
            RunKind::None => 0,
            RunKind::AsciiWord => len.div_ceil(4),
            RunKind::AsciiPunct => len.div_ceil(2),
            RunKind::NonAscii => len.div_ceil(2),
        };
    };

    for ch in text.chars() {
        let next = if ch.is_whitespace() {
            RunKind::None
        } else if ch.is_ascii_alphanumeric() || ch == '_' {
            RunKind::AsciiWord
        } else if ch.is_ascii_punctuation() {
            RunKind::AsciiPunct
        } else {
            RunKind::NonAscii
        };

        if next == run_kind && next != RunKind::None {
            run_len += 1;
        } else {
            flush(run_kind, run_len, &mut total);
            run_kind = next;
            run_len = usize::from(next != RunKind::None);
        }
    }
    flush(run_kind, run_len, &mut total);
    total
}

#[derive(Debug)]
struct RawSection<'a> {
    heading_path: Vec<String>,
    kind: ChunkKind,
    language_hint: Option<String>,
    lines: Vec<(usize, &'a str)>,
}

#[derive(Debug)]
struct AtomicBlock<'a> {
    is_code: bool,
    lines: Vec<(usize, &'a str)>,
    tokens: usize,
}

pub fn chunk_document(doc: &KnowledgeDocument, config: ChunkConfig) -> Vec<Chunk> {
    let target_tokens = config.target_tokens.max(16);
    let max_tokens = config.max_tokens.max(target_tokens);
    let overlap_tokens = config.overlap_tokens.min(target_tokens / 2);

    let sections = split_into_sections(doc);
    let mut chunks = Vec::new();

    for section in sections {
        let trimmed = trim_blank_lines(&section.lines);
        if trimmed.is_empty() {
            continue;
        }

        let section_text = join_lines(trimmed);
        let section_tokens = estimate_tokens(&section_text);
        if section_tokens <= max_tokens {
            chunks.push(make_chunk(
                &doc.source_id,
                0,
                section.heading_path,
                trimmed.first().map_or(1, |(n, _)| *n),
                trimmed.last().map_or(1, |(n, _)| *n),
                section.kind,
                section.language_hint,
                section_text,
                section_tokens,
            ));
            continue;
        }

        let blocks = split_into_atomic_blocks(trimmed);
        emit_split_section(
            &doc.source_id,
            &section.heading_path,
            section.kind,
            section.language_hint.as_deref(),
            &blocks,
            target_tokens,
            max_tokens,
            overlap_tokens,
            &mut chunks,
        );
    }

    for (index, chunk) in chunks.iter_mut().enumerate() {
        chunk.chunk_index = index;
        chunk.chunk_id = format!("{}#c{index}", doc.source_id);
    }
    chunks
}

fn split_into_sections(doc: &KnowledgeDocument) -> Vec<RawSection<'_>> {
    let mut sections = Vec::new();
    let mut heading_stack: Vec<(usize, String)> = Vec::new();
    let mut current_lines: Vec<(usize, &str)> = Vec::new();
    let mut current_kind = ChunkKind::Preamble;
    let mut language_hint: Option<String> = None;
    let mut fence: Option<(char, usize)> = None;

    let build_heading_path = |stack: &[(usize, String)]| -> Vec<String> {
        let mut path = Vec::with_capacity(stack.len() + 1);
        if !doc.title.trim().is_empty() {
            path.push(doc.title.trim().to_owned());
        }
        for (_, label) in stack {
            if path.last().is_some_and(|last| last == label) {
                continue;
            }
            path.push(label.clone());
        }
        path
    };

    for (idx, line) in doc.body.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = line.trim_start();

        if let Some(marker) = update_fence(&mut fence, trimmed) {
            if marker == FenceEvent::Inside || marker == FenceEvent::Closed {
                current_lines.push((line_no, line));
                continue;
            }
            if marker == FenceEvent::Opened {
                current_lines.push((line_no, line));
                continue;
            }
        }

        let trimmed_both = trimmed.trim_end();
        if trimmed_both.eq_ignore_ascii_case(ENGLISH_MARKER) {
            if !current_lines.is_empty() {
                sections.push(RawSection {
                    heading_path: build_heading_path(&heading_stack),
                    kind: current_kind,
                    language_hint: language_hint.clone(),
                    lines: std::mem::take(&mut current_lines),
                });
            }
            heading_stack.clear();
            current_kind = ChunkKind::Preamble;
            language_hint = Some("en".to_owned());
            continue;
        }
        if trimmed_both.eq_ignore_ascii_case(THAI_MARKER) {
            if !current_lines.is_empty() {
                sections.push(RawSection {
                    heading_path: build_heading_path(&heading_stack),
                    kind: current_kind,
                    language_hint: language_hint.clone(),
                    lines: std::mem::take(&mut current_lines),
                });
            }
            heading_stack.clear();
            current_kind = ChunkKind::Preamble;
            language_hint = Some("th".to_owned());
            continue;
        }

        if let Some((level, heading_text)) = parse_atx_heading(trimmed) {
            if !current_lines.is_empty() {
                sections.push(RawSection {
                    heading_path: build_heading_path(&heading_stack),
                    kind: current_kind,
                    language_hint: language_hint.clone(),
                    lines: std::mem::take(&mut current_lines),
                });
            }
            while heading_stack.last().is_some_and(|(lvl, _)| *lvl >= level) {
                heading_stack.pop();
            }
            let hashes = "#".repeat(level);
            heading_stack.push((level, format!("{hashes} {heading_text}")));
            current_kind = ChunkKind::Section;
            current_lines.push((line_no, line));
            continue;
        }

        current_lines.push((line_no, line));
    }

    if !current_lines.is_empty() {
        sections.push(RawSection {
            heading_path: build_heading_path(&heading_stack),
            kind: current_kind,
            language_hint,
            lines: current_lines,
        });
    }

    sections
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FenceEvent {
    Opened,
    Inside,
    Closed,
}

fn update_fence(fence: &mut Option<(char, usize)>, trimmed: &str) -> Option<FenceEvent> {
    if let Some(marker @ ('`' | '~')) = trimmed.chars().next() {
        let count = trimmed.chars().take_while(|c| *c == marker).count();
        if count >= 3 {
            match *fence {
                None => {
                    *fence = Some((marker, count));
                    return Some(FenceEvent::Opened);
                }
                Some((open, open_count))
                    if marker == open
                        && count >= open_count
                        && trimmed[count..].trim().is_empty() =>
                {
                    *fence = None;
                    return Some(FenceEvent::Closed);
                }
                Some(_) => return Some(FenceEvent::Inside),
            }
        }
    }
    if fence.is_some() {
        Some(FenceEvent::Inside)
    } else {
        None
    }
}

fn parse_atx_heading(trimmed: &str) -> Option<(usize, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=4).contains(&hashes) {
        return None;
    }
    let rest = &trimmed[hashes..];
    if !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    let title = rest.trim().trim_end_matches('#').trim();
    if title.is_empty() {
        return None;
    }
    Some((hashes, title))
}

fn trim_blank_lines<'a, 'b>(lines: &'b [(usize, &'a str)]) -> &'b [(usize, &'a str)] {
    let start = lines
        .iter()
        .position(|(_, line)| !line.trim().is_empty())
        .unwrap_or(lines.len());
    let end = lines
        .iter()
        .rposition(|(_, line)| !line.trim().is_empty())
        .map_or(start, |idx| idx + 1);
    &lines[start..end]
}

fn split_into_atomic_blocks<'a>(lines: &[(usize, &'a str)]) -> Vec<AtomicBlock<'a>> {
    let mut blocks = Vec::new();
    let mut current: Vec<(usize, &'a str)> = Vec::new();
    let mut fence: Option<(char, usize)> = None;

    let flush_block =
        |buf: &mut Vec<(usize, &'a str)>, is_code: bool, out: &mut Vec<AtomicBlock<'a>>| {
            let trimmed = trim_blank_lines(buf);
            if trimmed.is_empty() {
                buf.clear();
                return;
            }
            let owned = trimmed.to_vec();
            let tokens = estimate_tokens(&join_lines(&owned));
            out.push(AtomicBlock {
                is_code,
                lines: owned,
                tokens,
            });
            buf.clear();
        };

    for &(line_no, line) in lines {
        let trimmed = line.trim_start();
        let was_in_fence = fence.is_some();
        let event = update_fence(&mut fence, trimmed);

        match event {
            Some(FenceEvent::Opened) => {
                if !current.is_empty() {
                    flush_block(&mut current, false, &mut blocks);
                }
                current.push((line_no, line));
            }
            Some(FenceEvent::Inside) => {
                current.push((line_no, line));
            }
            Some(FenceEvent::Closed) => {
                current.push((line_no, line));
                flush_block(&mut current, true, &mut blocks);
            }
            None => {
                debug_assert!(!was_in_fence);
                if line.trim().is_empty() {
                    flush_block(&mut current, false, &mut blocks);
                } else {
                    current.push((line_no, line));
                }
            }
        }
    }

    if !current.is_empty() {
        flush_block(&mut current, fence.is_some(), &mut blocks);
    }

    blocks
}

#[allow(clippy::too_many_arguments)]
fn emit_split_section<'a>(
    source_id: &str,
    heading_path: &[String],
    default_kind: ChunkKind,
    language_hint: Option<&str>,
    blocks: &[AtomicBlock<'a>],
    target_tokens: usize,
    max_tokens: usize,
    overlap_tokens: usize,
    out: &mut Vec<Chunk>,
) {
    let mut buf: Vec<(usize, &'a str)> = Vec::new();
    let mut buf_tokens = 0usize;
    let mut last_non_code_lines: Vec<(usize, &'a str)> = Vec::new();

    let flush_buf = |buf: &mut Vec<(usize, &'a str)>,
                     buf_tokens: &mut usize,
                     last_non_code: &mut Vec<(usize, &'a str)>,
                     out: &mut Vec<Chunk>| {
        let trimmed = trim_blank_lines(buf);
        if trimmed.is_empty() {
            buf.clear();
            *buf_tokens = 0;
            return;
        }
        let text = join_lines(trimmed);
        let tokens = estimate_tokens(&text);
        let start_line = trimmed.first().map_or(1, |(n, _)| *n);
        let end_line = trimmed.last().map_or(1, |(n, _)| *n);
        out.push(make_chunk(
            source_id,
            0,
            heading_path.to_vec(),
            start_line,
            end_line,
            default_kind,
            language_hint.map(str::to_owned),
            text,
            tokens,
        ));
        *last_non_code = extract_trailing_non_code_lines(trimmed, overlap_tokens);
        buf.clear();
        *buf_tokens = 0;
    };

    for block in blocks {
        if block.tokens > max_tokens {
            flush_buf(&mut buf, &mut buf_tokens, &mut last_non_code_lines, out);
            if block.is_code {
                let text = join_lines(&block.lines);
                let tokens = estimate_tokens(&text);
                out.push(make_chunk(
                    source_id,
                    0,
                    heading_path.to_vec(),
                    block.lines.first().map_or(1, |(n, _)| *n),
                    block.lines.last().map_or(1, |(n, _)| *n),
                    ChunkKind::Code,
                    language_hint.map(str::to_owned),
                    text,
                    tokens,
                ));
                last_non_code_lines.clear();
            } else {
                emit_oversized_prose(
                    source_id,
                    heading_path,
                    default_kind,
                    language_hint,
                    &block.lines,
                    max_tokens,
                    out,
                );
                last_non_code_lines = extract_trailing_non_code_lines(&block.lines, overlap_tokens);
            }
            continue;
        }

        let needs_flush = !buf.is_empty()
            && (buf_tokens + block.tokens > max_tokens
                || (buf_tokens >= target_tokens && buf_tokens + block.tokens > target_tokens));

        if needs_flush {
            flush_buf(&mut buf, &mut buf_tokens, &mut last_non_code_lines, out);
            if !block.is_code && !last_non_code_lines.is_empty() {
                let overlap_est = estimate_tokens(&join_lines(&last_non_code_lines));
                if overlap_est + block.tokens <= max_tokens {
                    buf.extend_from_slice(&last_non_code_lines);
                    buf_tokens = overlap_est;
                }
            }
        }

        if !buf.is_empty() {
            // Preserve blank separator line visually when blocks are non-contiguous.
            let prev_end = buf.last().map_or(0, |(n, _)| *n);
            let next_start = block.lines.first().map_or(0, |(n, _)| *n);
            if next_start > prev_end + 1 {
                buf.push((prev_end + 1, ""));
            }
        }
        buf.extend_from_slice(&block.lines);
        buf_tokens += block.tokens;
    }

    flush_buf(&mut buf, &mut buf_tokens, &mut last_non_code_lines, out);
}

fn emit_oversized_prose(
    source_id: &str,
    heading_path: &[String],
    kind: ChunkKind,
    language_hint: Option<&str>,
    lines: &[(usize, &str)],
    max_tokens: usize,
    out: &mut Vec<Chunk>,
) {
    let mut current: Vec<(usize, String)> = Vec::new();
    let mut current_tokens = 0usize;

    let flush =
        |current: &mut Vec<(usize, String)>, current_tokens: &mut usize, out: &mut Vec<Chunk>| {
            if current.is_empty() {
                return;
            }
            let start_line = current.first().map_or(1, |(n, _)| *n);
            let end_line = current.last().map_or(1, |(n, _)| *n);
            let text = current
                .iter()
                .map(|(_, line)| line.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let tokens = estimate_tokens(&text);
            out.push(make_chunk(
                source_id,
                0,
                heading_path.to_vec(),
                start_line,
                end_line,
                kind,
                language_hint.map(str::to_owned),
                text,
                tokens,
            ));
            current.clear();
            *current_tokens = 0;
        };

    for &(line_no, line) in lines {
        let line_tokens = estimate_tokens(line);
        if line_tokens > max_tokens {
            flush(&mut current, &mut current_tokens, out);
            for segment in split_long_line(line, max_tokens) {
                let seg_tokens = estimate_tokens(&segment);
                out.push(make_chunk(
                    source_id,
                    0,
                    heading_path.to_vec(),
                    line_no,
                    line_no,
                    kind,
                    language_hint.map(str::to_owned),
                    segment,
                    seg_tokens,
                ));
            }
            continue;
        }
        if !current.is_empty() && current_tokens + line_tokens > max_tokens {
            flush(&mut current, &mut current_tokens, out);
        }
        current.push((line_no, line.to_owned()));
        current_tokens += line_tokens;
    }

    flush(&mut current, &mut current_tokens, out);
}

fn split_long_line(line: &str, max_tokens: usize) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    for word in line.split_whitespace() {
        let candidate = if current.is_empty() {
            word.to_owned()
        } else {
            format!("{current} {word}")
        };
        if !current.is_empty() && estimate_tokens(&candidate) > max_tokens {
            parts.push(std::mem::take(&mut current));
            current.push_str(word);
        } else {
            current = candidate;
        }
    }
    if !current.is_empty() {
        parts.push(current);
    }
    if parts.is_empty() && !line.trim().is_empty() {
        parts.push(line.trim().to_owned());
    }
    parts
}

fn extract_trailing_non_code_lines<'a>(
    lines: &[(usize, &'a str)],
    overlap_tokens: usize,
) -> Vec<(usize, &'a str)> {
    if overlap_tokens == 0 || lines.is_empty() {
        return Vec::new();
    }
    // Never carry overlap from inside a fenced code block.
    let mut fence: Option<(char, usize)> = None;
    let mut code_flags = Vec::with_capacity(lines.len());
    for &(_, line) in lines {
        let in_code = update_fence(&mut fence, line.trim_start()).is_some();
        code_flags.push(in_code);
    }

    let mut chosen = Vec::new();
    let mut tokens = 0usize;
    for (&item, &is_code) in lines.iter().zip(code_flags.iter()).rev() {
        if is_code {
            break;
        }
        let line_tokens = estimate_tokens(item.1);
        if !chosen.is_empty() && tokens + line_tokens > overlap_tokens {
            break;
        }
        chosen.push(item);
        tokens += line_tokens;
        if tokens >= overlap_tokens {
            break;
        }
    }
    chosen.reverse();
    trim_blank_lines(&chosen).to_vec()
}

fn join_lines(lines: &[(usize, &str)]) -> String {
    let mut out = String::new();
    for (idx, (_, line)) in lines.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(line);
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn make_chunk(
    source_id: &str,
    chunk_index: usize,
    heading_path: Vec<String>,
    start_line: usize,
    end_line: usize,
    kind: ChunkKind,
    language_hint: Option<String>,
    text: String,
    token_estimate: usize,
) -> Chunk {
    Chunk {
        chunk_id: format!("{source_id}#c{chunk_index}"),
        source_id: source_id.to_owned(),
        chunk_index,
        heading_path,
        start_line,
        end_line,
        kind,
        language_hint,
        text,
        token_estimate,
        embedding: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge::loader::parse_document_for_source;

    fn sample_doc(body: &str) -> KnowledgeDocument {
        let raw = format!("---\nid: sample\ntitle: Sample Guide\n---\n{body}");
        parse_document_for_source("sample.md", &raw, "project", "sample.md", true).unwrap()
    }

    #[test]
    fn respects_heading_hierarchy_and_ignores_hashes_inside_fences() {
        let doc = sample_doc(
            "Intro paragraph.\n\n## Problem\n\nDetails:\n```python\n# Not a heading\ndef f():\n    pass\n```\n\n### Root Cause\n\nBorrow checker conflict.\n\n## Solution\n\n~~~bash\n## Also not a heading\necho fixed\n~~~\n",
        );
        let chunks = chunk_document(&doc, ChunkConfig::default());
        assert_eq!(chunks.len(), 4);
        assert_eq!(chunks[0].kind, ChunkKind::Preamble);
        assert_eq!(chunks[0].heading_path, vec!["Sample Guide"]);
        assert_eq!(chunks[0].start_line, 1);
        assert_eq!(chunks[0].end_line, 1);

        assert_eq!(chunks[1].kind, ChunkKind::Section);
        assert_eq!(chunks[1].heading_path, vec!["Sample Guide", "## Problem"]);
        assert!(chunks[1].text.contains("# Not a heading"));

        assert_eq!(
            chunks[2].heading_path,
            vec!["Sample Guide", "## Problem", "### Root Cause"]
        );
        assert!(chunks[2].text.contains("Borrow checker conflict."));

        assert_eq!(chunks[3].heading_path, vec!["Sample Guide", "## Solution"]);
        assert!(chunks[3].text.contains("## Also not a heading"));
        assert_eq!(chunks[3].chunk_id, "project:sample#c3");
    }

    #[test]
    fn preserves_oversized_fenced_code_block_as_atomic_code_chunk() {
        let code_lines: String = (0..90)
            .map(|i| format!("let variable_{i} = compute_value_for_item({i});\n"))
            .collect();
        let doc = sample_doc(&format!(
            "## Implementation\n\nBefore code.\n\n```rust\n{code_lines}```\n\nAfter code.\n"
        ));
        let config = ChunkConfig {
            target_tokens: 60,
            max_tokens: 100,
            overlap_tokens: 15,
        };
        let chunks = chunk_document(&doc, config);
        let code_chunks: Vec<_> = chunks
            .iter()
            .filter(|c| c.kind == ChunkKind::Code)
            .collect();
        assert_eq!(code_chunks.len(), 1);
        assert!(code_chunks[0].text.starts_with("```rust"));
        assert!(code_chunks[0].text.ends_with("```"));
        assert!(code_chunks[0].text.contains("variable_0"));
        assert!(code_chunks[0].text.contains("variable_89"));
    }

    #[test]
    fn soft_splits_large_section_with_overlapping_line_spans() {
        let paragraphs: String = (0..12)
            .map(|i| {
                format!(
                    "Paragraph {i} explains how deterministic indexing avoids stale state across workspace builds.\n\n"
                )
            })
            .collect();
        let doc = sample_doc(&format!("## Architecture\n\n{paragraphs}"));
        let config = ChunkConfig {
            target_tokens: 45,
            max_tokens: 70,
            overlap_tokens: 15,
        };
        let chunks = chunk_document(&doc, config);
        assert!(chunks.len() >= 3);
        assert!(
            chunks
                .windows(2)
                .any(|pair| pair[1].start_line <= pair[0].end_line),
            "expected consecutive split chunks to carry overlapping line spans"
        );
        for chunk in &chunks {
            assert!(chunk.token_estimate <= config.max_tokens);
        }
    }

    #[test]
    fn tracks_bilingual_markers_independently() {
        let doc = sample_doc(
            "<!-- lbc:en -->\n## Summary\nUse a reference instead of moving.\n\n<!-- lbc:th -->\n## สรุป\nใช้การยืมค่าแทนการย้ายความเป็นเจ้าของ\n",
        );
        let chunks = chunk_document(&doc, ChunkConfig::default());
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].language_hint.as_deref(), Some("en"));
        assert_eq!(chunks[1].language_hint.as_deref(), Some("th"));
        assert!(!chunks[0].text.contains("<!-- lbc:"));
        assert!(!chunks[1].text.contains("<!-- lbc:"));
    }

    #[test]
    fn token_estimator_is_deterministic_and_thai_aware() {
        assert_eq!(estimate_tokens(""), 0);
        let en = estimate_tokens("Borrow the String value with &value");
        let th = estimate_tokens("ใช้การยืมค่าแทนการย้ายความเป็นเจ้าของ");
        assert!(en >= 6);
        assert!(th >= 12);
        assert_eq!(en, estimate_tokens("Borrow the String value with &value"));
    }
}
