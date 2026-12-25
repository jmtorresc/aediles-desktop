//! Planificador: las tarjetas con fecha de la réplica, con las mismas reglas que
//! `GET /api/v1/planner` (docs/planificador.md). Como la réplica tiene todos los tableros,
//! funciona sin conexión y se actualiza con cada cambio.

use jiff::Timestamp;
use jiff::civil::{Date, Weekday};
use jiff::tz::TimeZone;

use crate::model::Card;
use crate::replica::Replica;

/// Qué tarjetas mostrar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlannerFilter {
    /// Solo las de las que el usuario es miembro y las de su bandeja.
    pub mine: bool,
    /// También las completadas.
    pub completed: bool,
}

/// Una tarjeta en el planificador, con el día (local) en el que cuenta.
#[derive(Debug, Clone, PartialEq)]
pub struct PlannerCard {
    pub card: Card,
    /// Vencimiento o, si no tiene, inicio.
    pub at: Timestamp,
    pub date: Date,
}

impl PlannerCard {
    /// Solo tiene fecha de inicio.
    pub fn starts_only(&self) -> bool {
        self.card.due_at.is_none()
    }

    /// Sin completar y con el vencimiento antes del día `day`.
    pub fn is_overdue(&self, day: Date) -> bool {
        !self.card.is_completed() && self.card.due_at.is_some() && self.date < day
    }
}

/// La agenda: las atrasadas y los días que tienen tarjetas.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Agenda {
    pub overdue: Vec<PlannerCard>,
    pub days: Vec<(Date, Vec<PlannerCard>)>,
}

impl Agenda {
    pub fn is_empty(&self) -> bool {
        self.overdue.is_empty() && self.days.is_empty()
    }
}

fn parse(iso: Option<&str>) -> Option<Timestamp> {
    iso?.parse().ok()
}

impl Replica {
    /// Tarjetas con fecha que el usuario puede ver, ordenadas por fecha y posición.
    pub fn planner(&self, filter: PlannerFilter, tz: &TimeZone) -> Vec<PlannerCard> {
        let me = self.me.as_ref().map(|m| m.id.as_str());
        let mut cards: Vec<PlannerCard> = self
            .cards
            .values()
            .filter(|card| self.in_planner(card, filter, me))
            .filter_map(|card| {
                let at = parse(card.due_at.as_deref()).or_else(|| parse(card.start_at.as_deref()))?;
                Some(PlannerCard { card: card.clone(), at, date: at.to_zoned_datetime(tz.clone()).date() })
            })
            .collect();
        cards.sort_by(|a, b| {
            a.at.cmp(&b.at).then_with(|| a.card.position.cmp(&b.card.position)).then_with(|| a.card.id.cmp(&b.card.id))
        });
        cards
    }

    fn in_planner(&self, card: &Card, filter: PlannerFilter, me: Option<&str>) -> bool {
        if card.archived_at.is_some() || card.is_template || (!filter.completed && card.is_completed()) {
            return false;
        }
        // La réplica solo tiene la bandeja propia; las demás tarjetas, de tableros abiertos y
        // de listas sin archivar
        if !card.inbox {
            let Some(board) = card.board_id.as_deref().and_then(|id| self.boards.get(id)) else { return false };
            if board.closed_at.is_some() {
                return false;
            }
            if let Some(list) = card.list_id.as_deref()
                && self.lists.get(list).is_none_or(|l| l.archived_at.is_some())
            {
                return false;
            }
        }
        !filter.mine || card.inbox || me.is_some_and(|me| card.member_ids.iter().any(|m| m == me))
    }
}

/// Agenda de `days` días desde `from`. Si `from` no es posterior a `today`, añade las atrasadas.
pub fn agenda(cards: &[PlannerCard], from: Date, days: i16, today: Date) -> Agenda {
    let Ok(to) = from.checked_add(jiff::Span::new().days(days)) else { return Agenda::default() };
    let overdue: Vec<PlannerCard> =
        if from <= today { cards.iter().filter(|c| c.is_overdue(from)).cloned().collect() } else { Vec::new() };
    let mut grouped: Vec<(Date, Vec<PlannerCard>)> = Vec::new();
    for card in cards.iter().filter(|c| c.date >= from && c.date < to) {
        match grouped.last_mut() {
            Some((date, list)) if *date == card.date => list.push(card.clone()),
            _ => grouped.push((card.date, vec![card.clone()])),
        }
    }
    Agenda { overdue, days: grouped }
}

