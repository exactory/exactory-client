//! A link-only Markdown scanner. Mask non-prose without moving any source
//! offsets, collect definitions, then resolve each use at its original offset.

use super::reader::{Issue, ReadResult, validate_path};
use std::collections::BTreeMap;

pub(super) struct Reference<'a> {
    pub raw: &'a str,
    pub line: usize,
    pub column: usize,
    pub image: bool,
}

const MAX_LINKS: usize = 50_000;
const MAX_DESTINATION: usize = 4096;

fn count_run(bytes: &[u8], ch: u8) -> usize {
    bytes.iter().take_while(|&&b| b == ch).count()
}

fn skip_indent(mut column: usize, mut body: &[u8]) -> (usize, &[u8]) {
    while let Some((&ch, rest)) = body.split_first() {
        match ch {
            b' ' => column += 1,
            b'\t' => column += 4 - column % 4,
            _ => break,
        }
        body = rest;
    }
    (column, body)
}

fn list_marker_width(body: &[u8]) -> Option<usize> {
    let width = match body.first()? {
        b'-' | b'+' | b'*' => 1,
        b'0'..=b'9' => {
            let digits = body.iter().take_while(|b| b.is_ascii_digit()).count();
            if digits > 9 || !matches!(body.get(digits), Some(b'.' | b')')) {
                return None;
            }
            digits + 1
        }
        _ => return None,
    };
    matches!(body.get(width), None | Some(b' ' | b'\t')).then_some(width)
}

enum Container {
    Item(usize),
    Quote,
}

#[derive(Default)]
struct Blocks {
    containers: Vec<Container>,
    fence: Option<(u8, usize)>,
    paragraph: bool,
}

impl Blocks {
    // List indentation uses display columns. Return a byte offset to mask the
    // prefix without changing the source locations of links or definitions.
    fn prose_start(&mut self, line: &[u8]) -> Option<usize> {
        let (mut column, mut body) = skip_indent(0, line);
        let mut base = 0;
        let mut depth = 0;
        loop {
            if body.is_empty() {
                self.paragraph = false;
                return None;
            }
            // A continuation can return to any enclosing item, even after a blank line.
            if let Some(Container::Item(content)) = self.containers.get(depth)
                && column >= *content
            {
                base = *content;
                depth += 1;
                continue;
            }
            let quoted = column - base <= 3 && body.starts_with(b">");
            let continues_quote =
                quoted && matches!(self.containers.get(depth), Some(Container::Quote));
            if depth < self.containers.len() && !continues_quote {
                self.containers.truncate(depth);
                self.fence = None;
            }
            if !continues_quote && let Some((ch, n)) = self.fence {
                let width = count_run(body, ch);
                if column - base <= 3
                    && width >= n
                    && body[width..].iter().all(u8::is_ascii_whitespace)
                {
                    self.fence = None;
                }
                return None;
            }
            if column - base >= 4 {
                // Indented code cannot interrupt an open paragraph.
                return self.paragraph.then_some(line.len() - body.len());
            }
            if quoted {
                if !continues_quote {
                    self.containers.push(Container::Quote);
                    self.paragraph = false;
                }
                base = column + 1;
                (column, body) = skip_indent(base, &body[1..]);
                base += usize::from(column > base);
            } else if let Some(width) = list_marker_width(body) {
                let end = column + width;
                (column, body) = skip_indent(end, &body[width..]);
                // More than four spaces after a marker start indented code.
                base = if body.is_empty() || column - end > 4 {
                    end + 1
                } else {
                    column
                };
                self.containers.push(Container::Item(base));
                self.paragraph = false;
            } else {
                break;
            }
            depth += 1;
        }
        if let Some(&ch @ (b'`' | b'~')) = body.first() {
            let n = count_run(body, ch);
            if n >= 3 && (ch != b'`' || !body[n..].contains(&ch)) {
                self.fence = Some((ch, n));
                self.paragraph = false;
                return None;
            }
        }
        self.paragraph = true;
        Some(line.len() - body.len())
    }
}

