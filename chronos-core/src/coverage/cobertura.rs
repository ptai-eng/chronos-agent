//! Hardened pure-Rust streaming Cobertura XML parser (zero external XML crates).
//!
//! Security invariants:
//! - Hard-rejects `<!DOCTYPE` and `<!ENTITY` (case-insensitive) anywhere in the payload.
//! - Decodes ONLY the 5 standard XML entities (`&amp;`, `&lt;`, `&gt;`, `&quot;`, `&apos;`);
//!   any other entity reference fails closed.
//! - Bounds nesting depth (`<= 256`) and merges duplicate `<class filename="...">` entries
//!   by `max(hits)` per line (and `max` per-line `(covered, total)` branch tuples).

use anyhow::{bail, Result};
use std::collections::BTreeMap;

use super::{CoverageFormat, ParsedCoverageFile};

const MAX_XML_DEPTH: usize = 256;

#[derive(Default)]
struct CoberturaFileAcc {
    raw_path: String,
    line_hits: BTreeMap<usize, u64>,
    line_branches: BTreeMap<usize, (u32, u32)>, // line -> (covered, total)
}

/// Parse a Cobertura XML report without external XML crates.
pub fn parse_cobertura(content: &str) -> Result<Vec<ParsedCoverageFile>> {
    reject_dtd_and_entities(content)?;

    let bytes = content.as_bytes();
    let mut pos = 0usize;
    let mut saw_coverage_root = false;
    let mut depth = 0usize;
    let mut in_sources = false;
    let mut capturing_source: Option<String> = None;
    let mut source_hints: Vec<String> = Vec::new();
    let mut class_stack: Vec<Option<String>> = Vec::new();
    let mut files: BTreeMap<String, CoberturaFileAcc> = BTreeMap::new();

    while pos < bytes.len() {
        let Some(rel_lt) = content[pos..].find('<') else {
            if let Some(ref mut buf) = capturing_source {
                buf.push_str(&decode_xml_entities(&content[pos..])?);
            }
            break;
        };
        let lt = pos + rel_lt;
        if let Some(ref mut buf) = capturing_source {
            buf.push_str(&decode_xml_entities(&content[pos..lt])?);
        }

        if content[lt..].starts_with("<!--") {
            let Some(end_rel) = content[lt + 4..].find("-->") else {
                bail!("Malformed Cobertura XML: unterminated comment");
            };
            pos = lt + 4 + end_rel + 3;
            continue;
        }
        if content[lt..].starts_with("<?") {
            let Some(end_rel) = content[lt + 2..].find("?>") else {
                bail!("Malformed Cobertura XML: unterminated processing instruction");
            };
            pos = lt + 2 + end_rel + 2;
            continue;
        }
        if content[lt..].starts_with("<![CDATA[") {
            let Some(end_rel) = content[lt + 9..].find("]]>") else {
                bail!("Malformed Cobertura XML: unterminated CDATA section");
            };
            if let Some(ref mut buf) = capturing_source {
                buf.push_str(&content[lt + 9..lt + 9 + end_rel]);
            }
            pos = lt + 9 + end_rel + 3;
            continue;
        }
        if content[lt..].starts_with("<!") {
            bail!("Security: forbidden markup declaration in Cobertura XML");
        }

        let tag_end = find_tag_end(content, lt + 1)?;
        let raw_tag = content[lt + 1..tag_end].trim();
        pos = tag_end + 1;

        if raw_tag.is_empty() {
            bail!("Malformed Cobertura XML: empty tag");
        }

        if let Some(end_name_raw) = raw_tag.strip_prefix('/') {
            let name = end_name_raw.trim();
            depth = depth.saturating_sub(1);
            match name {
                "source" => {
                    if let Some(raw_src) = capturing_source.take() {
                        let cleaned = raw_src.trim();
                        if !cleaned.is_empty() && !source_hints.iter().any(|s| s == cleaned) {
                            source_hints.push(cleaned.to_string());
                        }
                    }
                }
                "sources" => in_sources = false,
                "class" => {
                    class_stack.pop();
                }
                _ => {}
            }
            continue;
        }

        let (tag_body, self_closing) = if let Some(stripped) = raw_tag.strip_suffix('/') {
            (stripped.trim_end(), true)
        } else {
            (raw_tag, false)
        };

        let (tag_name, attrs) = parse_tag_name_and_attrs(tag_body)?;

        if !self_closing {
            depth += 1;
            if depth > MAX_XML_DEPTH {
                bail!("Cobertura XML exceeds maximum nesting depth ({MAX_XML_DEPTH})");
            }
        }

        match tag_name {
            "coverage" => saw_coverage_root = true,
            "sources" => {
                if !self_closing {
                    in_sources = true;
                }
            }
            "source" => {
                if in_sources && !self_closing {
                    capturing_source = Some(String::new());
                }
            }
            "class" => {
                let filename = attrs
                    .iter()
                    .find(|(k, _)| *k == "filename")
                    .map(|(_, v)| v.trim())
                    .filter(|s| !s.is_empty());
                let key = filename.map(|f| {
                    let norm = f.replace('\\', "/");
                    files.entry(norm.clone()).or_insert_with(|| CoberturaFileAcc {
                        raw_path: f.to_string(),
                        ..Default::default()
                    });
                    norm
                });
                if !self_closing {
                    class_stack.push(key);
                }
            }
            "line" => {
                if let Some(Some(ref file_key)) = class_stack.last() {
                    if let Some(acc) = files.get_mut(file_key) {
                        record_cobertura_line(acc, &attrs);
                    }
                }
            }
            _ => {}
        }
    }

    if !saw_coverage_root {
        bail!("Invalid Cobertura XML: missing <coverage> root element");
    }
    if files.is_empty() {
        bail!("Cobertura XML contains no <class filename=\"...\"> coverage entries");
    }

    let mut out = Vec::with_capacity(files.len());
    for acc in files.into_values() {
        let mut branches_found = 0u32;
        let mut branches_hit = 0u32;
        for &(covered, total) in acc.line_branches.values() {
            branches_found = branches_found.saturating_add(total);
            branches_hit = branches_hit.saturating_add(covered.min(total));
        }
        out.push(ParsedCoverageFile {
            raw_path: acc.raw_path,
            format: CoverageFormat::Cobertura,
            line_hits: acc.line_hits,
            branches_found,
            branches_hit,
            source_hints: source_hints.clone(),
        });
    }
    Ok(out)
}

