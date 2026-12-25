//! Textos traducidos que dependen de datos: fechas, avisos, actividad y nombres de colores.

use aediles_core::model::{Activity, Card, Notification};
use gettextrs::{gettext, ngettext, pgettext};
use gtk::glib;

/// Sustituye los marcadores `{nombre}` de un texto traducido.
pub fn fill(template: &str, args: &[(&str, &str)]) -> String {
    let mut out = template.to_owned();
    for (name, value) in args {
        out = out.replace(&format!("{{{name}}}"), value);
    }
    out
}

pub fn parse_time(iso: &str) -> Option<glib::DateTime> {
    glib::DateTime::from_iso8601(iso, None).ok()?.to_local().ok()
}

fn format(time: &glib::DateTime, format: &str) -> String {
    // `%e` y `%l` rellenan con un espacio los números de una cifra («Dec  5»): espacios sencillos
    time.format(format).map(|s| s.split_whitespace().collect::<Vec<_>>().join(" ")).unwrap_or_default()
}

/// Fecha corta («5 dic.», o con el año si no es el actual).
pub fn short_date(time: &glib::DateTime) -> String {
    let now = glib::DateTime::now_local().ok();
    if now.is_some_and(|n| n.year() == time.year()) {
        // Translators: short date without year, see `man strftime`. For example "%e %b".
        format(time, &gettext("%b %e"))
    } else {
        // Translators: short date with year, see `man strftime`. For example "%e %b %Y".
        format(time, &gettext("%b %e, %Y"))
    }
}

/// Hora local («17:30»).
pub fn time_of_day(time: &glib::DateTime) -> String {
    // Translators: time of day, see `man strftime`. For example "%H:%M" or "%l:%M %p".
    format(time, &gettext("%H:%M"))
}

/// Fecha de vencimiento: «5 dic.» o «5 dic., 17:30».
pub fn due_label(iso: &str) -> String {
    let Some(time) = parse_time(iso) else { return String::new() };
    if time.hour() == 0 && time.minute() == 0 {
        short_date(&time)
    } else {
        // Translators: a date followed by a time, for example "Dec 5, 17:30".
        fill(&gettext("{date}, {time}"), &[("date", &short_date(&time)), ("time", &time_of_day(&time))])
    }
}

