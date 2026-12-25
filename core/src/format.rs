//! Edición de Markdown con botones, para quien no lo conoce (docs/personalizacion.md#editor-de-texto):
//! pone y quita negritas, títulos, listas, citas, código y enlaces sobre el texto seleccionado.
//!
//! Solo calcula el cambio: quien llama lo aplica a su caja de texto. Las posiciones son caracteres
//! (no bytes), como las de `GtkTextBuffer`. Android hace lo mismo en `core/TextFormat.kt`, con las
//! mismas pruebas.

/// Formato que se pone con un botón; si lo seleccionado ya lo tiene, se quita.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Título de nivel 1 a 6; 0 es texto normal.
    Heading(usize),
    Bold,
    Italic,
    /// Markdown no tiene subrayado: `<u>…</u>`, la única etiqueta que se interpreta.
    Underline,
    Strikethrough,
    Code,
    Link,
    Bullets,
    Numbers,
    Tasks,
    Quote,
}

/// Cambio en el texto: sustituir `start..end` por `text` y dejar seleccionado `selection`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    pub start: usize,
    pub end: usize,
    pub text: String,
    pub selection: (usize, usize),
}

/// Sustitución suelta: en `at`, quitar `remove` caracteres y poner `insert`.
struct Op {
    at: usize,
    remove: usize,
    insert: String,
}

impl Op {
    fn new(at: usize, remove: usize, insert: impl Into<String>) -> Op {
        Op { at, remove, insert: insert.into() }
    }
}

/// Dónde queda una posición en la que se inserta algo: antes o después de lo insertado.
#[derive(Clone, Copy, PartialEq)]
enum Side {
    Before,
    After,
}

/// Aplica `format` a lo seleccionado (o a la palabra o la línea del cursor).
pub fn apply(text: &str, selection: (usize, usize), format: Format) -> Edit {
    let chars: Vec<char> = text.chars().collect();
    let start = selection.0.min(selection.1).min(chars.len());
    let end = selection.0.max(selection.1).min(chars.len());
    match format {
        Format::Bold => inline(&chars, start, end, "**", "**"),
        Format::Italic => inline(&chars, start, end, "*", "*"),
        Format::Underline => inline(&chars, start, end, "<u>", "</u>"),
        Format::Strikethrough => inline(&chars, start, end, "~~", "~~"),
        Format::Code if chars[start..end].contains(&'\n') => code_block(&chars, start, end),
        Format::Code => inline(&chars, start, end, "`", "`"),
        Format::Link => link(&chars, start, end),
        Format::Quote => quote(&chars, start, end),
        Format::Heading(_) | Format::Bullets | Format::Numbers | Format::Tasks => block(&chars, start, end, format),
    }
}

/// Intro al final de un elemento de lista o de una cita: la línea nueva sigue la lista, y en un
/// elemento vacío la termina. `None` si no hay nada que continuar.
pub fn continue_list(text: &str, cursor: usize) -> Option<Edit> {
    let chars: Vec<char> = text.chars().collect();
    let cursor = cursor.min(chars.len());
    let (from, to) = line_at(&chars, cursor);
    let line = Line::parse(&chars[from..to]);
    let content = from + line.base + line.marker_len;
    let quoted = chars[from..from + line.base].contains(&'>');
    if cursor < content || matches!(line.marker, Marker::Heading(_)) || (line.marker == Marker::None && !quoted) {
        return None;
    }
    if chars[content..to].iter().all(|c| c.is_whitespace()) {
        // Con una línea en blanco: sin ella, lo siguiente seguiría siendo del último elemento
        return Some(Edit { start: from, end: to, text: "\n".to_owned(), selection: (from + 1, from + 1) });
    }
    let next = match line.marker {
        Marker::Number(n, delimiter) => Marker::Number(n + 1, delimiter),
        Marker::Task(bullet, _) => Marker::Task(bullet, false),
        other => other,
    };
    let base: String = chars[from..from + line.base].iter().collect();
    let insert = format!("\n{base}{}", next.text());
    let caret = cursor + insert.chars().count();
    Some(Edit { start: cursor, end: cursor, text: insert, selection: (caret, caret) })
}

// ---- Formato dentro de la línea --------------------------------------------------------------

