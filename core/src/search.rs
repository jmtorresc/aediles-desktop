//! Búsqueda con filtros sobre la réplica (docs/busqueda.md), también sin conexión: el mismo
//! análisis que `Api/app/Domain/SearchQuery.php` (claves en español o en inglés, valores entre
//! comillas, `#42`) para que una búsqueda guardada encuentre lo mismo en todas partes. Sin índice
//! de texto completo, el texto se busca como subcadena sin tildes en el título y la descripción.

use jiff::tz::TimeZone;
use jiff::{Span, Timestamp, ToSpan, ZonedDateTime as Zoned};

use crate::model::{Board, Card, Id};
use crate::replica::Replica;

/// Valores como mucho por clave, y números.
pub const MAX_VALUES: usize = 5;

/// Tarjetas y tableros como mucho, como la API.
pub const CARD_LIMIT: usize = 50;
pub const BOARD_LIMIT: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
    Today,
    Tomorrow,
    Week,
    Month,
    Overdue,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Overdue,
    Completed,
    Open,
    Archived,
    Template,
    Blocked,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchQuery {
    pub words: Vec<String>,
    pub labels: Vec<String>,
    pub members: Vec<String>,
    pub lists: Vec<String>,
    pub boards: Vec<String>,
    pub due: Option<Due>,
    pub states: Vec<State>,
    pub numbers: Vec<i64>,
}

/// Minúsculas y sin tildes, para comparar.
pub fn normalize(text: &str) -> String {
    text.trim()
        .to_lowercase()
        .chars()
        .map(|c| match c {
            'á' | 'à' | 'ä' | 'â' | 'ã' | 'å' => 'a',
            'é' | 'è' | 'ë' | 'ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' | 'õ' => 'o',
            'ú' | 'ù' | 'ü' | 'û' => 'u',
            'ñ' => 'n',
            'ç' => 'c',
            other => other,
        })
        .collect()
}

fn key_type(key: &str) -> Option<&'static str> {
    Some(match key {
        "etiqueta" | "label" => "label",
        "miembro" | "member" => "member",
        "lista" | "list" => "list",
        "tablero" | "board" => "board",
        "vence" | "due" => "due",
        "es" | "is" => "is",
        _ => return None,
    })
}

fn due_value(value: &str) -> Option<Due> {
    Some(match value {
        "hoy" | "today" => Due::Today,
        "manana" | "tomorrow" => Due::Tomorrow,
        "semana" | "week" => Due::Week,
        "mes" | "month" => Due::Month,
        "vencida" | "vencidas" | "overdue" => Due::Overdue,
        "sin" | "ninguna" | "none" => Due::None,
        _ => return None,
    })
}

fn state_value(value: &str) -> Option<State> {
    Some(match value {
        "vencida" | "overdue" => State::Overdue,
        "completada" | "hecha" | "complete" | "completed" | "done" => State::Completed,
        "pendiente" | "abierta" | "open" | "incomplete" => State::Open,
        "archivada" | "archived" => State::Archived,
        "plantilla" | "template" => State::Template,
        "bloqueada" | "blocked" => State::Blocked,
        _ => return None,
    })
}

/// Color de etiqueta por su nombre en español o en inglés.
pub fn color_key(value: &str) -> Option<&'static str> {
    Some(match value {
        "verde" | "green" => "green",
        "amarillo" | "yellow" => "yellow",
        "naranja" | "orange" => "orange",
        "rojo" | "red" => "red",
        "morado" | "purple" => "purple",
        "azul" | "blue" => "blue",
        "celeste" | "sky" => "sky",
        "lima" | "lime" => "lime",
        "rosa" | "pink" => "pink",
        "gris" | "gray" => "gray",
        _ => return None,
    })
}

enum Token {
    Pair(String, String),
    Word(String),
}

/// Trocea como `([^\s:"]+):(?:"([^"]*)"|(\S+))|"([^"]*)"|(\S+)`.
fn tokens(query: &str) -> Vec<Token> {
    let chars: Vec<char> = query.chars().take(200).collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_whitespace() {
            i += 1;
            continue;
        }
        // clave:valor, con la clave sin espacios, dos puntos ni comillas
        let mut k = i;
        while k < chars.len() && !chars[k].is_whitespace() && chars[k] != ':' && chars[k] != '"' {
            k += 1;
        }
        if k > i && k + 1 < chars.len() && chars[k] == ':' && !chars[k + 1].is_whitespace() {
            let key: String = chars[i..k].iter().collect();
            if chars[k + 1] == '"'
                && let Some(end) = chars[k + 2..].iter().position(|&c| c == '"')
            {
                out.push(Token::Pair(key, chars[k + 2..k + 2 + end].iter().collect()));
                i = k + 3 + end;
                continue;
            }
            let mut end = k + 1;
            while end < chars.len() && !chars[end].is_whitespace() {
                end += 1;
            }
            out.push(Token::Pair(key, chars[k + 1..end].iter().collect()));
            i = end;
            continue;
        }
        // "texto entre comillas"
        if chars[i] == '"'
            && let Some(end) = chars[i + 1..].iter().position(|&c| c == '"')
        {
            out.push(Token::Word(chars[i + 1..i + 1 + end].iter().collect()));
            i += end + 2;
            continue;
        }
        let mut end = i;
        while end < chars.len() && !chars[end].is_whitespace() {
            end += 1;
        }
        out.push(Token::Word(chars[i..end].iter().collect()));
        i = end;
    }
    out
}

