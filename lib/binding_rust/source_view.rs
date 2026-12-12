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
    masked: Option<String>,
    excluded: Option<Vec<Range<usize>>>,
}

impl<'a> SourceView<'a> {
    /// Preserve the written file without choosing a configuration.
    #[must_use]
    pub const fn written(source: &'a str) -> Self {
        Self {
            source,
            masked: None,
            excluded: None,
        }
    }

    /// Mask ordered, disjoint byte ranges. LF advances the parser row and
    /// remains intact. Each other byte becomes one ASCII space. Leave any
    /// language-specific line terminators outside the ranges to preserve them.
    ///
    /// # Errors
    /// Returns the zero-based index of the first empty, overlapping, out-of-order
    /// or invalid UTF-8 range. An empty list is an explicit selection.
    pub fn selected(source: &'a str, excluded: Vec<Range<usize>>) -> Result<Self, usize> {
        let mut view = Self::written(source);
        if !excluded.is_empty() {
            view.masked = Some(Self::mask(source, &excluded)?);
        }
        view.excluded = Some(excluded);
        Ok(view)
    }

    fn mask(source: &str, excluded: &[Range<usize>]) -> Result<String, usize> {
        let mut code = String::with_capacity(source.len());
        for (index, range) in excluded.iter().enumerate() {
            let hidden = source.get(range.clone()).ok_or(index)?;
            if hidden.is_empty() || range.start < code.len() {
                return Err(index);
            }
            code.push_str(&source[code.len()..range.start]);
            code.extend(hidden.bytes().map(|b| if b == b'\n' { '\n' } else { ' ' }));
        }
        code.push_str(&source[code.len()..]);
        Ok(code)
    }

    /// Original source, including all directives and branches.
    #[must_use]
    pub const fn source(&self) -> &'a str {
        self.source
    }

    /// Text seen by the parser.
    #[must_use]
    pub fn code(&self) -> &str {
        self.masked.as_deref().unwrap_or(self.source)
    }

    /// The selected configuration's hidden ranges, or `None` for written source.
    #[must_use]
    pub fn excluded(&self) -> Option<&[Range<usize>]> {
        self.excluded.as_deref()
    }
}

impl AsRef<[u8]> for SourceView<'_> {
    fn as_ref(&self) -> &[u8] {
        self.code().as_bytes()
    }
}
