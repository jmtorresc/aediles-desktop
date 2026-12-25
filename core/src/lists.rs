//! Herramientas de las listas de un tablero (docs/personalizacion.md#acciones-de-lista):
//!
//! - Ordenar sus tarjetas con el menor número de movimientos: las que ya están en buen orden
//!   entre sí (la subsecuencia creciente más larga) conservan su posición y solo se mueven las
//!   demás, cada una con su `card.move` de siempre.
//! - Sumar los campos de número marcados para ello (`sum_in_lists`) sobre las tarjetas que se ven.

use std::cmp::Ordering;
use std::collections::HashMap;

use jiff::Timestamp;

use crate::fields::as_number;
use crate::fractional::position_between;
use crate::model::{Card, CustomField, Id};
use crate::search::normalize;

/// Criterio para ordenar una lista.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortBy {
    /// Por vencimiento, las que no tienen al final.
    Due,
    /// Por título, sin distinguir mayúsculas ni tildes.
    Name,
    /// Las creadas más recientemente primero.
    Newest,
    /// Las creadas hace más tiempo primero.
    Oldest,
}

impl SortBy {
    /// Nombre estable (para las acciones con parámetro).
    pub fn key(self) -> &'static str {
        match self {
            SortBy::Due => "due",
            SortBy::Name => "name",
            SortBy::Newest => "newest",
            SortBy::Oldest => "oldest",
        }
    }

    pub fn from_key(key: &str) -> Option<SortBy> {
        Some(match key {
            "due" => SortBy::Due,
            "name" => SortBy::Name,
            "newest" => SortBy::Newest,
            "oldest" => SortBy::Oldest,
            _ => return None,
        })
    }
}

fn instant(value: Option<&str>) -> Option<Timestamp> {
    value.and_then(|v| v.parse::<Timestamp>().ok())
}

/// Las que no tienen fecha van siempre al final.
fn dated(a: Option<Timestamp>, b: Option<Timestamp>, newest_first: bool) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) if newest_first => b.cmp(&a),
        (Some(a), Some(b)) => a.cmp(&b),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// Ids de `cards` (en su orden actual) en el orden pedido; al empatar, se respeta el actual.
pub fn sorted_order(cards: &[Card], by: SortBy) -> Vec<Id> {
    let mut indexed: Vec<(usize, &Card)> = cards.iter().enumerate().collect();
    indexed.sort_by(|(ia, a), (ib, b)| {
        let order = match by {
            SortBy::Due => dated(instant(a.due_at.as_deref()), instant(b.due_at.as_deref()), false),
            SortBy::Name => normalize(&a.title).cmp(&normalize(&b.title)),
            SortBy::Newest => dated(instant(a.created_at.as_deref()), instant(b.created_at.as_deref()), true),
            SortBy::Oldest => dated(instant(a.created_at.as_deref()), instant(b.created_at.as_deref()), false),
        };
        order.then(ia.cmp(ib))
    });
    indexed.into_iter().map(|(_, c)| c.id.clone()).collect()
}

/// Índices (en `keys`) de una subsecuencia estrictamente creciente de longitud máxima.
fn longest_increasing(keys: &[&str]) -> Vec<usize> {
    // tails[k]: índice del menor final de una subsecuencia de longitud k + 1
    let mut tails: Vec<usize> = Vec::new();
    let mut previous: Vec<Option<usize>> = vec![None; keys.len()];
    for (i, key) in keys.iter().enumerate() {
        let at = tails.partition_point(|&t| keys[t].as_bytes() < key.as_bytes());
        previous[i] = at.checked_sub(1).map(|p| tails[p]);
        if at == tails.len() {
            tails.push(i);
        } else {
            tails[at] = i;
        }
    }
    let mut out = Vec::with_capacity(tails.len());
    let mut current = tails.last().copied();
    while let Some(i) = current {
        out.push(i);
        current = previous[i];
    }
    out.reverse();
    out
}