fn reject_dtd_and_entities(content: &str) -> Result<()> {
    if contains_ascii_ignore_case(content.as_bytes(), b"<!doctype") {
        bail!("Security: Cobertura XML rejected because <!DOCTYPE declarations are forbidden (XXE protection)");
    }
    if contains_ascii_ignore_case(content.as_bytes(), b"<!entity") {
        bail!("Security: Cobertura XML rejected because <!ENTITY declarations are forbidden (XXE protection)");
    }
    Ok(())
}

fn contains_ascii_ignore_case(haystack: &[u8], needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() || haystack.len() < needle_lower.len() {
        return false;
    }
    haystack
        .windows(needle_lower.len())
        .any(|w| w.eq_ignore_ascii_case(needle_lower))
}

fn find_tag_end(content: &str, start: usize) -> Result<usize> {
    let bytes = content.as_bytes();
    let mut i = start;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Ok(i),
            None => {}
        }
        i += 1;
    }
    bail!("Malformed Cobertura XML: unterminated tag")
}

fn parse_tag_name_and_attrs(body: &str) -> Result<(&str, Vec<(&str, String)>)> {
    let name_end = body
        .find(|c: char| c.is_ascii_whitespace())
        .unwrap_or(body.len());
    let name = &body[..name_end];
    if name.is_empty() {
        bail!("Malformed Cobertura XML: missing tag name");
    }

    let mut attrs = Vec::new();
    let mut rest = body[name_end..].trim_start();
    while !rest.is_empty() {
        let Some(eq_idx) = rest.find('=') else {
            break;
        };
        let key = rest[..eq_idx].trim();
        let after_eq = rest[eq_idx + 1..].trim_start();
        let mut chars = after_eq.chars();
        let Some(quote) = chars.next().filter(|c| *c == '"' || *c == '\'') else {
            bail!("Malformed Cobertura XML: unquoted attribute '{key}'");
        };
        let val_slice = &after_eq[quote.len_utf8()..];
        let Some(end_q) = val_slice.find(quote) else {
            bail!("Malformed Cobertura XML: unterminated attribute '{key}'");
        };
        let decoded = decode_xml_entities(&val_slice[..end_q])?;
        attrs.push((key, decoded));
        rest = val_slice[end_q + quote.len_utf8()..].trim_start();
    }

    Ok((name, attrs))
}

fn record_cobertura_line(acc: &mut CoberturaFileAcc, attrs: &[(&str, String)]) {
    let Some(line_no) = attrs
        .iter()
        .find(|(k, _)| *k == "number")
        .and_then(|(_, v)| v.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
    else {
        return;
    };
    let hits = attrs
        .iter()
        .find(|(k, _)| *k == "hits")
        .and_then(|(_, v)| v.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let entry = acc.line_hits.entry(line_no).or_insert(0);
    if hits > *entry {
        *entry = hits;
    }

    if let Some((_, cond)) = attrs.iter().find(|(k, _)| *k == "condition-coverage") {
        if let Some((covered, total)) = parse_condition_coverage(cond) {
            let b_entry = acc.line_branches.entry(line_no).or_insert((0, 0));
            b_entry.0 = b_entry.0.max(covered);
            b_entry.1 = b_entry.1.max(total);
            b_entry.0 = b_entry.0.min(b_entry.1);
        }
    }
}

/// Extract `(covered, total)` from Cobertura `condition-coverage="50% (1/2)"`.
fn parse_condition_coverage(raw: &str) -> Option<(u32, u32)> {
    let open = raw.rfind('(')?;
    let close = raw[open + 1..].find(')')?;
    let inner = &raw[open + 1..open + 1 + close];
    let (cov_s, tot_s) = inner.split_once('/')?;
    let covered = cov_s.trim().parse::<u32>().ok()?;
    let total = tot_s.trim().parse::<u32>().ok()?;
    if total == 0 {
        return None;
    }
    Some((covered.min(total), total))
}

/// Decode strictly the 5 predefined XML 1.0 entities; fail closed on any other `&...`.
fn decode_xml_entities(raw: &str) -> Result<String> {
    if !raw.contains('&') {
        return Ok(raw.to_string());
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';') else {
            bail!("Security: unterminated or unsupported XML entity in Cobertura XML");
        };
        let entity = &after[..semi];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            other => bail!(
                "Security: forbidden or unsupported XML entity '&{other};' in Cobertura XML"
            ),
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    Ok(out)
}