/// Momento relativo para comentarios y actividad («hace 5 minutos», «ayer», «5 dic.»).
pub fn relative(iso: Option<&str>) -> String {
    let Some(time) = iso.and_then(parse_time) else { return String::new() };
    let Ok(now) = glib::DateTime::now_local() else { return short_date(&time) };
    let seconds = now.difference(&time).as_seconds();
    let minutes = seconds / 60;
    let hours = minutes / 60;
    if seconds < 60 {
        gettext("Just now")
    } else if minutes < 60 {
        let n = u32::try_from(minutes).unwrap_or(u32::MAX);
        fill(&ngettext("{n} minute ago", "{n} minutes ago", n), &[("n", &minutes.to_string())])
    } else if hours < 24 && now.day_of_year() == time.day_of_year() {
        let n = u32::try_from(hours).unwrap_or(u32::MAX);
        fill(&ngettext("{n} hour ago", "{n} hours ago", n), &[("n", &hours.to_string())])
    } else if hours < 48 && now.add_days(-1).is_ok_and(|y| y.day_of_year() == time.day_of_year()) {
        fill(&gettext("Yesterday at {time}"), &[("time", &time_of_day(&time))])
    } else {
        short_date(&time)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DueState {
    Done,
    Overdue,
    Soon,
    Later,
}

/// Estado del vencimiento de una tarjeta (`None` si no tiene fecha).
pub fn due_state(card: &Card) -> Option<DueState> {
    let due = parse_time(card.due_at.as_deref()?)?;
    if card.is_completed() {
        return Some(DueState::Done);
    }
    let now = glib::DateTime::now_local().ok()?;
    let seconds = due.difference(&now).as_seconds();
    Some(if seconds < 0 {
        DueState::Overdue
    } else if seconds < 24 * 3600 {
        DueState::Soon
    } else {
        DueState::Later
    })
}

/// Nombre de un color de etiqueta.
pub fn color_name(color: &str) -> String {
    match color {
        "green" => pgettext("label color", "Green"),
        "yellow" => pgettext("label color", "Yellow"),
        "orange" => pgettext("label color", "Orange"),
        "red" => pgettext("label color", "Red"),
        "purple" => pgettext("label color", "Purple"),
        "blue" => pgettext("label color", "Blue"),
        "sky" => pgettext("label color", "Sky"),
        "lime" => pgettext("label color", "Lime"),
        "pink" => pgettext("label color", "Pink"),
        "gray" => pgettext("label color", "Gray"),
        other => other.to_owned(),
    }
}

/// Nombre de un fondo de tablero.
pub fn background_name(key: &str) -> String {
    match key {
        "blue" => pgettext("board background", "Blue"),
        "teal" => pgettext("board background", "Teal"),
        "green" => pgettext("board background", "Green"),
        "yellow" => pgettext("board background", "Amber"),
        "orange" => pgettext("board background", "Orange"),
        "red" => pgettext("board background", "Red"),
        "purple" => pgettext("board background", "Purple"),
        "slate" => pgettext("board background", "Slate"),
        "gradient-dawn" => pgettext("board background", "Dawn"),
        "gradient-ocean" => pgettext("board background", "Ocean"),
        "gradient-forest" => pgettext("board background", "Forest"),
        "gradient-dusk" => pgettext("board background", "Dusk"),
        "gradient-aurora" => pgettext("board background", "Aurora"),
        "gradient-ember" => pgettext("board background", "Ember"),
        other => other.to_owned(),
    }
}

/// Texto de un aviso.
pub fn notification_text(n: &Notification) -> String {
    if let Some(announcement) = &n.announcement {
        return announcement.title.clone();
    }
    let actor = n.actor.as_ref().map(|a| a.name.as_str()).unwrap_or_default();
    let card = n.card.as_ref().map(|c| c.name.as_str()).unwrap_or_default();
    let board = n.board.as_ref().map(|b| b.name.as_str()).unwrap_or_default();
    let target = n.invitation.as_ref().map(|i| i.target_name.as_str()).unwrap_or_default();
    let args = [("actor", actor), ("card", card), ("board", board), ("target", target)];
    // La API usa puntos (`card.mention`); los textos, guion bajo
    match n.kind.replace('.', "_").as_str() {
        "card_mention" => fill(&gettext("{actor} mentioned you in “{card}”"), &args),
        "card_comment" => fill(&gettext("{actor} commented on “{card}”"), &args),
        "card_assigned" => fill(&gettext("{actor} assigned you “{card}”"), &args),
        "card_due_soon" => fill(&gettext("“{card}” is due soon"), &args),
        "card_reminder" => fill(&gettext("Reminder: “{card}”"), &args),
        "card_reply" => fill(&gettext("{actor} replied to your comment on “{card}”"), &args),
        "board_invited" => fill(&gettext("{actor} invites you to the board “{target}”"), &args),
        "workspace_invited" => fill(&gettext("{actor} invites you to the workspace “{target}”"), &args),
        "board_added" => fill(&gettext("{actor} added you to “{board}”"), &args),
        _ => gettext("New activity"),
    }
}

/// Texto de una entrada de actividad de tarjeta (sin el nombre de quien la hizo).
pub fn activity_text(a: &Activity) -> String {
    let value = |key: &str| a.data.get(key).and_then(|v| v.as_str()).unwrap_or_default().to_owned();
    match a.kind.replace('.', "_").as_str() {
        "card_created" => fill(&gettext("created this card in {list}"), &[("list", &value("list"))]),
        "card_moved" => fill(
            &gettext("moved this card from {from_list} to {to_list}"),
            &[("from_list", &value("from_list")), ("to_list", &value("to_list"))],
        ),
        "card_renamed" => fill(&gettext("renamed it to “{to}”"), &[("to", &value("to"))]),
        "card_completed" => gettext("completed this card"),
        "card_uncompleted" => gettext("marked this card as pending"),
        "card_archived" => gettext("archived this card"),
        "card_restored" => gettext("restored this card"),
        "card_due_set" => gettext("changed the due date"),
        "card_due_removed" => gettext("removed the due date"),
        "card_member_added" => fill(&gettext("added {member}"), &[("member", &value("member"))]),
        "card_member_removed" => fill(&gettext("removed {member}"), &[("member", &value("member"))]),
        "card_attachment_added" => fill(&gettext("attached {name}"), &[("name", &value("name"))]),
        "card_description_conflict" => {
            gettext("edited the description at the same time as someone else; the previous version was kept")
        }
        "card_recurred" => gettext("completed it and it moved to its next date"),
        // Dependencias: el número de la otra tarjeta solo si es del mismo tablero (puede no verse)
        "card_blocker_added" => match a.data.get("blocker_number").and_then(serde_json::Value::as_i64) {
            Some(n) => fill(&gettext("marked it as blocked by #{number}"), &[("number", &n.to_string())]),
            None => gettext("marked it as blocked by another card"),
        },
        "card_blocker_removed" => match a.data.get("blocker_number").and_then(serde_json::Value::as_i64) {
            Some(n) => fill(&gettext("marked it as no longer blocked by #{number}"), &[("number", &n.to_string())]),
            None => gettext("marked it as no longer blocked by another card"),
        },
        "checklist_item_checked" => fill(&gettext("completed “{item}”"), &[("item", &value("item"))]),
        "checklist_item_unchecked" => fill(&gettext("unchecked “{item}”"), &[("item", &value("item"))]),
        _ => gettext("made a change"),
    }
}

/// Tamaño de fichero legible.
pub fn file_size(bytes: i64) -> String {
    glib::format_size(u64::try_from(bytes).unwrap_or(0)).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_placeholders() {
        assert_eq!(fill("{a} y {b}", &[("a", "uno"), ("b", "dos")]), "uno y dos");
    }

    #[test]
    fn single_digit_days_have_no_padding() {
        let time = glib::DateTime::from_local(2026, 12, 5, 9, 0, 0.0).unwrap();
        assert_eq!(format(&time, "%m %e, %l:%M"), "12 5, 9:00");
        assert_eq!(format(&time, "%e/%m"), "5/12");
    }

    /// La API envía los tipos con punto (`card.moved`); sin traducción cargada, gettext
    /// devuelve el texto fuente en inglés.
    #[test]
    fn understands_api_types() {
        let activity: Activity = serde_json::from_value(serde_json::json!({
            "id": "a1", "type": "card.moved", "data": {"from_list": "To do", "to_list": "Done"}
        }))
        .unwrap();
        assert_eq!(activity_text(&activity), "moved this card from To do to Done");

        let notification: Notification = serde_json::from_value(serde_json::json!({
            "id": "n1", "type": "card.mention",
            "actor": {"id": "u1", "name": "Ana"}, "card": {"id": "c1", "title": "Guide"}
        }))
        .unwrap();
        assert_eq!(notification_text(&notification), "Ana mentioned you in “Guide”");

        let invitation: Notification = serde_json::from_value(serde_json::json!({
            "id": "n2", "type": "board.invited", "actor": {"id": "u1", "name": "Ana"},
            "invitation": {"id": "i1", "target_name": "Works", "role": "member", "status": "pending", "expires_at": "2026-12-29T10:00:00Z"}
        }))
        .unwrap();
        assert_eq!(notification_text(&invitation), "Ana invites you to the board “Works”");

        let announcement: Notification = serde_json::from_value(serde_json::json!({
            "id": "n3", "type": "server.announcement", "excerpt": "Maintenance. Tonight.",
            "announcement": {"title": "Maintenance", "message": "Tonight."}
        }))
        .unwrap();
        assert_eq!(notification_text(&announcement), "Maintenance");
        let later: Notification =
            serde_json::from_value(serde_json::json!({"id": "n4", "type": "x.y", "announcement": null})).unwrap();
        assert_eq!(notification_text(&later), "New activity");
    }
}