impl SearchQuery {
    pub fn parse(query: &str) -> SearchQuery {
        let mut q = SearchQuery::default();
        for token in tokens(query) {
            match token {
                Token::Pair(key, value) => {
                    let value = value.trim().to_owned();
                    if !q.filter(&normalize(&key), &value) {
                        q.words.push(format!("{key} {value}"));
                    }
                }
                Token::Word(word) => {
                    if let Some(n) = word
                        .strip_prefix('#')
                        .filter(|n| (1..=9).contains(&n.len()) && n.chars().all(|c| c.is_ascii_digit()))
                    {
                        if q.numbers.len() < MAX_VALUES {
                            q.numbers.push(n.parse().unwrap_or(0));
                        }
                    } else if !word.is_empty() {
                        q.words.push(word);
                    }
                }
            }
        }
        q
    }

    fn filter(&mut self, key: &str, value: &str) -> bool {
        let Some(kind) = key_type(key) else { return false };
        if value.is_empty() {
            return false;
        }
        let normal = normalize(value);
        match kind {
            "due" => match due_value(&normal) {
                Some(due) => {
                    self.due = Some(due);
                    true
                }
                None => false,
            },
            "is" => match state_value(&normal) {
                Some(state) => {
                    if !self.states.contains(&state) {
                        self.states.push(state);
                    }
                    true
                }
                None => false,
            },
            other => {
                let values = match other {
                    "label" => &mut self.labels,
                    "member" => &mut self.members,
                    "list" => &mut self.lists,
                    _ => &mut self.boards,
                };
                if values.len() < MAX_VALUES {
                    values.push(value.chars().take(120).collect());
                }
                true
            }
        }
    }

    /// El texto libre (sin las claves reconocidas).
    pub fn text(&self) -> String {
        self.words.join(" ").trim().to_owned()
    }

    pub fn has_filters(&self) -> bool {
        !self.labels.is_empty()
            || !self.members.is_empty()
            || !self.lists.is_empty()
            || !self.boards.is_empty()
            || self.due.is_some()
            || !self.states.is_empty()
            || !self.numbers.is_empty()
    }

    pub fn is_empty(&self) -> bool {
        self.text().is_empty() && !self.has_filters()
    }

    /// Palabras del texto libre, normalizadas.
    fn terms(&self) -> Vec<String> {
        normalize(&self.text())
            .split(|c: char| !c.is_alphanumeric())
            .filter(|t| !t.is_empty())
            .take(8)
            .map(str::to_owned)
            .collect()
    }
}

/// Resultado de buscar en la réplica.
#[derive(Debug, Default)]
pub struct Found {
    pub boards: Vec<Board>,
    pub cards: Vec<Card>,
}

/// Busca en la réplica con la hora `now` en la zona `tz` (las fechas, como las ve quien busca).
pub fn search(replica: &Replica, query: &str, now: &Zoned) -> Found {
    let q = SearchQuery::parse(query);
    if q.is_empty() {
        return Found::default();
    }
    let terms = q.terms();
    let mut found = Found::default();
    if !terms.is_empty() && !q.has_filters() {
        let mut boards: Vec<Board> = replica
            .boards
            .values()
            .filter(|b| b.closed_at.is_none() && contains_all(&normalize(&b.name), &terms))
            .cloned()
            .collect();
        boards.sort_by_key(|b| b.name.to_lowercase());
        boards.truncate(BOARD_LIMIT);
        found.boards = boards;
    }
    let me = replica.me.as_ref().map(|m| m.id.clone());
    let archived = q.states.contains(&State::Archived);
    let mut cards: Vec<Card> = replica
        .cards
        .values()
        .filter(|c| archived || c.archived_at.is_none())
        .filter(|c| c.mirror_of_id.is_none())
        .filter(|c| {
            terms.is_empty()
                || contains_all(
                    &normalize(&format!("{} {}", c.title, c.description.as_deref().unwrap_or_default())),
                    &terms,
                )
        })
        .filter(|c| matches(replica, &q, c, me.as_deref(), now))
        .cloned()
        .collect();
    if terms.is_empty() {
        // Solo filtros: por vencimiento, las que no tienen al final
        cards.sort_by(|a, b| {
            let (da, db) = (due_of(a), due_of(b));
            da.is_none()
                .cmp(&db.is_none())
                .then(da.cmp(&db))
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
        });
    } else {
        cards.sort_by(|a, b| {
            a.is_completed().cmp(&b.is_completed()).then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
        });
    }
    cards.truncate(CARD_LIMIT);
    found.cards = cards;
    found
}