fn mask_nonprose(bytes: &mut [u8]) {
    let mut i = 0;
    let mut blocks = Blocks::default();
    // Remember runs for which there is no closing delimiter so unmatched
    // backticks do not repeatedly rescan a long paragraph.
    let mut unmatched = BTreeMap::new();
    while i < bytes.len() {
        if i == 0 || bytes[i - 1] == b'\n' {
            let end = i + bytes[i..]
                .iter()
                .position(|&b| b == b'\n')
                .unwrap_or(bytes.len() - i);
            let line = &bytes[i..end];
            let Some(prefix) = blocks.prose_start(line.strip_suffix(b"\r").unwrap_or(line)) else {
                bytes[i..end].fill(b' ');
                i = end + 1;
                continue;
            };
            bytes[i..i + prefix].fill(b' ');
            i += prefix;
        }
        if bytes[i] == b'\\' {
            i += if bytes.get(i + 1).is_some_and(u8::is_ascii_punctuation) {
                2
            } else {
                1
            };
        } else if bytes[i..].starts_with(b"<!--") {
            let len = bytes[i + 4..]
                .windows(3)
                .position(|p| p == b"-->")
                .map_or(bytes.len() - i, |p| p + 7);
            bytes[i..i + len].fill(b' ');
            i += len;
        } else if bytes[i] == b'`' {
            let width = count_run(&bytes[i..], b'`');
            let start = i;
            i += width;
            if unmatched.get(&width).is_some_and(|end| *end >= i) {
                continue;
            }
            let mut j = i;
            while j < bytes.len() && !bytes[j..].starts_with(b"\n\n") {
                if bytes[j] != b'`' {
                    j += 1;
                    continue;
                }
                let n = count_run(&bytes[j..], b'`');
                j += n;
                if width == n {
                    bytes[start..j].fill(b' ');
                    i = j;
                    break;
                }
            }
            if i != j {
                unmatched.insert(width, j);
            }
        } else {
            i += 1;
        }
    }
}

fn skip_space(bytes: &[u8], pos: usize) -> usize {
    pos + bytes[pos..]
        .iter()
        .take_while(|b| b.is_ascii_whitespace())
        .count()
}

fn find_delimiter(bytes: &[u8], mut i: usize, delimiter: u8) -> Option<usize> {
    while let Some(&b) = bytes.get(i) {
        if b == delimiter {
            return Some(i);
        }
        if b == b'\n' && (delimiter == b'>' || bytes.get(i + 1) == Some(&b'\n')) {
            return None;
        }
        if b == b'[' && delimiter == b']' {
            return None;
        }
        i += if b == b'\\' { 2 } else { 1 };
    }
    None
}

// Return the destination range and the first byte following any title.
fn parse_destination(bytes: &[u8], pos: usize) -> Option<(std::ops::Range<usize>, usize)> {
    let mut i = skip_space(bytes, pos);
    let range = if bytes.get(i) == Some(&b'<') {
        let start = i + 1;
        let end = find_delimiter(bytes, start, b'>')?;
        i = end + 1;
        start..end
    } else {
        let start = i;
        let mut depth = 0;
        while let Some(&b) = bytes.get(i) {
            match b {
                b'\\' if bytes.get(i + 1).is_some_and(u8::is_ascii_punctuation) => i += 1,
                b'(' => depth += 1,
                b')' if depth == 0 => break,
                b')' => depth -= 1,
                _ if b.is_ascii_whitespace() => break,
                _ => {}
            }
            i += 1;
        }
        if depth != 0 {
            return None;
        }
        start..i
    };
    let next = skip_space(bytes, i);
    if next > i
        && let Some(&open @ (b'"' | b'\'' | b'(')) = bytes.get(next)
    {
        let close = if open == b'(' { b')' } else { open };
        i = find_delimiter(bytes, next + 1, close)? + 1;
    }
    Some((range, skip_space(bytes, i)))
}