/// Movimientos para dejar `cards` (en su orden actual) en el orden `order`: (id, posición
/// nueva) solo de las que tienen que moverse, en el orden en que quedan.
pub fn sort_moves(cards: &[Card], order: &[Id]) -> Vec<(Id, String)> {
    let by_id: HashMap<&str, &Card> = cards.iter().map(|c| (c.id.as_str(), c)).collect();
    let wanted: Vec<&Card> = order.iter().filter_map(|id| by_id.get(id.as_str()).copied()).collect();
    let keys: Vec<&str> = wanted.iter().map(|c| c.position.as_str()).collect();
    let mut keep = vec![false; wanted.len()];
    for i in longest_increasing(&keys) {
        keep[i] = true;
    }
    let mut moves = Vec::new();
    let mut prev: Option<String> = None;
    let mut i = 0;
    while i < wanted.len() {
        if keep[i] {
            prev = Some(wanted[i].position.clone());
            i += 1;
            continue;
        }
        // Un tramo de las que se mueven, entre la anterior y la siguiente que se quedan
        let start = i;
        while i < wanted.len() && !keep[i] {
            i += 1;
        }
        let next = wanted.get(i).map(|c| c.position.as_str());
        for card in &wanted[start..i] {
            let position = position_between(prev.as_deref(), next);
            moves.push((card.id.clone(), position.clone()));
            prev = Some(position);
        }
    }
    moves
}

/// Atajo: los movimientos para ordenar `cards` (en su orden actual) por `by`.
pub fn sort_list(cards: &[Card], by: SortBy) -> Vec<(Id, String)> {
    sort_moves(cards, &sorted_order(cards, by))
}

/// Total sin los decimales de más de la coma flotante (0,1 + 0,2 = 0,3).
pub fn round_total(value: f64) -> f64 {
    (value * 1_000_000.0).round() / 1_000_000.0
}

/// Campos de número que se suman en las listas, en su orden.
pub fn summed_fields(fields: &[CustomField]) -> Vec<&CustomField> {
    fields.iter().filter(|f| f.kind == "number" && f.sum_in_lists).collect()
}

