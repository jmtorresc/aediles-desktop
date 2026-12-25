//! Ayudas del detalle de una tarjeta que no dependen de GTK: posponer el vencimiento,
//! comparar versiones de la descripción y agrupar los comentarios en hilos
//! (docs/personalizacion.md).

use jiff::civil::{Time, Weekday};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan, ZonedDateTime};

use crate::model::Comment;

/// Cuánto se pospone un vencimiento.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Snooze {
    /// Mañana, a la misma hora.
    Tomorrow,
    /// El próximo lunes, a la misma hora.
    Monday,
    /// Un día más (o mañana, si ya venció): «Posponer un día» de los avisos.
    Day,
    /// Una semana más (o dentro de una semana, si ya venció).
    Week,
}

/// Hora de las fechas sin hora propia.
const DEFAULT_TIME: Time = Time::constant(9, 0, 0, 0);

/// El vencimiento pospuesto, en ISO 8601 (UTC). Conserva la hora del vencimiento (o las 9:00 si
/// no tenía). «Un día» y «una semana» cuentan desde el vencimiento si aún no ha pasado y desde
/// hoy si ya venció; «mañana» y «el lunes», siempre desde hoy.
pub fn snoozed(due: Option<&str>, snooze: Snooze, tz: &TimeZone, now: Timestamp) -> Option<String> {
    let today = now.to_zoned_datetime(tz.clone());
    let due: Option<ZonedDateTime> =
        due.and_then(|d| d.parse::<Timestamp>().ok()).map(|t| t.to_zoned_datetime(tz.clone()));
    let time = due.as_ref().map_or(DEFAULT_TIME, ZonedDateTime::time);
    let pending = due.as_ref().filter(|d| d.timestamp() > now).map(ZonedDateTime::date);
    let date = match snooze {
        Snooze::Tomorrow => today.date().checked_add(1.day()).ok()?,
        Snooze::Monday => {
            let mut date = today.date().checked_add(1.day()).ok()?;
            while date.weekday() != Weekday::Monday {
                date = date.checked_add(1.day()).ok()?;
            }
            date
        }
        Snooze::Day => pending.unwrap_or(today.date()).checked_add(1.day()).ok()?,
        Snooze::Week => pending.unwrap_or(today.date()).checked_add(7.days()).ok()?,
    };
    let zoned = date.to_datetime(time).to_zoned_datetime(tz.clone()).ok()?;
    Some(zoned.timestamp().to_string())
}

/// Una línea de la comparación de dos textos.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffLine {
    Same(String),
    /// Está en el texto nuevo y no en el anterior.
    Added(String),
    /// Estaba en el anterior y no está en el nuevo.
    Removed(String),
}

/// Diferencias por líneas entre `old` y `new` (subsecuencia común más larga). Con textos muy
/// largos se compara solo el principio para no bloquear la interfaz.
pub fn line_diff(old: &str, new: &str) -> Vec<DiffLine> {
    const MAX_LINES: usize = 2000;
    let a: Vec<&str> = old.lines().take(MAX_LINES).collect();
    let b: Vec<&str> = new.lines().take(MAX_LINES).collect();
    let (n, m) = (a.len(), b.len());
    // lcs[i][j]: longitud de la subsecuencia común de a[i..] y b[j..]
    let mut lcs = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if a[i] == b[j] { lcs[i + 1][j + 1] + 1 } else { lcs[i + 1][j].max(lcs[i][j + 1]) };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::with_capacity(n.max(m));
    while i < n && j < m {
        if a[i] == b[j] {
            out.push(DiffLine::Same(a[i].to_owned()));
            i += 1;
            j += 1;
        } else if lcs[i + 1][j] >= lcs[i][j + 1] {
            out.push(DiffLine::Removed(a[i].to_owned()));
            i += 1;
        } else {
            out.push(DiffLine::Added(b[j].to_owned()));
            j += 1;
        }
    }
    out.extend(a[i..].iter().map(|l| DiffLine::Removed((*l).to_owned())));
    out.extend(b[j..].iter().map(|l| DiffLine::Added((*l).to_owned())));
    out
}

/// Un hilo de comentarios: la raíz y sus respuestas, de la más antigua a la más reciente.
#[derive(Debug, Clone, PartialEq)]
pub struct Thread {
    pub root: Comment,
    pub replies: Vec<Comment>,
}