fn normalize_label(label: &str) -> String {
    label
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_uppercase()
        .to_lowercase()
}

fn collect_definitions<'a>(text: &'a str, bytes: &mut [u8]) -> BTreeMap<String, &'a str> {
    let mut definitions = BTreeMap::new();
    let mut offset = 0;
    while offset < bytes.len() {
        let base = offset;
        let mut end = base
            + bytes[base..]
                .iter()
                .position(|&b| b == b'\n')
                .unwrap_or(bytes.len() - base);
        offset = end + 1;
        let start = base + count_run(&bytes[base..end], b' ');
        if bytes.get(start) != Some(&b'[') {
            continue;
        }
        let Some(close) = find_delimiter(&bytes[..end], start + 1, b']') else {
            continue;
        };
        if bytes.get(close + 1) != Some(&b':') || close - start > 3997 {
            continue;
        }
        // A definition may put the destination on the following line.
        if skip_space(&bytes[..end], close + 2) == end && offset < bytes.len() {
            end = offset
                + bytes[offset..]
                    .iter()
                    .position(|&b| b == b'\n')
                    .unwrap_or(bytes.len() - offset);
        }
        let Some((range, after)) = parse_destination(&bytes[..end], close + 2) else {
            continue;
        };
        if after != end || range.is_empty() {
            continue;
        }
        let label = normalize_label(&text[start + 1..close]);
        if !label.is_empty() {
            definitions.entry(label).or_insert(&text[range]);
            bytes[base..end].fill(b' ');
            offset = end + 1;
        }
    }
    definitions
}

pub(super) fn extract_links(text: &str) -> ReadResult<Vec<Reference<'_>>> {
    let mut bytes = text.as_bytes().to_vec();
    mask_nonprose(&mut bytes);
    let definitions = collect_definitions(text, &mut bytes);
    let mut stack = Vec::new();
    let mut occurrences = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => {
                i += 2;
                continue;
            }
            b'[' => {
                if stack.len() >= 1024 {
                    return Err(Issue::Limit);
                }
                let image = i > 0 && bytes[i - 1] == b'!' && (i < 2 || bytes[i - 2] != b'\\');
                stack.push((i, image));
            }
            b'\n' if bytes.get(i + 1) == Some(&b'\n') => stack.clear(),
            b']' if !stack.is_empty() => {
                let Some((start, image)) = stack.pop() else {
                    continue;
                };
                let label = &text[start + 1..i];
                i += 1;
                let raw = if bytes.get(i) == Some(&b'(')
                    && let Some((range, end)) = parse_destination(&bytes, i + 1)
                    && bytes.get(end) == Some(&b')')
                {
                    i = end + 1;
                    &text[range]
                } else {
                    if definitions.is_empty() {
                        continue;
                    }
                    let mut key = label;
                    let mut next = i;
                    if bytes.get(i) == Some(&b'[')
                        && let Some(end) = find_delimiter(&bytes, i + 1, b']')
                    {
                        if end > i + 1 {
                            key = &text[i + 1..end];
                        }
                        next = end + 1;
                    }
                    if key.len() > 3996 {
                        continue;
                    }
                    let Some(&raw) = definitions.get(&normalize_label(key)) else {
                        continue;
                    };
                    i = next;
                    raw
                };
                if raw.len() > MAX_DESTINATION || occurrences.len() >= MAX_LINKS {
                    return Err(Issue::Limit);
                }
                occurrences.push((start - usize::from(image), image, raw));
                if !image {
                    stack.retain(|&(_, is_image)| is_image);
                }
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    occurrences.sort_unstable_by_key(|o| o.0);
    let (mut line, mut column, mut last) = (1, 1, 0);
    Ok(occurrences
        .into_iter()
        .map(|(index, image, raw)| {
            for ch in text[last..index].chars() {
                if ch == '\n' {
                    line += 1;
                    column = 1;
                } else {
                    column += 1;
                }
            }
            last = index;
            Reference {
                line,
                column,
                raw,
                image,
            }
        })
        .collect())
}