fn inline(chars: &[char], start: usize, end: usize, open: &str, close: &str) -> Edit {
    let collapsed = start == end;
    let (from, to) = if collapsed { word_at(chars, start) } else { (start, end) };
    if from == to {
        // Nada que marcar: las marcas, con el cursor dentro (o fuera, si ya estaban vacías)
        if let Some((outer, _)) = marked(chars, from, to, open, close) {
            return Edit { start: outer.0, end: outer.1, text: String::new(), selection: (outer.0, outer.0) };
        }
        let caret = from + open.chars().count();
        return Edit { start: from, end: to, text: format!("{open}{close}"), selection: (caret, caret) };
    }
    // Las marcas no pasan de una línea a otra: cada línea lleva las suyas, tras su viñeta o título
    let pieces: Vec<(usize, usize)> = lines(chars, from, to)
        .into_iter()
        .filter_map(|(line_start, line_end)| {
            let line = Line::parse(&chars[line_start..line_end]);
            trim(chars, from.max(line_start + line.base + line.marker_len), to.min(line_end))
        })
        .collect();
    let found: Vec<_> = pieces.iter().map(|&(a, b)| marked(chars, a, b, open, close)).collect();
    let mut ops = Vec::new();
    if !pieces.is_empty() && found.iter().all(Option::is_some) {
        for (outer, inner) in found.into_iter().flatten() {
            ops.push(Op::new(outer.0, inner.0 - outer.0, ""));
            ops.push(Op::new(inner.1, outer.1 - inner.1, ""));
        }
    } else {
        for (&(a, b), found) in pieces.iter().zip(&found) {
            if found.is_none() {
                ops.push(Op::new(a, 0, open));
                ops.push(Op::new(b, 0, close));
            }
        }
    }
    if collapsed {
        let side = if start == from { Side::After } else { Side::Before };
        build(chars, ops, (start, side), (start, side))
    } else {
        // Seleccionado lo de dentro, sin los espacios de los lados: otra pulsación lo deshace
        let (a, b) = (pieces.first().map_or(start, |p| p.0), pieces.last().map_or(end, |p| p.1));
        build(chars, ops, (a, Side::After), (b, Side::Before))
    }
}

type Range = (usize, usize);

/// Si `a..b` ya lleva las marcas (dentro del trozo, justo fuera o una de cada): el trozo con ellas
/// y el trozo sin ellas.
fn marked(chars: &[char], a: usize, b: usize, open: &str, close: &str) -> Option<(Range, Range)> {
    let (open, close): (Vec<char>, Vec<char>) = (open.chars().collect(), close.chars().collect());
    if open[0] == '*' {
        // `*` y `**` comparten signo: cuenta cuántos hay seguidos (1 cursiva, 2 negrita, 3 las dos)
        let stars = |c: &&char| **c == '*';
        let leading = chars[a..b].iter().take_while(stars).count();
        let trailing = chars[a..b].iter().rev().take_while(stars).count();
        if leading == b - a && a < b {
            return None;
        }
        let inner = (a + leading, b - trailing);
        let before = leading + chars[..a].iter().rev().take_while(stars).count();
        let after = trailing + chars[b..].iter().take_while(stars).count();
        let count = before.min(after);
        let has = if open.len() == 2 { count >= 2 } else { count == 1 || count >= 3 };
        return has.then(|| ((inner.0 - open.len(), inner.1 + close.len()), inner));
    }
    let piece = &chars[a..b];
    let start = if piece.starts_with(&open) {
        a + open.len()
    } else if chars[..a].ends_with(&open) {
        a
    } else {
        return None;
    };
    let end = if piece.ends_with(&close) {
        b - close.len()
    } else if chars[b..].starts_with(&close) {
        b
    } else {
        return None;
    };
    (start < end || a == b).then(|| ((start - open.len(), end + close.len()), (start, end)))
}

fn link(chars: &[char], start: usize, end: usize) -> Edit {
    let (from, to) = if start == end { word_at(chars, start) } else { trim(chars, start, end).unwrap_or((start, end)) };
    let label: String = chars[from..to].iter().collect();
    if crate::markdown::safe_link(&label).is_some() {
        // Una dirección: queda de destino, y seleccionado el texto para cambiarlo
        let text = format!("[{label}]({label})");
        return Edit { start: from, end: to, text, selection: (from + 1, from + 1 + (to - from)) };
    }
    let label: String = label.chars().map(|c| if c == '\n' { ' ' } else { c }).collect();
    let address = "https://";
    let text = format!("[{label}]({address})");
    let target = from + label.chars().count() + 3;
    let selection = if from == to { (from + 1, from + 1) } else { (target, target + address.len()) };
    Edit { start: from, end: to, text, selection }
}