/// Días de la cuadrícula de un mes: semanas completas que empiezan en `first_weekday`.
pub fn month_grid(year: i16, month: i8, first_weekday: Weekday) -> Vec<Date> {
    let Ok(first) = Date::new(year, month, 1) else { return Vec::new() };
    let last = first.last_of_month();
    let back = (first.weekday().to_monday_zero_offset() - first_weekday.to_monday_zero_offset()).rem_euclid(7);
    let forward = (first_weekday.to_monday_zero_offset() + 6 - last.weekday().to_monday_zero_offset()).rem_euclid(7);
    let (Ok(start), Ok(end)) =
        (first.checked_sub(jiff::Span::new().days(back)), last.checked_add(jiff::Span::new().days(forward)))
    else {
        return Vec::new();
    };
    let mut days = Vec::new();
    let mut day = start;
    while day <= end {
        days.push(day);
        let Ok(next) = day.tomorrow() else { break };
        day = next;
    }
    days
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;
    use jiff::tz::{TimeZone, offset};
    use serde_json::{Value, json};

    use super::*;
    use crate::model::Me;

    fn madrid() -> TimeZone {
        TimeZone::fixed(offset(1))
    }

    fn card(id: &str, extra: Value) -> Value {
        let mut card =
            json!({ "id": id, "board_id": "b1", "list_id": "l1", "title": id, "position": "a0", "version": 1 });
        if let (Some(card), Some(extra)) = (card.as_object_mut(), extra.as_object()) {
            card.extend(extra.clone());
        }
        card
    }

    fn replica() -> Replica {
        let mut r = Replica::in_memory();
        let me: Me =
            serde_json::from_value(json!({ "id": "u1", "name": "Ana", "username": "ana", "email": "a@b.c" })).unwrap();
        r.set_me(me);
        r.upsert("board", json!({ "id": "b1", "workspace_id": "w1", "name": "Tablero", "version": 1 }), true);
        r.upsert("board", json!({ "id": "b2", "workspace_id": "w1", "name": "Cerrado", "closed_at": "2026-12-01T00:00:00Z", "version": 1 }), true);
        r.upsert(
            "list",
            json!({ "id": "l1", "board_id": "b1", "name": "Por hacer", "position": "a0", "version": 1 }),
            true,
        );
        r.upsert("list", json!({ "id": "l2", "board_id": "b1", "name": "Vieja", "position": "a1", "archived_at": "2026-12-01T00:00:00Z", "version": 1 }), true);
        r.upsert("list", json!({ "id": "l3", "board_id": "b2", "name": "Otra", "position": "a0", "version": 1 }), true);
        r
    }

    fn titles(cards: &[PlannerCard]) -> Vec<&str> {
        cards.iter().map(|c| c.card.title.as_str()).collect()
    }

    const ALL: PlannerFilter = PlannerFilter { mine: false, completed: true };

    #[test]
    fn counts_each_card_on_its_due_or_start_day() {
        let mut r = replica();
        r.upsert(
            "card",
            card("vence", json!({ "due_at": "2026-12-20T10:00:00Z", "start_at": "2026-12-01T10:00:00Z" })),
            true,
        );
        r.upsert("card", card("empieza", json!({ "start_at": "2026-12-05T08:00:00Z" })), true);
        r.upsert("card", card("sin fecha", json!({})), true);
        // 23:30 del día 11 en Madrid
        r.upsert("card", card("noche", json!({ "due_at": "2026-12-11T22:30:00Z" })), true);
        let cards = r.planner(ALL, &madrid());
        assert_eq!(titles(&cards), ["empieza", "noche", "vence"]);
        assert_eq!(cards[1].date, date(2026, 12, 11));
        assert!(cards[0].starts_only());
    }

    #[test]
    fn leaves_out_what_the_api_leaves_out() {
        let mut r = replica();
        let due = json!({ "due_at": "2026-12-12T10:00:00Z" });
        r.upsert("card", card("visible", due.clone()), true);
        r.upsert(
            "card",
            card("archivada", json!({ "due_at": "2026-12-12T10:00:00Z", "archived_at": "2026-12-02T00:00:00Z" })),
            true,
        );
        r.upsert("card", card("plantilla", json!({ "due_at": "2026-12-12T10:00:00Z", "is_template": true })), true);
        r.upsert("card", card("lista archivada", json!({ "due_at": "2026-12-12T10:00:00Z", "list_id": "l2" })), true);
        r.upsert(
            "card",
            card("tablero cerrado", json!({ "due_at": "2026-12-12T10:00:00Z", "board_id": "b2", "list_id": "l3" })),
            true,
        );
        r.upsert(
            "card",
            card(
                "bandeja",
                json!({ "due_at": "2026-12-12T10:00:00Z", "board_id": null, "list_id": null, "inbox": true }),
            ),
            true,
        );
        let mut got = titles(&r.planner(ALL, &madrid())).into_iter().map(str::to_owned).collect::<Vec<_>>();
        got.sort();
        assert_eq!(got, ["bandeja", "visible"]);
    }

    #[test]
    fn filters_mine_and_completed() {
        let mut r = replica();
        r.upsert("card", card("mía", json!({ "due_at": "2026-12-12T10:00:00Z", "member_ids": ["u1"] })), true);
        r.upsert("card", card("ajena", json!({ "due_at": "2026-12-12T11:00:00Z", "member_ids": ["u2"] })), true);
        r.upsert("card", card("hecha", json!({ "due_at": "2026-12-12T12:00:00Z", "member_ids": ["u1"], "completed_at": "2026-12-12T12:00:00Z" })), true);
        r.upsert(
            "card",
            card(
                "bandeja",
                json!({ "due_at": "2026-12-12T13:00:00Z", "board_id": null, "list_id": null, "inbox": true }),
            ),
            true,
        );
        let tz = madrid();
        assert_eq!(titles(&r.planner(PlannerFilter { mine: true, completed: false }, &tz)), ["mía", "bandeja"]);
        assert_eq!(titles(&r.planner(PlannerFilter { mine: true, completed: true }, &tz)), ["mía", "hecha", "bandeja"]);
        assert_eq!(r.planner(PlannerFilter { mine: false, completed: false }, &tz).len(), 3);
    }

    #[test]
    fn agenda_groups_by_day_with_overdue_first() {
        let mut r = replica();
        r.upsert("card", card("atrasada", json!({ "due_at": "2026-12-02T10:00:00Z" })), true);
        r.upsert("card", card("solo empezó", json!({ "start_at": "2026-12-01T10:00:00Z" })), true);
        r.upsert("card", card("hoy", json!({ "due_at": "2026-12-05T10:00:00Z" })), true);
        r.upsert("card", card("hoy también", json!({ "due_at": "2026-12-05T18:00:00Z" })), true);
        r.upsert("card", card("lejos", json!({ "due_at": "2026-12-30T10:00:00Z" })), true);
        let cards = r.planner(ALL, &madrid());
        let today = date(2026, 12, 5);

        let agenda = agenda(&cards, today, 14, today);
        assert_eq!(titles(&agenda.overdue), ["atrasada"]);
        assert_eq!(agenda.days.len(), 1);
        assert_eq!(agenda.days[0].0, today);
        assert_eq!(titles(&agenda.days[0].1), ["hoy", "hoy también"]);

        // Dos semanas más adelante ya no hay atrasadas
        let later = super::agenda(&cards, date(2026, 12, 19), 14, today);
        assert!(later.overdue.is_empty());
        assert_eq!(titles(&later.days[0].1), ["lejos"]);
    }

    #[test]
    fn month_grid_has_whole_weeks() {
        // Diciembre de 2026 empieza en martes y acaba en jueves
        let monday = month_grid(2026, 12, Weekday::Monday);
        assert_eq!(monday.first(), Some(&date(2026, 11, 30)));
        assert_eq!(monday.last(), Some(&date(2027, 1, 3)));
        assert_eq!(monday.len(), 35);
        let sunday = month_grid(2026, 12, Weekday::Sunday);
        assert_eq!(sunday.first(), Some(&date(2026, 11, 29)));
        assert_eq!(sunday.last(), Some(&date(2027, 1, 2)));
        // Febrero de 2027 empieza en lunes y acaba en domingo: cuatro semanas justas
        assert_eq!(month_grid(2027, 2, Weekday::Monday).len(), 28);
    }
}