fn decode_entity(name: &str) -> Option<char> {
    match name {
        "amp" | "AMP" => Some('&'),
        "quot" | "QUOT" => Some('"'),
        "apos" => Some('\''),
        "lt" | "LT" => Some('<'),
        "gt" | "GT" => Some('>'),
        "colon" => Some(':'),
        "sol" => Some('/'),
        "bsol" => Some('\\'),
        "period" => Some('.'),
        "percnt" => Some('%'),
        _ => {
            let digits = name.strip_prefix('#')?;
            let scalar = if let Some(hex) = digits.strip_prefix(['x', 'X']) {
                u32::from_str_radix(hex, 16).ok()?
            } else {
                digits.parse().ok()?
            };
            char::from_u32(scalar)
        }
    }
}

fn decode_component(input: &str) -> ReadResult<String> {
    let mut bytes = Vec::new();
    let mut iter = input.as_bytes().iter().copied().peekable();
    let mut encoded = false;
    while let Some(b) = iter.next() {
        let byte = match b {
            b'&' => {
                let mut name = String::new();
                for ch in iter.clone().take(12) {
                    if ch == b';' || !ch.is_ascii() {
                        break;
                    }
                    name.push(char::from(ch));
                }
                if let Some(ch) = decode_entity(&name)
                    && iter.clone().nth(name.len()) == Some(b';')
                {
                    iter.nth(name.len());
                    if matches!(ch, '/' | '\\' | '\0') {
                        return Err(Issue::Unsafe);
                    }
                    encoded = true;
                    let mut buf = [0; 4];
                    bytes.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                    continue;
                }
                b'&'
            }
            b'%' => {
                let mut digit = || {
                    iter.next()
                        .and_then(|c| char::from(c).to_digit(16))
                        .ok_or(Issue::Unsafe)
                };
                encoded = true;
                (digit()? * 16 + digit()?) as u8
            }
            b'\\' if iter.peek().is_some_and(u8::is_ascii_punctuation) => {
                iter.next().ok_or(Issue::Unsafe)?
            }
            _ => b,
        };
        if matches!(byte, b'/' | b'\\' | 0) {
            return Err(Issue::Unsafe);
        }
        bytes.push(byte);
    }
    let value = String::from_utf8(bytes).map_err(|_| Issue::Unsafe)?;
    if encoded && value == ".." {
        return Err(Issue::Unsafe);
    }
    Ok(value)
}

