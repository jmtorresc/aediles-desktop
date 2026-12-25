//! Markdown de descripciones y comentarios a marcado de Pango para un `GtkLabel`.
//!
//! No se interpreta HTML (se muestra como texto), salvo `<u>…</u>` exacto, porque Markdown no tiene
//! subrayado; todo el texto se escapa y solo se crean enlaces `http`, `https` y `mailto` (docs/seguridad.md). Las imágenes se muestran como
//! enlace con su texto alternativo: la aplicación nunca descarga contenido de una dirección
//! externa. Solo las imágenes adjuntas a la propia tarjeta (`![texto](attachment:ID)`) se pueden
//! mostrar como imagen: `segments` las separa del texto (docs/personalizacion.md#imágenes-en-el-texto).

use std::collections::HashSet;

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

/// Escapa texto para el marcado de Pango.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            // Caracteres de control (salvo saltos y tabuladores) no son XML válido
            c if c.is_control() && c != '\n' && c != '\t' => {}
            c => out.push(c),
        }
    }
    out
}

/// Enlace seguro o `None` si el esquema no está permitido.
pub fn safe_link(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url.trim()).ok()?;
    matches!(parsed.scheme(), "http" | "https" | "mailto").then(|| parsed.to_string())
}

#[derive(Default)]
struct Writer {
    out: String,
    lists: Vec<Option<u64>>,
    /// Enlaces abiertos: si el destino no es seguro, no se abrió etiqueta `<a>`.
    links: Vec<bool>,
    in_code_block: bool,
}

impl Writer {
    fn block_break(&mut self) {
        if !self.out.is_empty() && !self.out.ends_with("\n\n") {
            if self.out.ends_with('\n') {
                self.out.push('\n');
            } else {
                self.out.push_str("\n\n");
            }
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => {
                if self.lists.is_empty() {
                    self.block_break();
                }
            }
            Tag::Heading { level, .. } => {
                self.block_break();
                let size = match level {
                    HeadingLevel::H1 => "x-large",
                    HeadingLevel::H2 => "large",
                    _ => "medium",
                };
                self.out.push_str(&format!("<span weight=\"bold\" size=\"{size}\">"));
            }
            Tag::BlockQuote(_) => {
                self.block_break();
                self.out.push_str("<i>");
            }
            Tag::CodeBlock(kind) => {
                self.block_break();
                self.in_code_block = true;
                let _ = matches!(kind, CodeBlockKind::Fenced(_));
                self.out.push_str("<tt>");
            }
            Tag::List(start) => {
                if self.lists.is_empty() {
                    self.block_break();
                }
                self.lists.push(start);
            }
            Tag::Item => {
                if !self.out.is_empty() && !self.out.ends_with('\n') {
                    self.out.push('\n');
                }
                let depth = self.lists.len().saturating_sub(1);
                self.out.push_str(&"    ".repeat(depth));
                match self.lists.last_mut() {
                    Some(Some(n)) => {
                        self.out.push_str(&format!("{n}. "));
                        *n += 1;
                    }
                    _ => self.out.push_str("• "),
                }
            }
            Tag::Emphasis => self.out.push_str("<i>"),
            Tag::Strong => self.out.push_str("<b>"),
            Tag::Strikethrough => self.out.push_str("<s>"),
            Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => match safe_link(&dest_url) {
                Some(href) => {
                    self.out.push_str(&format!("<a href=\"{}\">", escape(&href)));
                    self.links.push(true);
                }
                None => self.links.push(false),
            },
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Heading(_) => self.out.push_str("</span>\n\n"),
            TagEnd::Paragraph => {
                if self.lists.is_empty() {
                    self.out.push_str("\n\n");
                }
            }
            TagEnd::BlockQuote(_) => {
                while self.out.ends_with('\n') {
                    self.out.pop();
                }
                self.out.push_str("</i>\n\n");
            }
            TagEnd::CodeBlock => {
                while self.out.ends_with('\n') {
                    self.out.pop();
                }
                self.in_code_block = false;
                self.out.push_str("</tt>\n\n");
            }
            TagEnd::List(_) => {
                self.lists.pop();
                if self.lists.is_empty() {
                    self.out.push_str("\n\n");
                }
            }
            TagEnd::Emphasis => self.out.push_str("</i>"),
            TagEnd::Strong => self.out.push_str("</b>"),
            TagEnd::Strikethrough => self.out.push_str("</s>"),
            TagEnd::Link | TagEnd::Image if self.links.pop() == Some(true) => self.out.push_str("</a>"),
            _ => {}
        }
    }
}

