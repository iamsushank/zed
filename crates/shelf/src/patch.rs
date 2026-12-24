//! The few parts of Git's patch format that have to be understood here. Patches are written and
//! applied by Git itself.

const SECTION_START: &[u8] = b"diff --git ";

/// Splits a patch in the format of `git diff` before each file header. Text before the first one
/// is dropped.
pub(crate) fn sections(patch: &[u8]) -> Vec<&[u8]> {
    // The lines of a hunk start with a space, a sign or a backslash and the lines of a binary
    // patch contain no spaces, so this can only be a header.
    let mut starts = Vec::new();
    let mut line_start = 0;
    while line_start < patch.len() {
        let rest = &patch[line_start..];
        if rest.starts_with(SECTION_START) {
            starts.push(line_start);
        }
        match rest.iter().position(|byte| *byte == b'\n') {
            Some(length) => line_start += length + 1,
            None => break,
        }
    }
    starts
        .iter()
        .enumerate()
        .map(|(index, start)| {
            let end = starts.get(index + 1).copied().unwrap_or(patch.len());
            &patch[*start..end]
        })
        .collect()
}

/// The sections of a patch that change one of the paths.
pub(crate) fn sections_of<'a>(patch: &[u8], paths: impl Iterator<Item = &'a str>) -> Vec<u8> {
    let headers: collections::HashSet<Vec<u8>> = paths.map(|path| header(path)).collect();
    sections(patch)
        .into_iter()
        .filter(|section| headers.contains(first_line(section)))
        .flatten()
        .copied()
        .collect()
}

fn first_line(section: &[u8]) -> &[u8] {
    section
        .split(|byte| *byte == b'\n')
        .next()
        .unwrap_or_default()
}

fn header(path: &str) -> Vec<u8> {
    let mut header = SECTION_START.to_vec();
    header.extend(quoted(&format!("a/{path}")));
    header.push(b' ');
    header.extend(quoted(&format!("b/{path}")));
    header
}

/// How Git writes a path with `core.quotePath`.
pub(crate) fn quoted(path: &str) -> Vec<u8> {
    let is_plain = |byte: u8| (0x20..0x7f).contains(&byte) && byte != b'"' && byte != b'\\';
    if path.bytes().all(is_plain) {
        return path.as_bytes().to_vec();
    }
    let mut result = vec![b'"'];
    for byte in path.bytes() {
        match byte {
            b'"' => result.extend(b"\\\""),
            b'\\' => result.extend(b"\\\\"),
            0x07 => result.extend(b"\\a"),
            0x08 => result.extend(b"\\b"),
            b'\t' => result.extend(b"\\t"),
            b'\n' => result.extend(b"\\n"),
            0x0b => result.extend(b"\\v"),
            0x0c => result.extend(b"\\f"),
            b'\r' => result.extend(b"\\r"),
            byte if is_plain(byte) => result.push(byte),
            byte => result.extend(format!("\\{byte:03o}").bytes()),
        }
    }
    result.push(b'"');
    result
}

/// Reads a path that Git may have quoted, and returns what follows it.
fn unquoted(text: &[u8]) -> Option<(Vec<u8>, &[u8])> {
    let mut rest = text.strip_prefix(b"\"")?;
    let mut path = Vec::new();
    loop {
        let (byte, after) = rest.split_first()?;
        rest = after;
        match byte {
            b'"' => return Some((path, rest)),
            b'\\' => {
                let (escape, after) = rest.split_first()?;
                rest = after;
                path.push(match escape {
                    b'a' => 0x07,
                    b'b' => 0x08,
                    b't' => b'\t',
                    b'n' => b'\n',
                    b'v' => 0x0b,
                    b'f' => 0x0c,
                    b'r' => b'\r',
                    b'"' | b'\\' => *escape,
                    b'0'..=b'3' => {
                        let digits = rest.get(..2)?;
                        rest = rest.get(2..)?;
                        let digits = std::str::from_utf8(digits).ok()?;
                        (escape - b'0') * 64 + u8::from_str_radix(digits, 8).ok()?
                    }
                    _ => return None,
                });
            }
            byte => path.push(*byte),
        }
    }
}

/// The state that a section of a foreign patch applies to.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct PatchBase {
    pub path: String,
    /// Possibly abbreviated. All zeros for a new file.
    pub object: String,
    pub mode: Option<u32>,
}