fn code_block(chars: &[char], start: usize, end: usize) -> Edit {
    let rows = lines(chars, start, end);
    let (from, to) = (rows.first().map_or(start, |r| r.0), rows.last().map_or(end, |r| r.1));
    let is_fence = |(a, b): Range| chars[a..b].starts_with(&['`', '`', '`']);
    let previous = (from > 0).then(|| line_at(chars, from - 1)).filter(|r| is_fence(*r));
    let next = (to < chars.len()).then(|| line_at(chars, to + 1)).filter(|r| is_fence(*r));
    let ops = if let (Some(previous), Some(next)) = (previous, next) {
        vec![Op::new(previous.0, from - previous.0, ""), Op::new(to, next.1 - to, "")]
    } else {
        vec![Op::new(from, 0, "```\n"), Op::new(to, 0, "\n```")]
    };
    build(chars, ops, (from, Side::After), (to, Side::Before))
}

// ---- Formato de líneas enteras ---------------------------------------------------------------

fn block(chars: &[char], start: usize, end: usize, format: Format) -> Edit {
    let rows = targets(chars, start, end);
    let parsed: Vec<Line> = rows.iter().map(|&(a, b)| Line::parse(&chars[a..b])).collect();
    let on = format != Format::Heading(0) && parsed.iter().all(|line| line.marker.is(format));
    // Una lista numerada sigue la de la línea de arriba
    let mut number = match rows.first().filter(|r| r.0 > 0).map(|r| line_at(chars, r.0 - 1)) {
        Some((a, b)) => match Line::parse(&chars[a..b]).marker {
            Marker::Number(n, _) => n + 1,
            _ => 1,
        },
        None => 1,
    };
    let mut ops = Vec::new();
    for (&(row, _), line) in rows.iter().zip(&parsed) {
        let marker = match format {
            _ if on => Marker::None,
            Format::Heading(0) if !matches!(line.marker, Marker::Heading(_)) => continue,
            Format::Heading(level) if level > 0 => Marker::Heading(level.min(6)),
            Format::Bullets => Marker::Bullet('-'),
            Format::Tasks => Marker::Task('-', false),
            Format::Numbers => {
                number += 1;
                Marker::Number(number - 1, '.')
            }
            _ => Marker::None,
        };
        ops.push(Op::new(row + line.base, line.marker_len, marker.text()));
    }
    build(chars, ops, (start, Side::After), (end, Side::After))
}

fn quote(chars: &[char], start: usize, end: usize) -> Edit {
    let rows = lines(chars, start, end);
    let mark = |&(a, b): &Range| {
        let indent = chars[a..b].iter().take_while(|c| **c == ' ').count();
        (chars[a..b].get(indent) == Some(&'>'))
            .then(|| (a + indent, 1 + usize::from(chars[a..b].get(indent + 1) == Some(&' '))))
    };
    let marks: Vec<_> = rows.iter().map(mark).collect();
    let ops = if marks.iter().all(Option::is_some) {
        marks.into_iter().flatten().map(|(at, len)| Op::new(at, len, "")).collect()
    } else {
        rows.iter()
            .zip(&marks)
            .filter(|(_, mark)| mark.is_none())
            .map(|(&(a, b), _)| Op::new(a, 0, if a == b && rows.len() > 1 { ">" } else { "> " }))
            .collect()
    };
    build(chars, ops, (start, Side::After), (end, Side::After))
}

/// Viñeta, número, casilla o título con el que empieza una línea.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Marker {
    None,
    Heading(usize),
    Bullet(char),
    Number(u64, char),
    Task(char, bool),
}

impl Marker {
    fn is(self, format: Format) -> bool {
        match (self, format) {
            (Marker::Heading(a), Format::Heading(b)) => a == b,
            (Marker::Bullet(_), Format::Bullets)
            | (Marker::Number(..), Format::Numbers)
            | (Marker::Task(..), Format::Tasks) => true,
            _ => false,
        }
    }