/// Esquema de los enlaces a tarjetas por su número (`aediles-card:42`): los abre la aplicación.
pub const CARD_LINK: &str = "aediles-card:";

/// Número de un enlace `aediles-card:42`, si lo es.
pub fn card_link_number(uri: &str) -> Option<i64> {
    uri.strip_prefix(CARD_LINK)?.parse().ok().filter(|n| *n > 0)
}

/// Texto escapado con cada `#42` (entre separadores) como enlace a la tarjeta.
fn link_numbers(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut plain = String::new();
    let mut i = 0;
    while i < chars.len() {
        let starts = chars[i] == '#' && (i == 0 || !chars[i - 1].is_alphanumeric());
        if starts {
            let digits = chars[i + 1..].iter().take_while(|c| c.is_ascii_digit()).count();
            let after = chars.get(i + 1 + digits);
            if (1..=9).contains(&digits) && !after.is_some_and(|c| c.is_alphanumeric() || *c == '_') {
                let number: String = chars[i + 1..i + 1 + digits].iter().collect();
                out.push_str(&escape(&plain));
                plain.clear();
                out.push_str(&format!("<a href=\"{CARD_LINK}{number}\">#{number}</a>"));
                i += 1 + digits;
                continue;
            }
        }
        plain.push(chars[i]);
        i += 1;
    }
    out.push_str(&escape(&plain));
    out
}

/// Esquema de las imágenes adjuntas a la propia tarjeta: `![texto](attachment:ID)`.
pub const ATTACHMENT_IMAGE: &str = "attachment:";

/// Id del adjunto de `attachment:ID` (solo un UUID; cualquier otra cosa no es una referencia).
pub fn attachment_image_id(url: &str) -> Option<&str> {
    let id = url.trim().strip_prefix(ATTACHMENT_IMAGE)?;
    uuid::Uuid::parse_str(id).ok().map(|_| id)
}

/// Referencia Markdown a una imagen adjunta, para insertarla en el texto.
pub fn image_reference(alt: &str, attachment_id: &str) -> String {
    let alt: String = alt.chars().filter(|c| !matches!(c, '[' | ']' | '\n' | '\r')).collect();
    format!("![{}]({ATTACHMENT_IMAGE}{attachment_id})", alt.trim())
}

/// Trozo de un texto con imágenes adjuntas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    /// Markdown que se pinta con `to_pango`.
    Text(String),
    /// Una imagen adjunta, con su texto alternativo.
    Image { alt: String, attachment_id: String },
}

/// Separa las imágenes adjuntas (`![texto](attachment:ID)`) del resto del texto, en orden. Las
/// que están dentro de un bloque de código no son imágenes, y las demás referencias se quedan en
/// el texto (se muestran como texto).
pub fn segments(source: &str) -> Vec<Segment> {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    let mut out = Vec::new();
    let mut last = 0;
    let mut current: Option<(std::ops::Range<usize>, String)> = None;
    let mut alt = String::new();
    for (event, range) in Parser::new_ext(source, options).into_offset_iter() {
        match event {
            Event::Start(Tag::Image { dest_url, .. }) if current.is_none() => {
                if let Some(id) = attachment_image_id(&dest_url) {
                    current = Some((range, id.to_owned()));
                    alt.clear();
                }
            }
            Event::Text(text) if current.is_some() => alt.push_str(&text),
            Event::End(TagEnd::Image) => {
                if let Some((range, id)) = current.take() {
                    if range.start > last && !source[last..range.start].trim().is_empty() {
                        out.push(Segment::Text(source[last..range.start].to_owned()));
                    }
                    out.push(Segment::Image { alt: alt.trim().to_owned(), attachment_id: id });
                    last = range.end;
                }
            }
            _ => {}
        }
    }
    if last < source.len() && !source[last..].trim().is_empty() {
        out.push(Segment::Text(source[last..].to_owned()));
    }
    out
}