/// `None` if the section does not name the version it was made from.
pub(crate) fn base_of(section: &[u8]) -> Option<PatchBase> {
    let mut lines = section
        .split(|byte| *byte == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line));
    let header = lines.next()?.strip_prefix(SECTION_START)?;
    let mut path = path_in_header(header);
    let mut base = PatchBase::default();
    for line in lines {
        if line.starts_with(b"@@") || line.starts_with(b"GIT binary patch") {
            break;
        }
        if let Some(source) = line
            .strip_prefix(b"rename from ")
            .or_else(|| line.strip_prefix(b"copy from "))
        {
            path = Some(match unquoted(source) {
                Some((path, _)) => path,
                None => source.to_vec(),
            });
        } else if let Some(mode) = line
            .strip_prefix(b"old mode ")
            .or_else(|| line.strip_prefix(b"deleted file mode "))
        {
            base.mode = parse_mode(mode);
        } else if let Some(index) = line.strip_prefix(b"index ") {
            let index = std::str::from_utf8(index).ok()?;
            let (objects, mode) = match index.split_once(' ') {
                Some((objects, mode)) => (objects, Some(mode)),
                None => (index, None),
            };
            base.object = objects.split_once("..")?.0.to_string();
            if let Some(mode) = mode {
                base.mode = parse_mode(mode.as_bytes());
            }
        }
    }
    let is_object = base.object.len() >= 4 && base.object.bytes().all(|b| b.is_ascii_hexdigit());
    if !is_object {
        return None;
    }
    base.path = String::from_utf8(path?).ok()?;
    Some(base)
}

fn parse_mode(mode: &[u8]) -> Option<u32> {
    u32::from_str_radix(std::str::from_utf8(mode).ok()?.trim(), 8).ok()
}

/// The path of a header whose both sides are the same, which is all that can be told from it.
fn path_in_header(header: &[u8]) -> Option<Vec<u8>> {
    let without_prefix = |path: &[u8]| {
        let slash = path.iter().position(|byte| *byte == b'/')?;
        Some(path[slash + 1..].to_vec())
    };
    if let Some((left, _)) = unquoted(header) {
        return without_prefix(&left);
    }
    let middle = header.len() / 2;
    if header.get(middle) != Some(&b' ') {
        return None;
    }
    let left = without_prefix(&header[..middle])?;
    let right = without_prefix(&header[middle + 1..])?;
    (left == right).then_some(left)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_quoted_like_git_does() {
        assert_eq!(quoted("a/plain name.txt"), b"a/plain name.txt");
        assert_eq!(quoted("a/é"), b"\"a/\\303\\251\"");
        assert_eq!(quoted("a/q\"\\\t"), b"\"a/q\\\"\\\\\\t\"");
        for path in ["a/é", "a/q\"\\\t\n", "a/\u{1}日本"] {
            assert_eq!(
                unquoted(&quoted(path)),
                Some((path.as_bytes().to_vec(), b"".as_slice()))
            );
        }
        assert_eq!(unquoted(b"\"open"), None);
    }

    #[test]
    fn a_header_inside_a_hunk_starts_no_section() {
        let patch = b"note\ndiff --git a/x b/x\n@@ -1 +1 @@\n-diff --git a/y b/y\n+diff --git a/z b/z\ndiff --git a/w b/w\n";
        let found = sections(patch);
        assert_eq!(found.len(), 2);
        assert!(found[1].starts_with(b"diff --git a/w"));
        assert_eq!(sections_of(patch, ["w"].into_iter()), found[1]);
        assert_eq!(sections_of(patch, ["x"].into_iter()), found[0]);
    }

    #[test]
    fn the_base_of_a_section_is_read_from_its_header() {
        let base = base_of(b"diff --git a/x y b/x y\nindex 1234abc..5678def 100755\n--- a/x y\n");
        assert_eq!(
            base,
            Some(PatchBase {
                path: "x y".into(),
                object: "1234abc".into(),
                mode: Some(0o100755)
            })
        );
        let renamed = base_of(
            b"diff --git a/old b/newer\nsimilarity index 90%\nrename from old\nrename to newer\nindex 1234..5678 100644\n",
        );
        assert_eq!(renamed.map(|base| base.path), Some("old".to_string()));
        let quoted = base_of(b"diff --git \"a/\\303\\251\" \"b/\\303\\251\"\nindex 1234..5678\n");
        assert_eq!(quoted.map(|base| base.path), Some("é".to_string()));
        assert_eq!(base_of(b"diff --git a/x b/x\nold mode 100644\n"), None);
    }
}
