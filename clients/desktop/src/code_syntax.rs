use super::code_tiles::Row;
use super::miniature::Run;
use crate::palette::{COMMENT, FOUND, FOUND_CURRENT, INK, KEYWORD, NAME, NUMBER, STRING, rgb};
use crate::viewer::zoom_text::ZoomText;
use gpui::{FontId, HighlightStyle, SharedString};
use std::ops::Range;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Language {
    Plain,
    CLike,
    Rust,
    Script,
    Data,
    Sql,
}

impl Language {
    pub(super) fn of(path: &str) -> Self {
        let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
        match name.rsplit_once('.').map_or(name, |(_, ext)| ext) {
            "rs" => Self::Rust,
            "c" | "h" | "cc" | "cpp" | "hpp" | "cs" | "go" | "java" | "js" | "jsx" | "ts"
            | "tsx" | "mjs" | "swift" | "kt" | "zig" | "css" => Self::CLike,
            "py" | "rb" | "sh" | "bash" | "zsh" | "fish" | "Makefile" | "Dockerfile" => {
                Self::Script
            }
            "json" | "jsonc" | "toml" | "yml" | "yaml" => Self::Data,
            "sql" => Self::Sql,
            _ => Self::Plain,
        }
    }

    // A window can start anywhere in a file. Highlight lexical tokens on each displayed row
    // rather than guessing the nesting or parser state of source the host did not send.
    pub(super) fn tokens(self, text: &str, mut token: impl FnMut(Range<usize>, u32)) {
        if self == Self::Plain {
            return;
        }
        let comment = match self {
            Self::Script | Self::Data => "#",
            Self::Sql => "--",
            _ => "//",
        };
        let mut chars = text.char_indices().peekable();
        while let Some((start, ch)) = chars.next() {
            let rest = &text[start..];
            let color = if rest.starts_with(comment) {
                token(start..text.len(), COMMENT);
                break;
            } else if rest.starts_with("/*") && matches!(self, Self::Rust | Self::CLike | Self::Sql)
            {
                let end = rest[2..]
                    .find("*/")
                    .map_or(text.len(), |end| start + end + 4);
                while chars.next_if(|(at, _)| *at < end).is_some() {}
                COMMENT
            } else if matches!(ch, '"' | '\'' | '`') {
                if self == Self::Rust && ch == '\'' && !is_rust_char(rest) {
                    continue;
                }
                let mut escaped = false;
                for (_, c) in chars.by_ref() {
                    if !escaped && c == ch {
                        break;
                    }
                    escaped = !escaped && c == '\\';
                }
                STRING
            } else if ch.is_ascii_digit() {
                while chars
                    .next_if(|(_, c)| c.is_ascii_alphanumeric() || *c == '_' || *c == '.')
                    .is_some()
                {}
                NUMBER
            } else if ch.is_alphabetic() || ch == '_' {
                while chars
                    .next_if(|(_, c)| c.is_alphanumeric() || *c == '_')
                    .is_some()
                {}
                let end = chars.peek().map_or(text.len(), |(at, _)| *at);
                match &text[start..end] {
                    "as" | "assert" | "async" | "await" | "break" | "case" | "catch" | "class"
                    | "const" | "continue" | "def" | "defer" | "do" | "else" | "elif" | "enum"
                    | "except" | "export" | "extends" | "false" | "final" | "fn" | "for"
                    | "from" | "func" | "function" | "go" | "if" | "impl" | "import" | "in"
                    | "interface" | "let" | "loop" | "match" | "mod" | "mut" | "new" | "nil"
                    | "None" | "null" | "package" | "pass" | "pub" | "raise" | "return"
                    | "select" | "self" | "static" | "struct" | "super" | "switch" | "throw"
                    | "trait" | "true" | "try" | "type" | "unsafe" | "use" | "val" | "var"
                    | "where" | "while" | "with" | "yield" => KEYWORD,
                    "SELECT" | "FROM" | "WHERE" | "INSERT" | "UPDATE" | "VALUES" | "JOIN"
                    | "CREATE" | "UNION" | "ORDER" | "GROUP" | "BY" | "AS" | "ON"
                        if self == Self::Sql =>
                    {
                        KEYWORD
                    }
                    "bool" | "char" | "f32" | "f64" | "i32" | "i64" | "int" | "number" | "str"
                    | "string" | "u8" | "u32" | "usize" | "void" | "String" | "Option"
                    | "Result" => NAME,
                    _ if chars.peek().is_some_and(|(_, ch)| *ch == '(') => NAME,
                    _ => continue,
                }
            } else {
                continue;
            };
            token(start..chars.peek().map_or(text.len(), |(at, _)| *at), color);
        }
    }
}

fn is_rust_char(text: &str) -> bool {
    let mut chars = text[1..].chars();
    matches!((chars.next(), chars.next()), (Some('\\'), Some(_)) | (Some(_), Some('\'')))
}

/// The stretches in `font` of what `row` shows of its line `text`, each in its color.
pub(super) fn runs(text: &str, row: &Row, language: Language, font: FontId) -> Vec<Run> {
    let mut runs: Vec<Run> = Vec::new();
    if row.indent > 0 {
        runs.push((row.indent, font, INK));
    }
    let mut end = 0;
    let mut add = |range: Range<usize>, color| {
        for (at, color) in [(end..range.start, INK), (range.clone(), color)] {
            let at = row.clip(&at);
            if !at.is_empty() {
                runs.push((at.len(), font, color));
            }
        }
        end = range.end;
    };
    language.tokens(text, &mut add);
    add(text.len()..text.len(), INK);
    runs
}

pub(super) fn styled(
    text: &SharedString,
    row: &Row,
    language: Language,
    [selected, found]: [Option<Range<usize>>; 2],
    zoom: f32,
) -> ZoomText {
    let mut spans = Vec::new();
    let mut end = 0;
    let mut add = |range: Range<usize>, color: Option<u32>| {
        for span in [end..range.start, range.clone()] {
            let color = if span.start == range.start {
                color
            } else {
                None
            };
            let mut at = span.start;
            while at < span.end {
                let mut next = span.end;
                let mut bg = None;
                for (range, paint) in [(&found, FOUND), (&selected, FOUND_CURRENT)] {
                    if let Some(range) = range {
                        if at < range.start {
                            next = next.min(range.start);
                        } else if at < range.end {
                            next = next.min(range.end);
                            bg = Some(paint);
                        }
                    }
                }
                let shown = row.clip(&(at..next));
                if !shown.is_empty() && (color.is_some() || bg.is_some()) {
                    spans.push((
                        shown,
                        HighlightStyle {
                            color: color.map(|color| rgb(color).into()),
                            background_color: bg.map(|color| rgb(color).into()),
                            ..Default::default()
                        },
                    ));
                }
                at = next;
            }
        }
        end = range.end;
    };
    language.tokens(text, |range, color| add(range, Some(color)));
    add(text.len()..text.len(), None);
    ZoomText::new(row.text(text), zoom).highlights(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_and_numbers_do_not_style_words_inside_a_string() {
        let mut terms = Vec::new();
        let code = "let s = \"https://example/9\"; // let";
        Language::Rust.tokens(code, |span, _| terms.push(&code[span]));
        assert_eq!(terms, ["let", "\"https://example/9\"", "// let"]);
        terms.clear();
        let code = "fn get<'a>(s: &'a str) -> char { 'λ' }";
        Language::Rust.tokens(code, |span, _| terms.push(&code[span]));
        assert_eq!(terms, ["fn", "str", "char", "'λ'"]);
    }
}