/// Posiciones de los `<u>` y `</u>` que forman pareja dentro del mismo elemento. Los sueltos y los
/// cruzados con otro formato (`**<u>a**</u>`) se quedan como texto: no darían un marcado válido.
fn underline_tags(events: &[Event<'_>]) -> HashSet<usize> {
    let mut found = HashSet::new();
    let mut open: Vec<Option<usize>> = vec![None];
    for (index, event) in events.iter().enumerate() {
        match event {
            Event::Start(_) => open.push(None),
            Event::End(_) => drop(open.pop()),
            Event::InlineHtml(html) if &**html == "<u>" => {
                if let Some(slot @ None) = open.last_mut() {
                    *slot = Some(index);
                }
            }
            Event::InlineHtml(html) if &**html == "</u>" => {
                if let Some(start) = open.last_mut().and_then(Option::take) {
                    found.extend([start, index]);
                }
            }
            _ => {}
        }
    }
    found
}

/// Convierte Markdown en marcado de Pango seguro.
pub fn to_pango(source: &str) -> String {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    let mut w = Writer::default();
    let events: Vec<Event<'_>> = Parser::new_ext(source, options).collect();
    let underlines = underline_tags(&events);
    for (index, event) in events.into_iter().enumerate() {
        match event {
            Event::InlineHtml(html) if underlines.contains(&index) => w.out.push_str(&html),
            Event::Start(tag) => w.start(tag),
            Event::End(tag) => w.end(tag),
            // Fuera del código y de otros enlaces, `#42` enlaza la tarjeta 42 del tablero
            Event::Text(text) if !w.in_code_block && w.links.is_empty() => w.out.push_str(&link_numbers(&text)),
            Event::Text(text) => w.out.push_str(&escape(&text)),
            Event::Code(code) => w.out.push_str(&format!("<tt>{}</tt>", escape(&code))),
            // Sin HTML: se muestra tal cual, escapado
            Event::Html(html) | Event::InlineHtml(html) => w.out.push_str(&escape(&html)),
            Event::SoftBreak => w.out.push(if w.in_code_block { '\n' } else { ' ' }),
            Event::HardBreak => w.out.push('\n'),
            Event::Rule => {
                w.block_break();
                w.out.push_str("―――\n\n");
            }
            Event::TaskListMarker(done) => w.out.push_str(if done { "☑ " } else { "☐ " }),
            _ => {}
        }
    }
    w.out.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_basic_markdown() {
        assert_eq!(to_pango("Hola **mundo** y *más*"), "Hola <b>mundo</b> y <i>más</i>");
        assert_eq!(to_pango("# Título\n\nTexto"), "<span weight=\"bold\" size=\"x-large\">Título</span>\n\nTexto");
        assert_eq!(to_pango("- uno\n- dos"), "• uno\n• dos");
        assert_eq!(to_pango("1. uno\n2. dos"), "1. uno\n2. dos");
        assert_eq!(to_pango("`x < y`"), "<tt>x &lt; y</tt>");
    }

    #[test]
    fn escapes_html_and_keeps_only_safe_links() {
        assert_eq!(to_pango("<b>hola</b>"), "&lt;b&gt;hola&lt;/b&gt;");
        assert_eq!(to_pango("<script>alert(1)</script>"), "&lt;script&gt;alert(1)&lt;/script&gt;");
        assert_eq!(
            to_pango("[web](https://example.org/a?b=1&c=2)"),
            "<a href=\"https://example.org/a?b=1&amp;c=2\">web</a>"
        );
        assert_eq!(to_pango("[x](javascript:alert(1))"), "x");
        assert_eq!(to_pango("[x](file:///etc/passwd)"), "x");
        assert_eq!(to_pango("![logo](https://example.org/l.png)"), "<a href=\"https://example.org/l.png\">logo</a>");
        assert_eq!(to_pango("[a\"b](https://e.org/\"x)"), "<a href=\"https://e.org/%22x\">a&quot;b</a>");
    }

    #[test]
    fn underlines_only_matching_tags() {
        assert_eq!(to_pango("un <u>texto **así**</u> y"), "un <u>texto <b>así</b></u> y");
        assert_eq!(to_pango("sin cerrar <u>a"), "sin cerrar &lt;u&gt;a");
        assert_eq!(to_pango("**<u>a** b</u>"), "<b>&lt;u&gt;a</b> b&lt;/u&gt;");
        assert_eq!(to_pango("<u>a <u>b</u>"), "<u>a &lt;u&gt;b</u>");
        assert_eq!(to_pango("`<u>a</u>`"), "<tt>&lt;u&gt;a&lt;/u&gt;</tt>");
        // Con atributos no es la etiqueta admitida
        assert_eq!(to_pango("x <u onclick=\"a\">b</u>"), "x &lt;u onclick=&quot;a&quot;&gt;b&lt;/u&gt;");
    }

    #[test]
    fn links_card_numbers() {
        assert_eq!(to_pango("Mira #42."), "Mira <a href=\"aediles-card:42\">#42</a>.");
        assert_eq!(to_pango("#7 y #8"), "<a href=\"aediles-card:7\">#7</a> y <a href=\"aediles-card:8\">#8</a>");
        // No en medio de una palabra, ni en el código, ni dentro de otro enlace, ni sin número
        assert_eq!(to_pango("abc#42 #x #42b"), "abc#42 #x #42b");
        assert_eq!(to_pango("`#42`"), "<tt>#42</tt>");
        assert_eq!(to_pango("[ver #42](https://e.org)"), "<a href=\"https://e.org/\">ver #42</a>");
        assert_eq!(card_link_number("aediles-card:42"), Some(42));
        assert_eq!(card_link_number("https://e.org"), None);
    }

    #[test]
    fn renders_task_lists_and_code_blocks() {
        assert_eq!(to_pango("- [x] hecho\n- [ ] pendiente"), "• ☑ hecho\n• ☐ pendiente");
        assert_eq!(to_pango("```\nlet a = 1;\nlet b = 2;\n```"), "<tt>let a = 1;\nlet b = 2;</tt>");
    }

    #[test]
    fn separates_attachment_images_from_text() {
        let id = "01a28421-bee9-71b2-a0b4-78de39845d48";
        let text = format!("Antes\n\n![Captura]({ATTACHMENT_IMAGE}{id})\n\nDespués ![x](https://example.org/a.png)");
        assert_eq!(
            segments(&text),
            vec![
                Segment::Text("Antes\n\n".into()),
                Segment::Image { alt: "Captura".into(), attachment_id: id.into() },
                Segment::Text("\n\nDespués ![x](https://example.org/a.png)".into()),
            ]
        );
        // Una dirección externa o un id que no es UUID se quedan como texto; en código, también
        assert_eq!(segments("![a](attachment:../../etc)"), vec![Segment::Text("![a](attachment:../../etc)".into())]);
        let code = format!("`![a]({ATTACHMENT_IMAGE}{id})`");
        assert_eq!(segments(&code), vec![Segment::Text(code.clone())]);
        assert_eq!(image_reference("Foto [1]", id), format!("![Foto 1]({ATTACHMENT_IMAGE}{id})"));
        // Sin imagen adjunta, el texto alternativo
        assert_eq!(to_pango(&format!("![Foto]({ATTACHMENT_IMAGE}{id})")), "Foto");
    }
}