    fn text(self) -> String {
        match self {
            Marker::None => String::new(),
            Marker::Heading(level) => format!("{} ", "#".repeat(level)),
            Marker::Bullet(bullet) => format!("{bullet} "),
            Marker::Number(n, delimiter) => format!("{n}{delimiter} "),
            Marker::Task(bullet, done) => format!("{bullet} [{}] ", if done { 'x' } else { ' ' }),
        }
    }
}

/// Principio de una línea: sangría y citas (`base`), y su marca con el espacio que la sigue.
struct Line {
    base: usize,
    marker: Marker,
    marker_len: usize,
}

impl Line {
    fn parse(line: &[char]) -> Line {
        let mut base = 0;
        while matches!(line.get(base), Some(' ' | '>')) {
            base += 1;
        }
        let (marker, marker_len) = Line::marker(&line[base..]);
        Line { base, marker, marker_len }
    }

    fn marker(rest: &[char]) -> (Marker, usize) {
        let space = |at: usize| rest.get(at) == Some(&' ');
        let hashes = rest.iter().take_while(|c| **c == '#').count();
        if (1..=6).contains(&hashes) && space(hashes) {
            return (Marker::Heading(hashes), hashes + 1);
        }
        if let Some(bullet @ ('-' | '*' | '+')) = rest.first().copied()
            && space(1)
        {
            if let [_, _, '[', state @ (' ' | 'x' | 'X'), ']', ' ', ..] = rest {
                return (Marker::Task(bullet, *state != ' '), 6);
            }
            return (Marker::Bullet(bullet), 2);
        }
        let digits: String = rest.iter().take_while(|c| c.is_ascii_digit()).collect();
        if let Some(delimiter @ ('.' | ')')) = rest.get(digits.len()).copied()
            && (1..=9).contains(&digits.len())
            && space(digits.len() + 1)
        {
            return (Marker::Number(digits.parse().unwrap_or(1), delimiter), digits.len() + 2);
        }
        (Marker::None, 0)
    }
}

// ---- Utilidades ------------------------------------------------------------------------------

/// Línea (sin su salto) en la que está una posición.
fn line_at(chars: &[char], at: usize) -> Range {
    let from = chars[..at].iter().rposition(|c| *c == '\n').map_or(0, |i| i + 1);
    let to = chars[at..].iter().position(|c| *c == '\n').map_or(chars.len(), |i| at + i);
    (from, to)
}

/// Líneas que toca una selección. Si acaba justo al empezar una línea, esa no cuenta.
fn lines(chars: &[char], start: usize, end: usize) -> Vec<Range> {
    let last = if end > start && chars[end - 1] == '\n' { end - 1 } else { end };
    let mut out = vec![line_at(chars, start)];
    while let Some(&(_, to)) = out.last() {
        if to >= last {
            break;
        }
        out.push(line_at(chars, to + 1));
    }
    out
}

/// Las líneas con texto de la selección; si no hay ninguna, la primera (para empezar una lista).
fn targets(chars: &[char], start: usize, end: usize) -> Vec<Range> {
    let rows = lines(chars, start, end);
    let written: Vec<Range> =
        rows.iter().copied().filter(|&(a, b)| chars[a..b].iter().any(|c| !c.is_whitespace())).collect();
    if written.is_empty() { rows.into_iter().take(1).collect() } else { written }
}

/// La palabra en la que está el cursor (vacía si no toca ninguna).
fn word_at(chars: &[char], at: usize) -> Range {
    let is_word = |c: &&char| c.is_alphanumeric() || **c == '_';
    let before = chars[..at].iter().rev().take_while(is_word).count();
    let after = chars[at..].iter().take_while(is_word).count();
    (at - before, at + after)
}

/// Sin los espacios de los lados; `None` si no queda nada.
fn trim(chars: &[char], start: usize, end: usize) -> Option<Range> {
    let piece = chars.get(start..end)?;
    let first = piece.iter().position(|c| !c.is_whitespace())?;
    let last = piece.iter().rposition(|c| !c.is_whitespace())?;
    Some((start + first, start + last + 1))
}

