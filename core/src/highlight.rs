//! Formato del Markdown a la vista mientras se escribe (docs/personalizacion.md#editor-de-texto):
//! qué trozos del texto van en negrita, como título, como código… y cuáles son marcas, que se
//! atenúan. El texto no cambia: la caja de edición solo lo pinta. Las posiciones son caracteres.

use std::ops::Range;

use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    /// Nivel del título, de 1 a 3 (los demás se ven como el 3).
    Heading(u8),
    Bold,
    Italic,
    Underline,
    Strikethrough,
    Code,
    Link,
    Quote,
    /// Marcas de Markdown (`**`, `#`, `-`, la dirección de un enlace…).
    Mark,
}

/// Trozo del texto con un estilo. Pueden solaparse: negrita dentro de un título, por ejemplo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub range: Range<usize>,
    pub style: Style,
}

/// Elemento abierto: su trozo y hasta dónde llega lo que tiene dentro (en bytes).
struct Open {
    range: Range<usize>,
    style: Option<Style>,
    content: Option<Range<usize>>,
}

pub fn spans(source: &str) -> Vec<Span> {
    let options = Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut out: Vec<(Range<usize>, Style)> = Vec::new();
    let mut open: Vec<Open> = Vec::new();
    let mut underline: Vec<(usize, Range<usize>)> = Vec::new();
    for (event, range) in Parser::new_ext(source, options).into_offset_iter() {
        if !matches!(event, Event::End(_))
            && let Some(parent) = open.last_mut()
        {
            let content = parent.content.get_or_insert(range.clone());
            content.end = content.end.max(range.end);
        }
        match event {
            Event::Start(tag) => {
                let style = match &tag {
                    Tag::Heading { level, .. } => Some(Style::Heading(match level {
                        HeadingLevel::H1 => 1,
                        HeadingLevel::H2 => 2,
                        _ => 3,
                    })),
                    Tag::Strong => Some(Style::Bold),
                    Tag::Emphasis => Some(Style::Italic),
                    Tag::Strikethrough => Some(Style::Strikethrough),
                    Tag::Link { .. } | Tag::Image { .. } => Some(Style::Link),
                    Tag::BlockQuote(_) => Some(Style::Quote),
                    Tag::CodeBlock(_) => Some(Style::Code),
                    _ => None,
                };
                if matches!(tag, Tag::Item) {
                    // La viñeta o el número, hasta el espacio que los sigue
                    let marker = source[range.clone()].find(char::is_whitespace).unwrap_or(range.len());
                    out.push((range.start..range.start + marker, Style::Mark));
                }
                open.push(Open { range, style, content: None });
            }
            Event::End(end) => {
                let Some(element) = open.pop() else { continue };
                underline.retain(|(depth, _)| *depth <= open.len());
                let Some(style) = element.style else { continue };
                out.push((element.range.clone(), style));
                let marks = !matches!(end, TagEnd::BlockQuote(_) | TagEnd::CodeBlock);
                if let (true, Some(content)) = (marks, element.content) {
                    out.push((element.range.start..content.start, Style::Mark));
                    out.push((content.end..element.range.end, Style::Mark));
                }
            }
            Event::Code(_) => {
                let ticks = source[range.clone()].bytes().take_while(|b| *b == b'`').count();
                out.push((range.clone(), Style::Code));
                out.push((range.start..range.start + ticks, Style::Mark));
                out.push((range.end - ticks..range.end, Style::Mark));
            }
            Event::InlineHtml(html) if &*html == "<u>" => underline.push((open.len(), range)),
            Event::InlineHtml(html) if &*html == "</u>" => {
                if let Some((_, start)) = underline.pop_if(|(depth, _)| *depth == open.len()) {
                    out.push((start.end..range.start, Style::Underline));
                    out.push((start, Style::Mark));
                    out.push((range, Style::Mark));
                }
            }
            Event::TaskListMarker(_) | Event::Rule => out.push((range, Style::Mark)),
            _ => {}
        }
    }
    quote_marks(source, &mut out);
    to_chars(source, out)
}

/// El `>` de cada línea de las citas.
fn quote_marks(source: &str, out: &mut Vec<(Range<usize>, Style)>) {
    let quotes: Vec<Range<usize>> = out.iter().filter(|(_, s)| *s == Style::Quote).map(|(r, _)| r.clone()).collect();
    for quote in quotes {
        let mut at = quote.start;
        for line in source[quote].split_inclusive('\n') {
            let marks = line.bytes().take_while(|b| matches!(b, b'>' | b' ')).count();
            out.push((at..at + marks, Style::Mark));
            at += line.len();
        }
    }
}

/// De bytes (lo que da el analizador) a caracteres (lo que usan las cajas de texto).
fn to_chars(source: &str, spans: Vec<(Range<usize>, Style)>) -> Vec<Span> {
    let starts: Vec<usize> = source.char_indices().map(|(at, _)| at).collect();
    let char_at = |byte: usize| starts.partition_point(|start| *start < byte);
    spans
        .into_iter()
        .filter(|(range, _)| range.start < range.end)
        .map(|(range, style)| Span { range: char_at(range.start)..char_at(range.end), style })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Trozos del texto con ese estilo.
    fn pieces(source: &str, style: Style) -> Vec<String> {
        let chars: Vec<char> = source.chars().collect();
        let mut found: Vec<_> = spans(source).into_iter().filter(|s| s.style == style).collect();
        found.sort_by_key(|s| s.range.start);
        found.into_iter().map(|s| chars[s.range].iter().collect()).collect()
    }

    #[test]
    fn styles_text_and_dims_its_marks() {
        let source = "año **negrita** y *cursiva*, ~~no~~ `x`";
        assert_eq!(pieces(source, Style::Bold), ["**negrita**"]);
        assert_eq!(pieces(source, Style::Italic), ["*cursiva*"]);
        assert_eq!(pieces(source, Style::Strikethrough), ["~~no~~"]);
        assert_eq!(pieces(source, Style::Code), ["`x`"]);
        assert_eq!(pieces(source, Style::Mark), ["**", "**", "*", "*", "~~", "~~", "`", "`"]);
    }

    #[test]
    fn styles_headings_lists_links_and_quotes() {
        assert_eq!(pieces("## Título\n\ntexto", Style::Heading(2)), ["## Título\n"]);
        assert_eq!(pieces("## Título", Style::Mark), ["## "]);
        assert_eq!(pieces("- uno\n- [x] dos", Style::Mark), ["-", "-", "[x]"]);
        assert_eq!(pieces("1. uno\n2. dos", Style::Mark), ["1.", "2."]);
        assert_eq!(pieces("ver [la web](https://e.org)", Style::Link), ["[la web](https://e.org)"]);
        assert_eq!(pieces("ver [la web](https://e.org)", Style::Mark), ["[", "](https://e.org)"]);
        assert_eq!(pieces("> uno\n> dos", Style::Mark), ["> ", "> "]);
    }

    #[test]
    fn underlines_only_a_matching_pair() {
        assert_eq!(pieces("un <u>texto</u> así", Style::Underline), ["texto"]);
        assert_eq!(pieces("un <u>texto así", Style::Underline), [""; 0]);
        assert_eq!(pieces("**a <u>b** c</u>", Style::Underline), [""; 0]);
        assert_eq!(pieces("`<u>x</u>`", Style::Underline), [""; 0]);
    }
}