/// Resultado breve para el proveedor de búsqueda de GNOME Shell: los textos van sin traducir
/// (la bandeja la nombra la aplicación).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuickHit {
    Board { id: Id, name: String, workspace: Option<String> },
    Card { id: Id, title: String, number: Option<i64>, board: Option<String>, list: Option<String> },
}

impl QuickHit {
    /// Identificador del resultado para GNOME Shell: `board:<id>` o `card:<id>`.
    pub fn key(&self) -> String {
        match self {
            QuickHit::Board { id, .. } => format!("board:{id}"),
            QuickHit::Card { id, .. } => format!("card:{id}"),
        }
    }
}

/// Como mucho `limit` resultados para la vista general de GNOME Shell: hasta dos tableros y
/// después tarjetas, con la misma búsqueda que la aplicación (texto y filtros).
pub fn quick(replica: &Replica, query: &str, now: &Zoned, limit: usize) -> Vec<QuickHit> {
    let found = search(replica, query, now);
    let boards = found.boards.into_iter().take(2.min(limit)).map(|b| QuickHit::Board {
        workspace: replica.workspaces.get(&b.workspace_id).map(|w| w.name.clone()),
        id: b.id,
        name: b.name,
    });
    let cards = found.cards.into_iter().map(|c| QuickHit::Card {
        board: c.board_id.as_ref().and_then(|id| replica.boards.get(id)).map(|b| b.name.clone()),
        list: c.list_id.as_ref().and_then(|id| replica.lists.get(id)).map(|l| l.name.clone()),
        id: c.id,
        title: c.title,
        number: c.number,
    });
    boards.chain(cards).take(limit).collect()
}

/// Uno de los resultados de [`quick`], por su identificador (`board:<id>` o `card:<id>`).
pub fn quick_hit(replica: &Replica, key: &str) -> Option<QuickHit> {
    if let Some(id) = key.strip_prefix("board:") {
        let b = replica.boards.get(id)?;
        return Some(QuickHit::Board {
            id: b.id.clone(),
            name: b.name.clone(),
            workspace: replica.workspaces.get(&b.workspace_id).map(|w| w.name.clone()),
        });
    }
    let c = replica.cards.get(key.strip_prefix("card:")?)?;
    Some(QuickHit::Card {
        id: c.id.clone(),
        title: c.title.clone(),
        number: c.number,
        board: c.board_id.as_ref().and_then(|id| replica.boards.get(id)).map(|b| b.name.clone()),
        list: c.list_id.as_ref().and_then(|id| replica.lists.get(id)).map(|l| l.name.clone()),
    })
}

/// Si una tarjeta cumple una consulta ya analizada (texto y filtros), como en `search` pero sin
/// límite ni orden: lo usa la vista de tabla para filtrar (docs/personalizacion.md#vista-de-tabla).
pub fn card_matches(replica: &Replica, query: &SearchQuery, card: &Card, now: &Zoned) -> bool {
    let terms = query.terms();
    let text_ok = terms.is_empty()
        || contains_all(
            &normalize(&format!("{} {}", card.title, card.description.as_deref().unwrap_or_default())),
            &terms,
        );
    let me = replica.me.as_ref().map(|m| m.id.as_str());
    text_ok && matches(replica, query, card, me, now)
}

fn contains_all(text: &str, terms: &[String]) -> bool {
    terms.iter().all(|t| text.contains(t.as_str()))
}

fn due_of(card: &Card) -> Option<Timestamp> {
    card.due_at.as_deref().and_then(|d| d.parse::<Timestamp>().ok())
}

fn starts(text: &str, prefix: &str) -> bool {
    normalize(text).starts_with(&normalize(prefix))
}