/// Une las sustituciones (ordenadas y sin solaparse) en un solo cambio y recoloca la selección.
fn build(chars: &[char], ops: Vec<Op>, start: (usize, Side), end: (usize, Side)) -> Edit {
    let place = |(at, side): (usize, Side)| {
        let mut moved = at;
        for op in &ops {
            let inserted = op.insert.chars().count();
            if at >= op.at + op.remove && (at > op.at || side == Side::After) {
                moved = moved + inserted - op.remove;
            } else if at > op.at || (at == op.at && side == Side::After) {
                moved = moved + inserted - (at - op.at);
            }
        }
        moved
    };
    let (new_start, new_end) = (place(start), place(end));
    let selection = (new_start.min(new_end), new_end.max(new_start));
    let (Some(first), Some(last)) = (ops.first(), ops.last()) else {
        return Edit { start: start.0, end: start.0, text: String::new(), selection };
    };
    let (from, to) = (first.at, last.at + last.remove);
    let mut text = String::new();
    let mut at = from;
    for op in &ops {
        text.extend(&chars[at..op.at]);
        text.push_str(&op.insert);
        at = op.at + op.remove;
    }
    Edit { start: from, end: to, text, selection }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lee un texto con la selección entre `[[` y `]]` (o el cursor en `||`).
    fn parse(source: &str) -> (String, (usize, usize)) {
        if let Some((before, after)) = source.split_once("||") {
            let at = before.chars().count();
            return (format!("{before}{after}"), (at, at));
        }
        let (before, rest) = source.split_once("[[").expect("selección");
        let (inside, after) = rest.split_once("]]").expect("selección");
        let start = before.chars().count();
        (format!("{before}{inside}{after}"), (start, start + inside.chars().count()))
    }

    fn show(text: &str, edit: &Edit) -> String {
        let chars: Vec<char> = text.chars().collect();
        let mut out: Vec<char> = chars[..edit.start].to_vec();
        out.extend(edit.text.chars());
        out.extend(&chars[edit.end..]);
        let (a, b) = edit.selection;
        let part = |range: &[char]| range.iter().collect::<String>();
        if a == b {
            format!("{}||{}", part(&out[..a]), part(&out[a..]))
        } else {
            format!("{}[[{}]]{}", part(&out[..a]), part(&out[a..b]), part(&out[b..]))
        }
    }

    fn run(source: &str, format: Format) -> String {
        let (text, selection) = parse(source);
        show(&text, &apply(&text, selection, format))
    }

    fn enter(source: &str) -> Option<String> {
        let (text, (cursor, _)) = parse(source);
        continue_list(&text, cursor).map(|edit| show(&text, &edit))
    }

    #[test]
    fn marks_and_unmarks_the_selection() {
        assert_eq!(run("una [[palabra]] más", Format::Bold), "una **[[palabra]]** más");
        assert_eq!(run("una **[[palabra]]** más", Format::Bold), "una [[palabra]] más");
        assert_eq!(run("una [[**palabra**]] más", Format::Bold), "una [[palabra]] más");
        // Los espacios de los lados se quedan fuera: `**hola **` no es negrita
        assert_eq!(run("[[hola ]]mundo", Format::Bold), "**[[hola]]** mundo");
        assert_eq!(run("[[año]]", Format::Underline), "<u>[[año]]</u>");
        assert_eq!(run("<u>[[año]]</u>", Format::Underline), "[[año]]");
        assert_eq!(run("[[x]]", Format::Strikethrough), "~~[[x]]~~");
        assert_eq!(run("[[x]]", Format::Code), "`[[x]]`");
        assert_eq!(run("[[  ]]", Format::Bold), "[[  ]]");
    }

    #[test]
    fn tells_bold_from_italic() {
        assert_eq!(run("**[[x]]**", Format::Italic), "***[[x]]***");
        assert_eq!(run("***[[x]]***", Format::Italic), "**[[x]]**");
        assert_eq!(run("***[[x]]***", Format::Bold), "*[[x]]*");
        assert_eq!(run("*[[x]]*", Format::Bold), "***[[x]]***");
        assert_eq!(run("*[[x]]*", Format::Italic), "[[x]]");
    }

    #[test]
    fn uses_the_word_under_the_cursor() {
        assert_eq!(run("una pala||bra", Format::Bold), "una **pala||bra**");
        assert_eq!(run("una **pala||bra**", Format::Bold), "una pala||bra");
        assert_eq!(run("fin||", Format::Italic), "*fin||*");
        assert_eq!(run("||fin", Format::Italic), "*||fin*");
        assert_eq!(run("a || b", Format::Bold), "a **||** b");
        assert_eq!(run("a **||** b", Format::Bold), "a || b");
        assert_eq!(run("||", Format::Underline), "<u>||</u>");
    }

    #[test]
    fn marks_each_line_after_its_bullet() {
        assert_eq!(run("[[- uno\n\n- dos]]", Format::Bold), "- **[[uno**\n\n- **dos]]**");
        assert_eq!(run("- **[[uno**\n\n- **dos]]**", Format::Bold), "- [[uno\n\n- dos]]");
        // Si una ya lo está, solo se marcan las demás
        assert_eq!(run("[[**uno**\ndos]]", Format::Bold), "[[**uno**\n**dos]]**");
    }

    #[test]
    fn turns_lines_into_lists_and_back() {
        assert_eq!(run("[[uno\ndos]]", Format::Bullets), "- [[uno\n- dos]]");
        assert_eq!(run("- [[uno\n- dos]]", Format::Bullets), "[[uno\ndos]]");
        assert_eq!(run("- [[uno\n- dos]]", Format::Numbers), "1. [[uno\n2. dos]]");
        assert_eq!(run("1. [[uno\n2. dos]]", Format::Tasks), "- [ ] [[uno\n- [ ] dos]]");
        assert_eq!(run("- [x] hecho||", Format::Bullets), "- hecho||");
        assert_eq!(run("1. uno\ndos||", Format::Numbers), "1. uno\n2. dos||");
        assert_eq!(run("||", Format::Bullets), "- ||");
        assert_eq!(run("a\n||", Format::Tasks), "a\n- [ ] ||");
        // La línea en la que solo acaba la selección no cuenta; las vacías, tampoco
        assert_eq!(run("[[uno\n]]dos", Format::Bullets), "- [[uno\n]]dos");
        assert_eq!(run("[[uno\n\ndos]]", Format::Bullets), "- [[uno\n\n- dos]]");
        // Dentro de una cita o con sangría, tras ellas
        assert_eq!(run("> uno||", Format::Bullets), "> - uno||");
        assert_eq!(run("  uno||", Format::Bullets), "  - uno||");
    }

    #[test]
    fn changes_headings_and_quotes() {
        assert_eq!(run("Título||", Format::Heading(1)), "# Título||");
        assert_eq!(run("# Título||", Format::Heading(2)), "## Título||");
        assert_eq!(run("## Título||", Format::Heading(2)), "Título||");
        assert_eq!(run("### Tít||ulo", Format::Heading(0)), "Tít||ulo");
        assert_eq!(run("- uno||", Format::Heading(0)), "- uno||");
        assert_eq!(run("[[uno\n\ndos]]", Format::Quote), "> [[uno\n>\n> dos]]");
        assert_eq!(run("> [[uno\n>\n> dos]]", Format::Quote), "[[uno\n\ndos]]");
        // `#etiqueta` y `-` sin espacio no son marcas
        assert_eq!(run("#42||", Format::Heading(1)), "# #42||");
    }

    #[test]
    fn makes_links_and_code_blocks() {
        assert_eq!(run("ver [[la web]]", Format::Link), "ver [la web]([[https://]])");
        assert_eq!(
            run("[[https://example.org/a]]", Format::Link),
            "[[[https://example.org/a]]](https://example.org/a)"
        );
        assert_eq!(run("a || b", Format::Link), "a [||](https://) b");
        assert_eq!(run("[[a\nb]]", Format::Code), "```\n[[a\nb]]\n```");
        assert_eq!(run("x\n```\n[[a\nb]]\n```\ny", Format::Code), "x\n[[a\nb]]\ny");
    }

    #[test]
    fn continues_and_ends_lists() {
        assert_eq!(enter("- uno||").as_deref(), Some("- uno\n- ||"));
        assert_eq!(enter("- uno||dos").as_deref(), Some("- uno\n- ||dos"));
        assert_eq!(enter("  9. nueve||").as_deref(), Some("  9. nueve\n  10. ||"));
        assert_eq!(enter("* [x] hecho||").as_deref(), Some("* [x] hecho\n* [ ] ||"));
        assert_eq!(enter("> cita||").as_deref(), Some("> cita\n> ||"));
        assert_eq!(enter("- uno\n- ||").as_deref(), Some("- uno\n\n||"));
        assert_eq!(enter("texto||"), None);
        assert_eq!(enter("# Título||"), None);
        assert_eq!(enter("||- uno"), None);
    }
}
