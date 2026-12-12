use core::ops::Range;

#[cfg(not(feature = "std"))]
use super::{String, Vec};

/// UTF-8 parser input with the same byte coordinates as its original source.
///
/// Pass a reference to [`crate::Parser::parse`]. Slice the original with a
/// node's byte range to recover its complete spelling, including hidden text.
#[derive(Debug)]
pub struct SourceView<'a> {
    source: &'a str,
    selection: Option<Selection>,
}

#[derive(Debug)]
struct Selection {
    code: String,
    excluded: Vec<Range<usize>>,
}

impl<'a> SourceView<'a> {
    /// Preserve the written file without choosing a configuration.
    #[must_use]
    pub const fn written(source: &'a str) -> Self {
        Self {
            source,
            selection: None,
        }
    }

    /// Mask ordered, disjoint byte ranges with one ASCII space per UTF-8 byte.
    /// LF, CR, NEL, line separator and paragraph separator remain intact.
    ///
    /// # Errors
    /// Returns the zero-based index of the first empty, overlapping, out-of-order
    /// or invalid UTF-8 range. An empty list is an explicit selection.
    pub fn selected(source: &'a str, excluded: Vec<Range<usize>>) -> Result<Self, usize> {
        let mut code = String::with_capacity(source.len());
        for (index, range) in excluded.iter().enumerate() {
            let hidden = source.get(range.clone()).ok_or(index)?;
            if hidden.is_empty() || range.start < code.len() {
                return Err(index);
            }
            code.push_str(&source[code.len()..range.start]);
            for c in hidden.chars() {
                match c {
                    '\n' | '\r' | '\u{85}' | '\u{2028}' | '\u{2029}' => code.push(c),
                    _ => code.extend(core::iter::repeat_n(' ', c.len_utf8())),
                }
            }
        }
        code.push_str(&source[code.len()..]);
        Ok(Self {
            source,
            selection: Some(Selection { code, excluded }),
        })
    }

    /// Original source, including all directives and branches.
    #[must_use]
    pub const fn source(&self) -> &'a str {
        self.source
    }

    /// Text seen by the parser.
    #[must_use]
    pub fn code(&self) -> &str {
        self.selection.as_ref().map_or(self.source, |s| &s.code)
    }

    /// The selected configuration's hidden ranges, or `None` for written source.
    #[must_use]
    pub fn excluded(&self) -> Option<&[Range<usize>]> {
        self.selection.as_ref().map(|s| s.excluded.as_slice())
    }
}

impl AsRef<[u8]> for SourceView<'_> {
    fn as_ref(&self) -> &[u8] {
        self.code().as_bytes()
    }
}