fn matches(r: &Replica, q: &SearchQuery, card: &Card, me: Option<&str>, now: &Zoned) -> bool {
    for label in &q.labels {
        let color = color_key(&normalize(label));
        let has =
            card.label_ids.iter().filter_map(|id| r.labels.get(id)).any(|l| {
                l.name.as_deref().is_some_and(|name| starts(name, label)) || color.is_some_and(|c| l.color == c)
            });
        if !has {
            return false;
        }
    }
    for member in &q.members {
        let normal = normalize(member);
        let has = if normal == "yo" || normal == "me" {
            me.is_some_and(|me| card.member_ids.iter().any(|m| m == me))
        } else {
            let name = member.trim_start_matches('@');
            card.member_ids
                .iter()
                .filter_map(|id| r.user_by_id(id))
                .any(|u| starts(&u.username, name) || starts(&u.name, name))
        };
        if !has {
            return false;
        }
    }
    for list in &q.lists {
        if !card.list_id.as_ref().and_then(|l| r.lists.get(l)).is_some_and(|l| starts(&l.name, list)) {
            return false;
        }
    }
    for board in &q.boards {
        if !card.board_id.as_ref().and_then(|b| r.boards.get(b)).is_some_and(|b| starts(&b.name, board)) {
            return false;
        }
    }
    if !q.numbers.is_empty() && !card.number.is_some_and(|n| q.numbers.contains(&n)) {
        return false;
    }
    let due = due_of(card);
    let instant = now.timestamp();
    let overdue = due.is_some_and(|d| d < instant) && !card.is_completed();
    let within = |from: Timestamp, to: Timestamp| due.is_some_and(|d| d >= from && d <= to);
    let day = |offset: i64| -> (Timestamp, Timestamp) {
        let start = now.start_of_day().ok().and_then(|s| s.checked_add(offset.days()).ok());
        let end = start
            .as_ref()
            .and_then(|s| s.checked_add(1.day()).ok())
            .and_then(|e| e.checked_sub(Span::new().nanoseconds(1)).ok());
        match (start, end) {
            (Some(s), Some(e)) => (s.timestamp(), e.timestamp()),
            _ => (instant, instant),
        }
    };
    let ok = match q.due {
        Some(Due::Today) => {
            let (s, e) = day(0);
            within(s, e)
        }
        Some(Due::Tomorrow) => {
            let (s, e) = day(1);
            within(s, e)
        }
        Some(Due::Week) => within(instant, now.checked_add(7.days()).map_or(instant, |z| z.timestamp())),
        Some(Due::Month) => within(instant, now.checked_add(30.days()).map_or(instant, |z| z.timestamp())),
        Some(Due::Overdue) => overdue,
        Some(Due::None) => due.is_none(),
        None => true,
    };
    if !ok {
        return false;
    }
    q.states.iter().all(|state| match state {
        State::Overdue => overdue,
        State::Completed => card.is_completed(),
        State::Open => !card.is_completed(),
        State::Archived => card.archived_at.is_some(),
        State::Template => card.is_template,
        State::Blocked => r.is_blocked(card),
    })
}

/// Posición de `token` como término completo de `text` (entre espacios o en los extremos).
fn find_token(text: &str, token: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(found) = text[from..].find(token) {
        let start = from + found;
        let end = start + token.len();
        let before = text[..start].chars().next_back().is_none_or(char::is_whitespace);
        let after = text[end..].chars().next().is_none_or(char::is_whitespace);
        if before && after {
            return Some(start);
        }
        from = end;
    }
    None
}

/// Si el filtro tiene ya el término (`miembro:yo`, `etiqueta:"Urgente"`…).
pub fn has_token(text: &str, token: &str) -> bool {
    !token.is_empty() && find_token(text, token).is_some()
}

/// Pone o quita un término del filtro (los accesos rápidos del filtro del tablero), sin tocar
/// el resto de lo escrito.
pub fn toggle_token(text: &str, token: &str) -> String {
    if token.is_empty() {
        return text.to_owned();
    }
    match find_token(text, token) {
        Some(start) => {
            let rest = format!("{}{}", &text[..start], &text[start + token.len()..]);
            rest.split_whitespace().collect::<Vec<_>>().join(" ")
        }
        None if text.trim().is_empty() => token.to_owned(),
        None => format!("{} {token}", text.trim_end()),
    }
}

/// Término del filtro para una etiqueta: por su nombre (entre comillas) o, sin nombre, por su color.
pub fn label_token(key: &str, name: Option<&str>, color_word: &str) -> String {
    match name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(name) => format!("{key}:\"{}\"", name.replace('"', "")),
        None => format!("{key}:{color_word}"),
    }
}

/// Tarjetas de `cards` que cumplen el filtro `text` (todas si está vacío).
pub fn filter_cards(replica: &Replica, text: &str, cards: Vec<Card>, now: &Zoned) -> Vec<Card> {
    let query = SearchQuery::parse(text);
    if query.is_empty() {
        return cards;
    }
    cards.into_iter().filter(|c| card_matches(replica, &query, c, now)).collect()
}

/// Hora actual en la zona del sistema (la del equipo, que es la de quien busca).
pub fn now() -> Zoned {
    Zoned::now()
}

/// Hora en una zona dada (pruebas).
pub fn at(timestamp: Timestamp, tz: TimeZone) -> Zoned {
    timestamp.to_zoned_datetime(tz)
}

#[cfg(test)]
mod tests;