/// Total de cada campo que se suma (en el orden de `fields`) sobre `cards`. Las espejo no
/// tienen valores propios y no cuentan.
pub fn sums<'a>(cards: &[Card], fields: &'a [CustomField]) -> Vec<(&'a CustomField, f64)> {
    summed_fields(fields)
        .into_iter()
        .map(|field| {
            let total: f64 = cards
                .iter()
                .filter(|c| c.mirror_of_id.is_none())
                .flat_map(|c| c.custom_fields.iter())
                .filter(|v| v.field_id == field.id)
                .filter_map(|v| as_number(&v.value))
                .sum();
            // + 0.0: la suma de nada en coma flotante es -0.0
            (field, round_total(total) + 0.0)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn card(id: &str, position: &str, title: &str, due: Option<&str>, created: &str) -> Card {
        serde_json::from_value(json!({
            "id": id, "board_id": "b1", "list_id": "l1", "title": title, "position": position,
            "due_at": due, "created_at": created,
        }))
        .unwrap()
    }

    /// Aplica los movimientos y devuelve los ids en el orden que resulta.
    fn apply(cards: &[Card], moves: &[(Id, String)]) -> Vec<String> {
        let mut out: Vec<Card> = cards.to_vec();
        for (id, position) in moves {
            if let Some(c) = out.iter_mut().find(|c| &c.id == id) {
                c.position.clone_from(position);
            }
        }
        out.sort_by(|a, b| a.position.as_bytes().cmp(b.position.as_bytes()).then(a.id.cmp(&b.id)));
        out.into_iter().map(|c| c.id).collect()
    }

    fn sample() -> Vec<Card> {
        vec![
            card("c1", "a0", "Zeta", Some("2026-12-20T10:00:00Z"), "2026-12-01T10:00:00Z"),
            card("c2", "a1", "álamo", None, "2026-12-03T10:00:00Z"),
            card("c3", "a2", "Beta", Some("2026-12-18T10:00:00Z"), "2026-12-02T10:00:00Z"),
            card("c4", "a3", "Alfa", Some("2026-12-19T10:00:00Z"), "2026-12-04T10:00:00Z"),
        ]
    }

    #[test]
    fn sorts_by_each_criterion() {
        let cards = sample();
        assert_eq!(sorted_order(&cards, SortBy::Due), ["c3", "c4", "c1", "c2"]);
        // Sin tildes ni mayúsculas: «álamo» va con las aes
        assert_eq!(sorted_order(&cards, SortBy::Name), ["c2", "c4", "c3", "c1"]);
        assert_eq!(sorted_order(&cards, SortBy::Newest), ["c4", "c2", "c3", "c1"]);
        assert_eq!(sorted_order(&cards, SortBy::Oldest), ["c1", "c3", "c2", "c4"]);
        for by in [SortBy::Due, SortBy::Name, SortBy::Newest, SortBy::Oldest] {
            assert_eq!(apply(&cards, &sort_list(&cards, by)), sorted_order(&cards, by));
            assert_eq!(SortBy::from_key(by.key()), Some(by));
        }
    }

    #[test]
    fn moves_only_what_is_out_of_place() {
        let cards = sample();
        // Ya en orden: nada que mover
        assert_eq!(sort_list(&cards, SortBy::Oldest).len(), 1);
        let ordered =
            vec![card("x", "a0", "A", None, ""), card("y", "a1", "B", None, ""), card("z", "a2", "C", None, "")];
        assert!(sort_list(&ordered, SortBy::Name).is_empty());
        // Una sola fuera de sitio: un solo movimiento
        let one_off =
            vec![card("x", "a0", "B", None, ""), card("y", "a1", "C", None, ""), card("z", "a2", "A", None, "")];
        let moves = sort_list(&one_off, SortBy::Name);
        assert_eq!(moves.len(), 1);
        assert_eq!(apply(&one_off, &moves), ["z", "x", "y"]);
    }

    #[test]
    fn copes_with_repeated_positions_and_long_lists() {
        // Posiciones repetidas (inserciones simultáneas): el resultado sigue en orden
        let cards =
            vec![card("a", "a0", "C", None, ""), card("b", "a0", "A", None, ""), card("c", "a0", "B", None, "")];
        let moves = sort_list(&cards, SortBy::Name);
        assert_eq!(apply(&cards, &moves), ["b", "c", "a"]);
        // 300 tarjetas al revés: todas en su sitio con claves válidas
        let mut many = Vec::new();
        let mut position: Option<String> = None;
        for i in 0..300 {
            let p = position_between(position.as_deref(), None);
            many.push(card(&format!("c{i:03}"), &p, &format!("t{:03}", 299 - i), None, ""));
            position = Some(p);
        }
        let moves = sort_list(&many, SortBy::Name);
        assert_eq!(apply(&many, &moves), sorted_order(&many, SortBy::Name));
        assert_eq!(moves.len(), 299);
    }

    #[test]
    fn sums_number_fields_marked_for_it() {
        let fields: Vec<CustomField> = serde_json::from_value(json!([
            { "id": "f1", "board_id": "b1", "name": "Horas", "type": "number", "sum_in_lists": true, "unit": "h", "position": "a0" },
            { "id": "f2", "board_id": "b1", "name": "Puntos", "type": "number", "position": "a1" },
            { "id": "f3", "board_id": "b1", "name": "Nota", "type": "text", "sum_in_lists": true, "position": "a2" },
        ]))
        .unwrap();
        let mut cards = sample();
        cards[0].custom_fields =
            serde_json::from_value(json!([{ "field_id": "f1", "value": 0.1 }, { "field_id": "f2", "value": 5 }]))
                .unwrap();
        cards[1].custom_fields = serde_json::from_value(json!([{ "field_id": "f1", "value": 0.2 }])).unwrap();
        cards[2].custom_fields = serde_json::from_value(json!([{ "field_id": "f1", "value": 3 }])).unwrap();
        // Una espejo no suma
        cards[3].custom_fields = serde_json::from_value(json!([{ "field_id": "f1", "value": 100 }])).unwrap();
        cards[3].mirror_of_id = Some("c9".into());
        let totals = sums(&cards, &fields);
        assert_eq!(totals.len(), 1);
        assert_eq!(totals[0].0.id, "f1");
        assert!((totals[0].1 - 3.3).abs() < f64::EPSILON);
        let empty = sums(&[], &fields)[0].1;
        assert!(empty.abs() < f64::EPSILON && empty.is_sign_positive());
    }
}
