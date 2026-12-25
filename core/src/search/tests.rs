//! Los mismos casos que `Api/tests/Feature/CardNumbersAndSearchTest.php`.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde_json::json;

use super::*;
use crate::replica::Replica;

#[test]
fn parses_keys_quotes_and_numbers() {
    let q =
        SearchQuery::parse(r#"demo etiqueta:urgente lista:"En proceso" #42 vence:mañana es:Completada miembro:@ana"#);
    assert_eq!(q.words, ["demo"]);
    assert_eq!(q.labels, ["urgente"]);
    assert_eq!(q.lists, ["En proceso"]);
    assert_eq!(q.numbers, [42]);
    assert_eq!(q.due, Some(Due::Tomorrow));
    assert_eq!(q.states, [State::Completed]);
    assert_eq!(q.members, ["@ana"]);

    // En inglés también
    let q = SearchQuery::parse("label:red member:me due:overdue is:archived board:Caudal");
    assert_eq!((q.labels.len(), q.members.len(), q.boards.len()), (1, 1, 1));
    assert_eq!((q.due, q.states.as_slice()), (Some(Due::Overdue), [State::Archived].as_slice()));

    // Una clave o un valor desconocidos son texto
    let q = SearchQuery::parse("nota:algo vence:pronto");
    assert_eq!(q.text(), "nota algo vence pronto");
    assert!(!q.has_filters());
    // Sin valor no hay filtro, y como mucho 5 valores por clave
    assert_eq!(SearchQuery::parse("lista: x").text(), "lista: x");
    assert_eq!(SearchQuery::parse("#1 #2 #3 #4 #5 #6").numbers.len(), MAX_VALUES);
    assert!(SearchQuery::parse("   ").is_empty());
    assert_eq!(SearchQuery::parse("#abc").text(), "#abc");
}

/// Réplica como la de la prueba de la API: «Pendientes» y «Hecho», cuatro tarjetas.
fn replica() -> Replica {
    let mut r = Replica::in_memory();
    r.me = Some(
        serde_json::from_value(
            json!({ "id": "me", "name": "Usuaria Demo", "username": "demo", "email": "demo@x.test" }),
        )
        .unwrap(),
    );
    r.upsert(
        "board",
        json!({ "id": "b1", "workspace_id": "w1", "name": "Lanzamiento", "my_role": "admin", "version": 1 }),
        true,
    );
    r.upsert(
        "list",
        json!({ "id": "l1", "board_id": "b1", "name": "Pendientes", "position": "a0", "version": 1 }),
        true,
    );
    r.upsert("list", json!({ "id": "l2", "board_id": "b1", "name": "Hecho", "position": "a5", "version": 1 }), true);
    r.upsert(
        "label",
        json!({ "id": "red", "board_id": "b1", "name": "Urgente", "color": "red", "position": "a0", "version": 1 }),
        true,
    );
    r.upsert(
        "board_member",
        json!({ "board_id": "b1", "user": { "id": "me", "name": "Usuaria Demo", "username": "demo" }, "role": "admin" }),
        true,
    );
    let card = |id: &str, list: &str, title: &str, number: i64, extra: serde_json::Value| {
        let mut data = json!({ "id": id, "board_id": "b1", "list_id": list, "title": title, "number": number, "position": "a0", "version": 1 });
        for (k, v) in extra.as_object().unwrap() {
            data[k] = v.clone();
        }
        data
    };
    r.upsert(
        "card",
        card(
            "a",
            "l1",
            "Preparar la demo",
            1,
            json!({ "due_at": "2026-12-16T11:00:00Z", "label_ids": ["red"], "member_ids": ["me"] }),
        ),
        true,
    );
    r.upsert(
        "card",
        card(
            "b",
            "l2",
            "Demo antigua",
            2,
            json!({ "completed_at": "2026-12-16T08:00:00Z", "due_at": "2026-12-13T09:00:00Z" }),
        ),
        true,
    );
    r.upsert("card", card("c", "l1", "Revisar la factura", 3, json!({ "due_at": "2026-12-15T09:00:00Z" })), true);
    r.upsert("card", card("d", "l1", "Archivada", 4, json!({ "archived_at": "2026-12-16T08:00:00Z" })), true);
    r.take_changes();
    r
}

fn titles(r: &Replica, query: &str) -> Vec<String> {
    // A media mañana en Madrid, como la prueba de la API
    let now = at(
        "2026-12-16T09:00:00Z".parse::<Timestamp>().unwrap(),
        TimeZone::get("Europe/Madrid").unwrap_or(TimeZone::fixed(jiff::tz::offset(1))),
    );
    let mut t: Vec<String> = search(r, query, &now).cards.into_iter().map(|c| c.title).collect();
    t.sort();
    t
}

#[test]
fn filters_cards_like_the_api() {
    let r = replica();
    assert_eq!(titles(&r, "etiqueta:urgente"), ["Preparar la demo"]);
    assert_eq!(titles(&r, "label:rojo"), ["Preparar la demo"]);
    assert_eq!(titles(&r, "miembro:yo"), ["Preparar la demo"]);
    assert_eq!(titles(&r, "member:@demo"), ["Preparar la demo"]);
    assert_eq!(titles(&r, "lista:hecho"), ["Demo antigua"]);
    assert_eq!(titles(&r, "demo es:completada"), ["Demo antigua"]);
    assert_eq!(titles(&r, "es:vencida"), ["Revisar la factura"]);
    assert_eq!(titles(&r, "vence:hoy"), ["Preparar la demo"]);
    assert_eq!(titles(&r, "es:archivada"), ["Archivada"]);
    assert_eq!(titles(&r, "#3"), ["Revisar la factura"]);
    assert_eq!(titles(&r, r#"tablero:"Lanzamiento" demo"#), ["Demo antigua", "Preparar la demo"]);
    assert_eq!(titles(&r, "preparar:demo"), ["Preparar la demo"]);
    // Sin tildes ni mayúsculas
    assert_eq!(titles(&r, "LISTA:héchó"), ["Demo antigua"]);
    assert!(titles(&r, "etiqueta:verde").is_empty());
}

#[test]
fn finds_boards_only_by_text() {
    let r = replica();
    let now = at("2026-12-16T09:00:00Z".parse::<Timestamp>().unwrap(), TimeZone::UTC);
    assert_eq!(search(&r, "lanza", &now).boards.len(), 1);
    assert!(search(&r, "lanza es:pendiente", &now).boards.is_empty());
}

#[test]
fn finds_blocked_cards() {
    let mut r = replica();
    // «Revisar la factura» (c) bloqueada por «Preparar la demo» (a), que sigue pendiente;
    // «Demo antigua» (b) por una que ya está hecha
    r.upsert(
        "card",
        json!({ "id": "c", "board_id": "b1", "list_id": "l1", "title": "Revisar la factura", "number": 3,
                "position": "a0", "due_at": "2026-12-15T09:00:00Z", "blocked_by": [{ "id": "a", "done": false }], "version": 2 }),
        true,
    );
    r.upsert(
        "card",
        json!({ "id": "b", "board_id": "b1", "list_id": "l2", "title": "Demo antigua", "number": 2, "position": "a0",
                "completed_at": "2026-12-16T08:00:00Z", "blocked_by": [{ "id": "fuera", "done": true }], "version": 2 }),
        true,
    );
    assert_eq!(titles(&r, "es:bloqueada"), ["Revisar la factura"]);
    assert_eq!(titles(&r, "is:blocked factura"), ["Revisar la factura"]);
    assert_eq!(SearchQuery::parse("es:Bloqueada").states, [State::Blocked]);
}

#[test]
fn matches_a_single_card_without_limits() {
    let r = replica();
    let now = at("2026-12-16T09:00:00Z".parse::<Timestamp>().unwrap(), TimeZone::UTC);
    let q = SearchQuery::parse("demo miembro:yo");
    assert!(card_matches(&r, &q, &r.cards["a"], &now));
    assert!(!card_matches(&r, &q, &r.cards["b"], &now));
    assert!(card_matches(&r, &SearchQuery::parse(""), &r.cards["c"], &now));
}

#[test]
fn quick_hits_for_the_shell_search_provider() {
    let mut r = replica();
    r.upsert("workspace", json!({ "id": "w1", "name": "Equipo", "my_role": "admin", "version": 1 }), true);
    let now = at("2026-12-16T09:00:00Z".parse::<Timestamp>().unwrap(), TimeZone::UTC);

    // Primero el tablero y después las tarjetas, con su tablero y su lista
    let hits = quick(&r, "lanzamiento", &now, 6);
    assert_eq!(
        hits.first(),
        Some(&QuickHit::Board { id: "b1".into(), name: "Lanzamiento".into(), workspace: Some("Equipo".into()) })
    );
    let hits = quick(&r, "demo", &now, 6);
    assert_eq!(hits.len(), 2);
    assert_eq!(
        hits[0],
        QuickHit::Card {
            id: "a".into(),
            title: "Preparar la demo".into(),
            number: Some(1),
            board: Some("Lanzamiento".into()),
            list: Some("Pendientes".into())
        }
    );
    assert_eq!(hits[0].key(), "card:a");
    // Los filtros valen igual y el límite se respeta
    assert_eq!(quick(&r, "es:vencida", &now, 6).len(), 1);
    assert_eq!(quick(&r, "lista:pendientes", &now, 1).len(), 1);
    assert!(quick(&r, "", &now, 6).is_empty());

    // Y se recuperan por su identificador
    assert_eq!(quick_hit(&r, "card:a"), Some(hits[0].clone()));
    assert!(matches!(quick_hit(&r, "board:b1"), Some(QuickHit::Board { .. })));
    assert_eq!(quick_hit(&r, "card:no-existe"), None);
    assert_eq!(quick_hit(&r, "otra:a"), None);
}

#[test]
fn filters_the_cards_of_a_list_for_the_board_view() {
    let r = replica();
    let now = at("2026-12-16T09:00:00Z".parse::<Timestamp>().unwrap(), TimeZone::UTC);
    let pending = r.cards_of_list("l1");
    let ids = |cards: Vec<Card>| cards.into_iter().map(|c| c.id).collect::<Vec<_>>();
    // Sin filtro, todas (las archivadas no están en la lista)
    assert_eq!(ids(filter_cards(&r, "  ", pending.clone(), &now)).len(), 2);
    // Los accesos rápidos: «Lo mío», «Vencidas» y una etiqueta
    assert_eq!(ids(filter_cards(&r, "miembro:yo", pending.clone(), &now)), ["a"]);
    assert_eq!(ids(filter_cards(&r, "vence:vencida", pending.clone(), &now)), ["c"]);
    assert_eq!(ids(filter_cards(&r, r#"etiqueta:"Urgente""#, pending.clone(), &now)), ["a"]);
    assert!(filter_cards(&r, "miembro:yo vence:vencida", pending, &now).is_empty());
}

#[test]
fn toggles_quick_filter_tokens_without_touching_the_rest() {
    assert_eq!(toggle_token("", "miembro:yo"), "miembro:yo");
    assert_eq!(toggle_token("factura ", "miembro:yo"), "factura miembro:yo");
    assert_eq!(toggle_token("factura miembro:yo vence:vencida", "miembro:yo"), "factura vence:vencida");
    // Solo términos completos: «miembro:yolanda» no es «miembro:yo»
    assert!(!has_token("miembro:yolanda", "miembro:yo"));
    assert_eq!(toggle_token("miembro:yolanda", "miembro:yo"), "miembro:yolanda miembro:yo");
    let urgent = label_token("etiqueta", Some("Muy \"urgente\""), "rojo");
    assert_eq!(urgent, r#"etiqueta:"Muy urgente""#);
    assert!(has_token(&format!("algo {urgent}"), &urgent));
    assert_eq!(toggle_token(&format!("{urgent} algo"), &urgent), "algo");
    assert_eq!(label_token("label", Some("  "), "red"), "label:red");
}