/// Comentarios de una tarjeta en hilos, del más reciente al más antiguo (por la raíz), y el
/// comentario fijado, si hay. Las respuestas a un comentario que ya no está se muestran como raíz.
pub fn threads(comments: &[Comment]) -> (Option<Comment>, Vec<Thread>) {
    let roots: std::collections::HashSet<&str> =
        comments.iter().filter(|c| c.parent_id.is_none()).map(|c| c.id.as_str()).collect();
    let mut threads: Vec<Thread> = Vec::new();
    let mut replies: std::collections::HashMap<&str, Vec<Comment>> = std::collections::HashMap::new();
    for comment in comments {
        match comment.parent_id.as_deref().filter(|p| roots.contains(p)) {
            Some(parent) => replies.entry(parent).or_default().push(comment.clone()),
            None => threads.push(Thread { root: comment.clone(), replies: Vec::new() }),
        }
    }
    let key = |c: &Comment| (c.created_at.clone().unwrap_or_default(), c.id.clone());
    threads.sort_by_key(|t| std::cmp::Reverse(key(&t.root)));
    for thread in &mut threads {
        let mut own = replies.remove(thread.root.id.as_str()).unwrap_or_default();
        own.sort_by_key(key);
        thread.replies = own;
    }
    let pinned = comments.iter().find(|c| c.is_pinned()).cloned();
    (pinned, threads)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn madrid() -> TimeZone {
        TimeZone::get("Europe/Madrid").unwrap_or(TimeZone::UTC)
    }

    #[test]
    fn snoozes_keeping_the_time_of_day() {
        let tz = madrid();
        // Miércoles 6 de enero de 2027, 12:00 en Madrid
        let now: Timestamp = "2027-01-06T11:00:00Z".parse().unwrap();
        let due = Some("2027-01-08T16:30:00Z"); // viernes, 17:30 en Madrid
        assert_eq!(snoozed(due, Snooze::Tomorrow, &tz, now).as_deref(), Some("2027-01-07T16:30:00Z"));
        assert_eq!(snoozed(due, Snooze::Monday, &tz, now).as_deref(), Some("2027-01-11T16:30:00Z"));
        assert_eq!(snoozed(due, Snooze::Day, &tz, now).as_deref(), Some("2027-01-09T16:30:00Z"));
        assert_eq!(snoozed(due, Snooze::Week, &tz, now).as_deref(), Some("2027-01-15T16:30:00Z"));
        // Ya vencida: desde hoy
        let overdue = Some("2027-01-01T08:00:00Z");
        assert_eq!(snoozed(overdue, Snooze::Day, &tz, now).as_deref(), Some("2027-01-07T08:00:00Z"));
        assert_eq!(snoozed(overdue, Snooze::Week, &tz, now).as_deref(), Some("2027-01-13T08:00:00Z"));
        // Sin vencimiento: a las 9:00
        assert_eq!(snoozed(None, Snooze::Tomorrow, &tz, now).as_deref(), Some("2027-01-07T08:00:00Z"));
        // El lunes siguiente aunque hoy sea lunes
        let monday: Timestamp = "2027-01-11T10:00:00Z".parse().unwrap();
        assert_eq!(snoozed(None, Snooze::Monday, &tz, monday).as_deref(), Some("2027-01-18T08:00:00Z"));
    }

    #[test]
    fn diffs_by_lines() {
        let diff = line_diff("uno\ndos\ntres", "uno\nDOS\ntres\ncuatro");
        assert_eq!(
            diff,
            vec![
                DiffLine::Same("uno".into()),
                DiffLine::Removed("dos".into()),
                DiffLine::Added("DOS".into()),
                DiffLine::Same("tres".into()),
                DiffLine::Added("cuatro".into()),
            ]
        );
        assert_eq!(line_diff("", "nuevo"), vec![DiffLine::Added("nuevo".into())]);
        assert_eq!(line_diff("igual", "igual"), vec![DiffLine::Same("igual".into())]);
    }

    fn comment(id: &str, parent: Option<&str>, at: &str) -> Comment {
        serde_json::from_value(serde_json::json!({
            "id": id, "card_id": "c", "body": id, "created_at": at, "parent_id": parent, "version": 1,
        }))
        .unwrap()
    }

    #[test]
    fn groups_comments_in_threads() {
        let mut pinned = comment("b", None, "2027-01-02T00:00:00Z");
        pinned.pinned_at = Some("2027-01-03T00:00:00Z".into());
        let comments = vec![
            comment("a", None, "2027-01-01T00:00:00Z"),
            pinned,
            comment("a2", Some("a"), "2027-01-04T00:00:00Z"),
            comment("a1", Some("a"), "2027-01-03T00:00:00Z"),
            // Su raíz ya no está: se muestra como raíz
            comment("x", Some("borrado"), "2027-01-05T00:00:00Z"),
        ];
        let (pinned, threads) = threads(&comments);
        assert_eq!(pinned.map(|c| c.id), Some("b".into()));
        let shape: Vec<(String, Vec<String>)> =
            threads.iter().map(|t| (t.root.id.clone(), t.replies.iter().map(|r| r.id.clone()).collect())).collect();
        assert_eq!(
            shape,
            vec![("x".into(), vec![]), ("b".into(), vec![]), ("a".into(), vec!["a1".into(), "a2".into()]),]
        );
    }
}