pub(super) fn resolve_target(document: &str, raw: &str) -> ReadResult<Option<String>> {
    let lower = raw.to_ascii_lowercase();
    if ["http://", "https://", "mailto:", "ftp://"]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
    {
        return Ok(None);
    }
    let mut end = raw.len();
    let mut escaped = false;
    for (i, ch) in raw.char_indices() {
        if !escaped && (ch == '?' || ch == '#' && !raw[..i].ends_with('&')) {
            end = i;
            break;
        }
        escaped = !escaped && ch == '\\';
    }
    let local = &raw[..end];
    if local.is_empty() {
        return Ok(None);
    }
    let mut stack: Vec<String> = document.split('/').map(String::from).collect();
    stack.pop();
    for part in local.split('/') {
        let decoded = decode_component(part)?;
        match decoded.as_str() {
            "" => return Err(Issue::Unsafe),
            "." => continue,
            ".." => {
                stack.pop().ok_or(Issue::Unsafe)?;
            }
            _ => {
                validate_path(&decoded)?;
                stack.push(decoded);
                if stack.len() > 128 {
                    return Err(Issue::Limit);
                }
            }
        }
    }
    let path = stack.join("/");
    validate_path(&path)?;
    Ok(Some(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_escaped_and_nested_destinations_once() -> ReadResult<()> {
        let text = concat!(
            "`[skip](bad)` [![preview](image.png)](a(b).md 'title')\n",
            r"\[skip](bad) [proof](a\(b\).md) [data](<file name.md>)",
            "\n[ref][WITH space] [with SPACE][] [with space]\n\n",
            "[with space]:\n  <a(b).md> \"Proof\"\n",
            "[with space]: different.md\n"
        );
        let links = extract_links(text)?;
        let actual: Vec<_> = links.iter().map(|r| r.raw).collect();
        assert_eq!(
            actual,
            [
                "a(b).md",
                "image.png",
                r"a\(b\).md",
                "file name.md",
                "a(b).md",
                "a(b).md",
                "a(b).md"
            ]
        );
        assert_eq!(
            resolve_target("index.md", r"a\(b\).md"),
            Ok(Some("a(b).md".into()))
        );
        assert_eq!(
            resolve_target("index.md", "%252e%252e/name"),
            Ok(Some("%2e%2e/name".into()))
        );
        assert_eq!(
            resolve_target("a/index.md", "%2e./name"),
            Err(Issue::Unsafe)
        );
        assert_eq!(
            resolve_target("a/index.md", "javascript%3Afoo"),
            Err(Issue::Unsafe)
        );
        assert_eq!(
            resolve_target("index.md", "paper&amp;data.md"),
            Ok(Some("paper&data.md".into()))
        );
        Ok(())
    }

    #[test]
    fn nested_list_links_keep_their_source_positions() -> ReadResult<()> {
        let text = concat!(
            "- Outer\n",
            "    + [proof](ok.md)\n",
            "      * [missing](lost.md)\n",
            "        Follow [proof](ok.md)\n\n",
            "        [missing][ref]\n\n",
            "        [ref]: lost.md\n\n",
            "1. Ordered\n",
            "    1) [missing](lost.md)\n",
            "        1. [proof](ok.md)\n",
            "           [missing](lost.md)\n\n",
            "    [proof](ok.md)\n",
        );
        let links = extract_links(text)?;
        let actual: Vec<_> = links.iter().map(|r| (r.raw, r.line, r.column)).collect();
        assert_eq!(
            actual,
            [
                ("ok.md", 2, 7),
                ("lost.md", 3, 9),
                ("ok.md", 4, 16),
                ("lost.md", 6, 9),
                ("lost.md", 11, 8),
                ("ok.md", 12, 12),
                ("lost.md", 13, 12),
                ("ok.md", 15, 5),
            ]
        );
        Ok(())
    }

    #[test]
    fn code_indentation_is_relative_to_the_current_list_item() -> ReadResult<()> {
        let text = concat!(
            "    - [skip](code)\n\n",
            "- Item\n",
            "      [continuation](ok)\n\n",
            "      [skip](code)\n\n",
            "    [paragraph](ok)\n",
            "    - ~~~\n",
            "      [skip](code)\n",
            "      ~~~\n\n",
            "Outside\n\n",
            "    [skip](code)\n",
            "        [skip](code)\n",
        );
        let links = extract_links(text)?;
        let actual: Vec<_> = links.iter().map(|r| (r.raw, r.line, r.column)).collect();
        assert_eq!(actual, [("ok", 4, 7), ("ok", 8, 5)]);
        Ok(())
    }

    #[test]
    fn comments_do_not_start_fences_and_code_does_not_start_comments() {
        let text = "<!--\n~~~\n-->\n[a](ok)\n\n```\n<!--\n```\n[b](ok)";
        let actual =
            extract_links(text).map(|links| links.iter().map(|r| r.line).collect::<Vec<_>>());
        assert_eq!(actual, Ok(vec![4, 9]));
    }
}
