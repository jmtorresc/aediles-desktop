use serde_json::json;

use super::*;
use crate::model::{OpError, Scope};

fn board_json(id: &str, version: i64) -> Value {
    json!({ "id": id, "workspace_id": "w1", "name": "Tablero", "my_role": "admin", "starred": true, "version": version })
}

fn card_json(id: &str, list: &str, title: &str, version: i64) -> Value {
    json!({ "id": id, "board_id": "b1", "list_id": list, "title": title, "position": "a0", "version": version })
}

/// Réplica con un tablero, una lista y una tarjeta.
fn replica() -> Replica {
    let mut r = Replica::in_memory();
    r.upsert("board", board_json("b1", 1), true);
    r.upsert(
        "list",
        json!({ "id": "l1", "board_id": "b1", "name": "Por hacer", "position": "a0", "version": 1 }),
        true,
    );
    r.upsert("list", json!({ "id": "l2", "board_id": "b1", "name": "Hecho", "position": "a1", "version": 1 }), true);
    r.upsert("card", card_json("c1", "l1", "Primera", 3), true);
    r.take_changes();
    r
}

fn applied(op: &WireOp, entity: Option<Value>) -> OpResult {
    OpResult { op_id: op.op_id.clone(), status: "applied".into(), entity, error: None, conflict: false }
}

fn rejected(op: &WireOp, entity: Option<Value>) -> OpResult {
    OpResult {
        op_id: op.op_id.clone(),
        status: "rejected".into(),
        entity,
        error: Some(OpError { code: "forbidden".into(), message: "No puedes".into() }),
        conflict: false,
    }
}

fn change(entity: &str, id: &str, data: Value) -> ChangeItem {
    ChangeItem {
        seq: 1,
        scope: Scope { kind: "board".into(), id: "b1".into() },
        entity: entity.into(),
        id: id.into(),
        op: ChangeOp::Upsert,
        data: Some(data),
        partial: false,
    }
}

#[test]
fn applies_optimistically_and_confirms() {
    let mut r = replica();
    r.update_card("c1", CardPatch { title: Some("Nuevo".into()), ..CardPatch::default() });
    assert_eq!(r.cards["c1"].title, "Nuevo");
    let changes = r.take_changes();
    assert!(changes.queue && changes.boards.contains("b1") && changes.cards.contains("c1"));

    let batch = r.next_batch();
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0].kind, "card.update");
    assert_eq!(batch[0].data, json!({ "title": "Nuevo" }));
    let notices = r.settle(&batch, vec![applied(&batch[0], Some(card_json("c1", "l1", "Nuevo", 4)))]);
    assert!(notices.is_empty());
    assert_eq!(r.cards["c1"].version, 4);
    assert_eq!(r.pending_count(), 0);
}

#[test]
fn reverts_when_rejected() {
    let mut r = replica();
    r.update_card("c1", CardPatch { title: Some("Nuevo".into()), ..CardPatch::default() });
    let batch = r.next_batch();
    let notices = r.settle(&batch, vec![rejected(&batch[0], None)]);
    assert_eq!(notices, vec![Notice::Rejected(Some("No puedes".into()))]);
    assert_eq!(r.cards["c1"].title, "Primera");

    // Con la entidad del servidor, se usa esa
    r.update_card("c1", CardPatch { title: Some("Otro".into()), ..CardPatch::default() });
    let batch = r.next_batch();
    r.settle(&batch, vec![rejected(&batch[0], Some(card_json("c1", "l1", "Del servidor", 7)))]);
    assert_eq!(r.cards["c1"].title, "Del servidor");
}

#[test]
fn undoes_a_rejected_creation() {
    let mut r = replica();
    let id = r.create_card(&Place::List("l1".into()), "Nueva", None);
    assert_eq!(r.cards_of_list("l1").len(), 2);
    assert_eq!(r.cards_of_list("l1")[1].id, id, "se añade al final");
    let batch = r.next_batch();
    assert_eq!(batch[0].data["list_id"], "l1");
    r.settle(&batch, vec![rejected(&batch[0], None)]);
    assert!(!r.cards.contains_key(&id));
}

fn server_error(op: &WireOp) -> OpResult {
    OpResult { op_id: op.op_id.clone(), status: "error".into(), entity: None, error: None, conflict: false }
}

#[test]
fn an_operation_the_server_could_not_process_keeps_its_place() {
    let mut r = replica();
    r.update_card("c1", CardPatch { title: Some("Uno".into()), ..CardPatch::default() });
    r.complete_card("c1", true);
    r.create_list("b1", "Otra");
    let batch = r.next_batch();
    let order: Vec<Id> = batch.iter().map(|op| op.op_id.clone()).collect();
    assert_eq!(order.len(), 3);
    // El servidor falla con la primera y aplica la última: la primera sigue delante de la segunda
    let list = r.lists.values().find(|l| l.name == "Otra").cloned().unwrap();
    let list = serde_json::to_value(&list).unwrap();
    r.settle(&[batch[0].clone(), batch[2].clone()], vec![server_error(&batch[0]), applied(&batch[2], Some(list))]);
    let next: Vec<Id> = r.next_batch().iter().map(|op| op.op_id.clone()).collect();
    assert_eq!(next, order[..2], "en el mismo orden, sin la que ya se aplicó");
    assert!(r.awaits_retry(&batch[..1]), "hay que esperar antes de reenviarla");
    assert!(!r.awaits_retry(&batch[2..]));
    assert_eq!(r.cards["c1"].title, "Uno", "el cambio sigue hecho mientras se reintenta");
}

#[test]
fn a_retried_operation_keeps_its_place_in_the_saved_queue() {
    let dir = std::env::temp_dir().join(format!("aediles-replica-{}", crate::new_id()));
    let path = dir.join("replica.db");
    let order: Vec<Id> = {
        let mut r = Replica::open(Store::open(&path).unwrap()).unwrap();
        r.upsert("board", board_json("b1", 1), true);
        r.create_list("b1", "Una");
        r.create_list("b1", "Dos");
        let batch = r.next_batch();
        r.settle(&batch[..1], vec![server_error(&batch[0])]);
        batch.iter().map(|op| op.op_id.clone()).collect()
    };
    let r = Replica::open(Store::open(&path).unwrap()).unwrap();
    let saved: Vec<Id> = r.next_batch().iter().map(|op| op.op_id.clone()).collect();
    assert_eq!(saved, order);
    assert_eq!(r.queue[0].attempts, 1, "el intento queda contado");
    drop(r);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn keeps_the_queue_without_answer_and_retries_errors() {
    let mut r = replica();
    r.complete_card("c1", true);
    assert!(r.cards["c1"].is_completed());
    let batch = r.next_batch();
    // Sin respuesta para la operación: se reintenta después
    r.settle(&batch, vec![]);
    assert_eq!(r.pending_count(), 1);
    assert_eq!(r.next_batch()[0].op_id, batch[0].op_id, "la misma operación, idempotente");
    // Tras varios errores se abandona y se revierte
    let mut rounds = 0;
    while r.pending_count() > 0 {
        rounds += 1;
        assert!(rounds < MAX_ATTEMPTS, "se abandona al llegar al máximo de intentos");
        let batch = r.next_batch();
        let error = OpResult {
            op_id: batch[0].op_id.clone(),
            status: "error".into(),
            entity: None,
            error: None,
            conflict: false,
        };
        r.settle(&batch, vec![error]);
    }
    assert_eq!(r.pending_count(), 0);
    assert!(!r.cards["c1"].is_completed());
}

#[test]
fn defers_echoes_while_pending_and_applies_the_newest_later() {
    let mut r = replica();
    r.update_card("c1", CardPatch { title: Some("Local".into()), ..CardPatch::default() });
    // Llega un cambio del servidor mientras la operación está pendiente: no pisa la edición
    r.apply_change(change("card", "c1", card_json("c1", "l1", "Remoto", 9)));
    assert_eq!(r.cards["c1"].title, "Local");
    let batch = r.next_batch();
    r.settle(&batch, vec![applied(&batch[0], Some(card_json("c1", "l1", "Local", 8)))]);
    // Al confirmarse se aplica el aplazado, más nuevo que la respuesta
    assert_eq!(r.cards["c1"].title, "Remoto");
    assert_eq!(r.cards["c1"].version, 9);
}

#[test]
fn discards_a_deferred_echo_older_than_the_answer() {
    let mut r = replica();
    r.update_card("c1", CardPatch { title: Some("Local".into()), ..CardPatch::default() });
    r.apply_change(change("card", "c1", card_json("c1", "l1", "Eco viejo", 4)));
    let batch = r.next_batch();
    r.settle(&batch, vec![applied(&batch[0], Some(card_json("c1", "l1", "Local", 5)))]);
    assert_eq!(r.cards["c1"].title, "Local");
}

#[test]
fn ignores_older_versions_and_keeps_viewer_fields() {
    let mut r = replica();
    r.apply_change(change("card", "c1", card_json("c1", "l1", "Viejo", 2)));
    assert_eq!(r.cards["c1"].title, "Primera");
    // La difusión no trae `my_role` ni `starred`: se conservan los locales
    r.apply_change(change(
        "board",
        "b1",
        json!({ "id": "b1", "workspace_id": "w1", "name": "Renombrado", "version": 2 }),
    ));
    assert_eq!(r.boards["b1"].name, "Renombrado");
    assert_eq!(r.boards["b1"].my_role.as_deref(), Some("admin"));
    assert!(r.boards["b1"].starred);
}

#[test]
fn asks_for_a_sync_or_a_board_download() {
    let mut r = replica();
    let mut partial = change("card", "c1", json!({}));
    partial.data = None;
    partial.partial = true;
    assert_eq!(r.apply_change(partial), vec![Followup::Sync]);

    let mut gained = change("board", "b2", board_json("b2", 1));
    gained.scope = Scope { kind: "user".into(), id: "u1".into() };
    assert_eq!(r.apply_change(gained), vec![Followup::LoadBoard("b2".into())]);
}

#[test]
fn moves_cards_between_lists_and_to_the_inbox() {
    let mut r = replica();
    r.move_card("c1", &Place::List("l2".into()), "a5");
    assert!(r.cards_of_list("l1").is_empty());
    assert_eq!(r.cards_of_list("l2")[0].position, "a5");
    r.move_card("c1", &Place::Inbox, "a0");
    let card = &r.cards["c1"];
    assert!(card.inbox && card.board_id.is_none() && card.list_id.is_none());
    assert_eq!(r.inbox_cards().len(), 1);
    let batch = r.next_batch();
    assert_eq!(batch[1].data, json!({ "position": "a0", "inbox": true }));
}

#[test]
fn purges_a_board_with_its_pending_operations() {
    let mut r = replica();
    r.upsert("checklist", json!({ "id": "k1", "card_id": "c1", "title": "Pasos", "position": "a0" }), true);
    r.upsert("checklist_item", json!({ "id": "i1", "checklist_id": "k1", "text": "Uno", "position": "a0" }), true);
    r.create_card(&Place::List("l1".into()), "Sin enviar", None);
    r.create_card(&Place::Inbox, "De la bandeja", None);
    let mut purge = change("board", "b1", json!({}));
    purge.op = ChangeOp::Purge;
    r.apply_change(purge);
    assert!(r.boards.is_empty() && r.lists.is_empty() && r.checklists.is_empty() && r.items.is_empty());
    assert_eq!(r.cards.len(), 1, "solo queda la tarjeta de la bandeja");
    assert_eq!(r.pending_count(), 1);
    assert!(r.take_changes().purged.contains("b1"));
}

#[test]
fn purges_a_workspace_with_its_boards_and_nothing_else() {
    let mut r = replica();
    r.upsert("workspace", json!({ "id": "w1", "name": "Equipo", "my_role": "admin", "version": 1 }), true);
    r.upsert("workspace", json!({ "id": "w2", "name": "Otro", "my_role": "member", "version": 1 }), true);
    r.upsert("board", json!({ "id": "b2", "workspace_id": "w2", "name": "Ajeno", "version": 1 }), true);
    r.create_card(&Place::List("l1".into()), "Sin enviar", None);
    r.take_changes();

    r.purge_workspace("w1");
    assert!(!r.workspaces.contains_key("w1") && r.workspaces.contains_key("w2"));
    assert_eq!(r.boards.keys().collect::<Vec<_>>(), vec!["b2"]);
    assert!(r.lists.is_empty() && r.cards.is_empty());
    assert_eq!(r.pending_count(), 0, "las operaciones contra el espacio borrado se descartan");
    let changes = r.take_changes();
    assert!(changes.structure && changes.purged.contains("b1"));
}

#[test]
fn replaces_board_content_but_keeps_pending_creations() {
    let mut r = replica();
    let offline = r.create_card(&Place::List("l1".into()), "Sin conexión", None);
    let snapshot: BoardBootstrap = serde_json::from_value(json!({
        "board": board_json("b1", 5),
        "members": [{ "id": "u1", "name": "Ana", "username": "ana", "avatar_url": null, "role": "admin", "joined_at": null }],
        "lists": [{ "id": "l1", "board_id": "b1", "name": "Por hacer", "position": "a0", "version": 1 }],
        "labels": [],
        "cards": [card_json("c2", "l1", "Del servidor", 1)],
        "checklists": [],
        "checklist_items": []
    }))
    .unwrap();
    r.apply_board(snapshot);
    assert!(!r.cards.contains_key("c1"), "borrada en el servidor");
    assert!(!r.lists.contains_key("l2"));
    assert!(r.cards.contains_key("c2") && r.cards.contains_key(&offline));
    assert_eq!(r.members_of("b1")[0].user.name, "Ana");
    assert!(r.loaded_boards.contains("b1"));
}

#[test]
fn persists_replica_and_queue() {
    let store = Store::in_memory().unwrap();
    let mut r = Replica::open(store).unwrap();
    let bootstrap: Bootstrap = serde_json::from_value(json!({
        "cursor": 42,
        "me": { "id": "u1", "name": "Ana", "username": "ana", "email": "ana@example.org" },
        "workspaces": [{ "id": "w1", "name": "Casa", "version": 1 }],
        "workspace_members": [],
        "boards": [board_json("b1", 1)],
        "board_stars": [{ "board_id": "b1", "position": "a0" }],
        "card_watches": [],
        "card_reminders": [{ "card_id": "c9", "remind_at": "2027-01-01T08:00:00Z" }],
        "inbox": { "cards": [], "checklists": [], "checklist_items": [] }
    }))
    .unwrap();
    r.apply_bootstrap(bootstrap);
    r.create_card(&Place::Inbox, "Idea", None);
    r.set_comment_draft("c9", "Borrador");
    let store = r.store.take().unwrap();

    let reopened = Replica::open(store).unwrap();
    assert_eq!(reopened.reminder_of("c9"), Some("2027-01-01T08:00:00Z"));
    assert_eq!(reopened.comment_draft("c9").as_deref(), Some("Borrador"));
    assert_eq!(reopened.cursor, 42);
    assert_eq!(reopened.me.as_ref().unwrap().name, "Ana");
    assert_eq!(reopened.starred_boards()[0].id, "b1");
    assert_eq!(reopened.inbox_cards()[0].title, "Idea");
    assert_eq!(reopened.pending_count(), 1);
}

#[test]
fn edits_checklists_and_comments_locally() {
    let mut r = replica();
    let checklist = r.create_checklist("c1", "Pasos");
    let item = r.create_item(&checklist, "Uno");
    r.update_item(&item, None, Some(true));
    assert!(r.items[&item].checked && r.items[&item].checked_at.is_some());

    r.set_comments("c1", vec![]);
    let comment = r.create_comment("c1", "Hola");
    r.react(&comment, "👍", true);
    let comments = r.comments_of("c1").unwrap();
    assert_eq!(comments[0].reactions[0].count, 1);
    r.delete_comment(&comment);
    assert!(r.comments_of("c1").unwrap().is_empty());

    let label = r.create_label("b1", "green", Some("Urgente"));
    r.toggle_label("c1", &label, true);
    assert_eq!(r.cards["c1"].label_ids, vec![label.clone()]);
    r.delete_label(&label);
    assert!(r.cards["c1"].label_ids.is_empty());
}

#[test]
fn stars_and_unstars_boards() {
    let mut r = replica();
    r.remove("board_star", "b1", None);
    assert!(!r.boards["b1"].starred);
    r.star("b1", true);
    assert!(r.boards["b1"].starred);
    assert_eq!(r.starred_boards().len(), 1);
    let batch = r.next_batch();
    assert_eq!(batch[0].kind, "board.star");
    assert_eq!(batch[0].data, json!({ "position": "a0" }));
    // Una plantilla destacada no sale entre los tableros destacados (va en su grupo)
    assert_eq!(r.starred_non_templates().len(), 1);
    r.upsert(
        "board",
        json!({ "id": "b1", "workspace_id": "w1", "name": "Tablero", "is_template": true, "version": 9 }),
        false,
    );
    assert!(r.starred_non_templates().is_empty());
}

#[test]
fn accepts_nulls_for_flags_and_lists() {
    let mut r = replica();
    r.apply_change(change(
        "board",
        "b1",
        json!({ "id": "b1", "workspace_id": "w1", "name": "Otro", "starred": null, "is_template": null, "version": 3 }),
    ));
    assert_eq!(r.boards["b1"].name, "Otro");
    assert!(r.boards["b1"].starred, "un null no borra el valor propio de quien mira");
    r.apply_change(change(
        "card",
        "c1",
        json!({ "id": "c1", "title": "T", "position": "a0", "label_ids": null, "version": 9 }),
    ));
    assert!(r.cards["c1"].label_ids.is_empty());
}

#[test]
fn reset_clears_the_saved_data_for_other_connections() {
    let dir = std::env::temp_dir().join(format!("aediles-reset-{}", crate::new_id()));
    let path = dir.join("replica.db");
    let mut r = Replica::open(Store::open(&path).unwrap()).unwrap();
    let bootstrap: Bootstrap = serde_json::from_value(json!({
        "cursor": 7,
        "me": { "id": "u1", "name": "Ana", "username": "ana", "email": "ana@example.org" },
        "boards": [board_json("b1", 1)],
        "inbox": { "cards": [], "checklists": [], "checklist_items": [] }
    }))
    .unwrap();
    r.apply_bootstrap(bootstrap);
    let snapshot: BoardBootstrap = serde_json::from_value(json!({
        "board": board_json("b1", 2),
        "lists": [{ "id": "l1", "board_id": "b1", "name": "L", "position": "a0", "version": 1 }],
        "cards": [card_json("c1", "l1", "T", 1)]
    }))
    .unwrap();
    r.apply_board(snapshot);
    r.set_notifications(vec![json!({ "id": "n1", "type": "card_comment" })]);
    r.create_card(&Place::Inbox, "Idea", None);

    // Otra conexión ve los datos guardados…
    let other = rusqlite::Connection::open(&path).unwrap();
    let count = |c: &rusqlite::Connection| {
        c.query_row("SELECT count(*) FROM entities", [], |row| row.get::<_, i64>(0)).unwrap()
    };
    assert!(count(&other) > 0);
    // …y tras cerrar sesión ya no queda nada
    r.reset();
    assert_eq!(count(&other), 0);
    let ops: i64 = other.query_row("SELECT count(*) FROM ops", [], |row| row.get(0)).unwrap();
    assert_eq!(ops, 0);
    // Windows no borra un fichero que siga abierto
    drop((r, other));
    std::fs::remove_dir_all(dir).unwrap();
}

// ---- Campos personalizados, plantillas y espejos (docs/personalizacion.md) ----

fn option(id: &str, name: &str) -> FieldOption {
    FieldOption { id: id.into(), name: name.into(), color: None }
}

#[test]
fn creates_fields_and_sets_values() {
    let mut r = replica();
    let field = r.create_field("b1", "Prioridad", "list", vec![option("o1", "Alta"), option("o2", "Baja")], true, None);
    let hours = r.create_field("b1", "Horas", "number", vec![option("x", "ignorada")], false, None);
    assert_eq!(r.fields_of("b1").iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["Prioridad", "Horas"]);
    // Solo las listas llevan opciones a la API
    let batch = r.next_batch();
    assert_eq!(batch[0].data["options"][1]["name"], "Baja");
    assert!(batch[1].data.get("options").is_none());

    r.set_field_value("c1", &field, Some(json!("o1")));
    r.set_field_value("c1", &hours, Some(json!(2.5)));
    r.set_field_value("c1", &hours, None);
    assert_eq!(r.cards["c1"].custom_fields.len(), 1);
    assert_eq!(r.cards["c1"].field_value(&field), Some(&json!("o1")));
    let op = r.next_batch().pop().unwrap();
    assert_eq!((op.kind.as_str(), op.entity_id.as_deref()), ("card.field", Some("c1")));
    assert_eq!(op.data, json!({ "field_id": hours, "value": null }));

    // Quitar la opción elegida o el campo borra los valores
    r.update_field(&field, FieldPatch { options: Some(vec![option("o2", "Baja")]), ..FieldPatch::default() });
    assert!(r.cards["c1"].custom_fields.is_empty());
    r.set_field_value("c1", &field, Some(json!("o2")));
    r.delete_field(&field);
    assert!(r.cards["c1"].custom_fields.is_empty());
    assert!(r.fields_of("b1").iter().all(|f| f.id != field));
}

#[test]
fn moving_to_another_board_drops_labels_and_values() {
    let mut r = replica();
    r.upsert("board", board_json("b2", 1), true);
    r.upsert("list", json!({ "id": "l9", "board_id": "b2", "name": "Otra", "position": "a0", "version": 1 }), true);
    let field = r.create_field("b1", "Notas", "text", Vec::new(), false, None);
    r.set_field_value("c1", &field, Some(json!("hola")));
    r.move_card("c1", &Place::List("l9".into()), "a0");
    assert!(r.cards["c1"].custom_fields.is_empty());
}

#[test]
fn copies_cards_keeping_what_is_asked() {
    let mut r = replica();
    r.upsert(
        "card",
        json!({
            "id": "t1", "board_id": "b1", "list_id": "l1", "title": "Plantilla", "position": "a1", "is_template": true,
            "description": "Pasos", "due_at": "2026-12-20T10:00:00Z", "label_ids": ["lb1"], "member_ids": ["u1"],
            "completed_at": "2026-12-01T00:00:00Z", "cover": { "attachment_id": "x" },
            "custom_fields": [{ "field_id": "f1", "value": "hola" }], "version": 1,
        }),
        true,
    );
    let keep = CopyKeep { members: false, ..CopyKeep::default() };
    let id = r.copy_card("t1", &Place::List("l2".into()), "Alta de Ana", keep, None).unwrap();
    let copy = &r.cards[&id];
    assert_eq!((copy.title.as_str(), copy.list_id.as_deref(), copy.is_template), ("Alta de Ana", Some("l2"), false));
    assert_eq!((copy.description.as_deref(), copy.due_at.as_deref()), (Some("Pasos"), Some("2026-12-20T10:00:00Z")));
    assert!(copy.completed_at.is_none() && copy.cover.is_none() && copy.member_ids.is_empty());
    assert_eq!(copy.label_ids, ["lb1"]);
    assert_eq!(copy.custom_fields.len(), 1);
    let op = r.next_batch().pop().unwrap();
    assert_eq!(op.kind, "card.copy");
    assert_eq!(op.data["source_id"], "t1");
    assert_eq!(op.data["list_id"], "l2");
    assert_eq!(op.data["keep"], json!(["checklists", "labels", "custom_fields"]));

    // A la bandeja: nada que sea del tablero; si el servidor la rechaza, desaparece
    let inbox = r.copy_card("t1", &Place::Inbox, "Mía", CopyKeep::default(), None).unwrap();
    assert!(r.cards[&inbox].inbox && r.cards[&inbox].label_ids.is_empty() && r.cards[&inbox].custom_fields.is_empty());
    let sent = r.next_batch();
    let results: Vec<OpResult> = sent.iter().map(|op| rejected(op, None)).collect();
    r.settle(&sent, results);
    assert!(!r.cards.contains_key(&inbox) && !r.cards.contains_key(&id));
}

#[test]
fn mirrors_point_to_the_original_and_go_with_it() {
    let mut r = replica();
    let mirror = r.mirror_card("c1", "l2", None).unwrap();
    assert_eq!(r.cards[&mirror].mirror_of_id.as_deref(), Some("c1"));
    assert_eq!(r.cards[&mirror].title, "");
    assert_eq!(r.mirror_original(&r.cards[&mirror].clone()).map(|c| c.title.as_str()), Some("Primera"));
    // La espejo de una espejo apunta a la original
    let again = r.mirror_card(&mirror, "l1", None).unwrap();
    assert_eq!(r.cards[&again].mirror_of_id.as_deref(), Some("c1"));
    // Sin la original (archivada o sin acceso) no hay nada que mostrar
    r.archive_card("c1", true);
    assert!(r.mirror_original(&r.cards[&mirror].clone()).is_none());
    r.archive_card("c1", false);
    r.delete_card("c1");
    assert!(!r.cards.contains_key(&mirror) && !r.cards.contains_key(&again));
}

#[test]
fn board_templates_and_fields_come_with_the_board() {
    let mut r = replica();
    r.upsert(
        "board",
        json!({ "id": "b3", "workspace_id": "w1", "name": "Alta", "is_template": true, "version": 1 }),
        true,
    );
    r.upsert(
        "board",
        json!({ "id": "b4", "workspace_id": "w1", "name": "Cerrada", "is_template": true, "closed_at": "2026-12-01T00:00:00Z", "version": 1 }),
        true,
    );
    assert_eq!(r.board_templates().iter().map(|b| b.id.as_str()).collect::<Vec<_>>(), ["b3"]);
    // Los tableros del espacio y sus plantillas van por separado
    let (boards, templates) = r.workspace_boards("w1");
    assert!(boards.iter().all(|b| !b.is_template) && boards.iter().any(|b| b.id == "b1"));
    assert_eq!(templates.iter().map(|b| b.id.as_str()).collect::<Vec<_>>(), ["b3"]);
    r.upsert(
        "custom_field",
        json!({ "id": "f-old", "board_id": "b1", "name": "Vieja", "type": "text", "position": "a0", "version": 1 }),
        true,
    );
    let data: BoardBootstrap = serde_json::from_value(json!({
        "board": board_json("b1", 2),
        "custom_fields": [{ "id": "f1", "board_id": "b1", "name": "Nueva", "type": "checkbox", "position": "a0", "version": 1 }],
    }))
    .unwrap();
    r.apply_board(data);
    assert_eq!(r.fields_of("b1").iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["Nueva"]);
    r.purge_board("b1");
    assert!(r.custom_fields.is_empty());
}

/// Tarjeta «c1» con una checklist y un elemento asignado a un miembro del tablero.
fn replica_with_item() -> Replica {
    let mut r = replica();
    r.upsert(
        "card",
        json!({ "id": "c2", "board_id": "b1", "list_id": "l1", "title": "Segunda", "position": "a1", "version": 1 }),
        true,
    );
    r.upsert(
        "checklist",
        json!({ "id": "k1", "card_id": "c1", "title": "Pasos", "position": "a0", "version": 1 }),
        true,
    );
    r.upsert(
        "checklist_item",
        json!({ "id": "i1", "checklist_id": "k1", "text": "Merece tarjeta", "position": "a0",
                "due_at": "2026-12-24T10:00:00Z", "assignee_id": "u1", "version": 1 }),
        true,
    );
    r.board_members.insert(
        "b1:u1".into(),
        crate::model::BoardMember {
            board_id: "b1".into(),
            user: crate::model::UserSummary {
                id: "u1".into(),
                name: "Ana".into(),
                username: "ana".into(),
                avatar_url: None,
            },
            role: "member".into(),
            joined_at: None,
        },
    );
    r.take_changes();
    r
}

#[test]
fn converts_a_checklist_item_into_a_card_behind_its_own() {
    let mut r = replica_with_item();
    let id = r.convert_item("i1", "l1").unwrap();

    let titles: Vec<String> = r.cards_of_list("l1").into_iter().map(|c| c.title).collect();
    assert_eq!(titles, ["Primera", "Merece tarjeta", "Segunda"]);
    assert_eq!(r.cards[&id].due_at.as_deref(), Some("2026-12-24T10:00:00Z"));
    assert_eq!(r.cards[&id].member_ids, ["u1"]);
    assert!(!r.items.contains_key("i1"));
    assert!(r.card_unsent(&id));

    let batch = r.next_batch();
    assert_eq!(batch[0].kind, "checklist_item.convert");
    assert_eq!(batch[0].entity_id.as_deref(), Some("i1"));
    assert_eq!(batch[0].data["card_id"], json!(id));
    assert_eq!(batch[0].data["list_id"], json!("l1"));
    // La respuesta trae la tarjeta (o nada): nunca se toma por el elemento
    let mut card = card_json(&id, "l1", "Merece tarjeta", 2);
    card["position"] = r.cards[&id].position.clone().into();
    r.settle(&batch, vec![applied(&batch[0], Some(card))]);
    assert_eq!(r.cards[&id].version, 2);
    assert!(!r.items.contains_key("i1") && !r.items.contains_key(&id));
    assert!(!r.card_unsent(&id));
}

#[test]
fn converting_to_another_list_goes_to_the_end_and_a_rejection_undoes_it() {
    let mut r = replica_with_item();
    let id = r.convert_item("i1", "l2").unwrap();
    assert_eq!(r.cards[&id].list_id.as_deref(), Some("l2"));

    let batch = r.next_batch();
    let item = r.snapshot("checklist_item", "i1");
    assert!(item.is_none());
    let notices = r.settle(&batch, vec![rejected(&batch[0], None)]);
    assert_eq!(notices.len(), 1);
    assert!(!r.cards.contains_key(&id));
    assert_eq!(r.items["i1"].text, "Merece tarjeta");
}

// ---- Dependencias (docs/personalizacion.md#dependencias) -------------------------------------

/// Tres tarjetas del mismo tablero: c1, c2 y c3.
fn replica_with_three() -> Replica {
    let mut r = replica();
    r.upsert("card", card_json("c2", "l1", "Segunda", 1), true);
    r.upsert("card", card_json("c3", "l1", "Tercera", 1), true);
    r.take_changes();
    r
}

#[test]
fn blocks_a_card_in_both_cards_and_follows_the_blocker_state() {
    let mut r = replica_with_three();
    r.block_card("c2", "c1", true).unwrap();
    assert_eq!(r.cards["c2"].blocked_by, [Blocker { id: "c1".into(), done: false }]);
    assert_eq!(r.cards["c1"].blocks, ["c2"]);
    assert!(r.is_blocked(&r.cards["c2"].clone()));
    let batch = r.next_batch();
    assert_eq!(batch[0].kind, "card.block");
    assert_eq!(batch[0].entity_id.as_deref(), Some("c2"));
    assert_eq!(batch[0].data, json!({ "blocked_by_id": "c1", "blocked": true }));

    // Al completar la que bloquea (también sin conexión) deja de estar bloqueada
    r.complete_card("c1", true);
    assert!(!r.is_blocked(&r.cards["c2"].clone()));
    r.complete_card("c1", false);
    assert!(r.is_blocked(&r.cards["c2"].clone()));
    // Una que no se ve cuenta lo que dijo el servidor
    r.patch::<Card>("card", "c3", json!({ "blocked_by": [{ "id": "fuera", "done": true }] }));
    assert!(!r.is_blocked(&r.cards["c3"].clone()));

    r.block_card("c2", "c1", false).unwrap();
    assert!(r.cards["c2"].blocked_by.is_empty() && r.cards["c1"].blocks.is_empty());
}

#[test]
fn refuses_cycles_itself_and_cards_outside_a_board() {
    let mut r = replica_with_three();
    r.block_card("c2", "c1", true).unwrap();
    r.block_card("c3", "c2", true).unwrap();
    assert!(r.depends_on("c3", "c1"));
    assert_eq!(r.block_card("c1", "c3", true), Err(BlockError::Cycle));
    assert_eq!(r.block_card("c1", "c2", true), Err(BlockError::Cycle));
    assert_eq!(r.block_card("c1", "c1", true), Err(BlockError::NotOnBoard));
    r.upsert("card", json!({ "id": "i1", "inbox": true, "title": "Idea", "position": "a0", "version": 1 }), true);
    assert_eq!(r.block_card("c1", "i1", true), Err(BlockError::NotOnBoard));
    assert_eq!(r.block_card("c1", "nada", true), Err(BlockError::Unavailable));
    // Repetir no encola nada
    let queued = r.next_batch().len();
    r.block_card("c2", "c1", true).unwrap();
    assert_eq!(r.next_batch().len(), queued);
}

#[test]
fn a_rejected_block_is_undone_in_both_cards() {
    let mut r = replica_with_three();
    r.block_card("c2", "c1", true).unwrap();
    let batch = r.next_batch();
    let notices = r.settle(&batch, vec![rejected(&batch[0], None)]);
    assert_eq!(notices.len(), 1);
    assert!(r.cards["c2"].blocked_by.is_empty());
    assert!(r.cards["c1"].blocks.is_empty());
}

/// Portadas con imagen (docs/personalizacion.md#portadas-con-imagen): se eligen por la cola,
/// también sin conexión, y la caché sabe qué adjuntos siguen siendo portada.
#[test]
fn sets_image_covers_offline_and_lists_them() {
    let attachment = "01a28329-b1bb-72d9-b9ff-a571d0507294";
    let mut r = replica();
    r.update_card(
        "c1",
        CardPatch { cover: Some(Some(json!({ "attachment_id": attachment, "size": "full" }))), ..CardPatch::default() },
    );
    let card = &r.cards["c1"];
    assert_eq!(card.cover_attachment(), Some(attachment));
    assert!(card.cover_full());
    assert_eq!(card.cover_color(), None);
    assert_eq!(r.cover_attachments(), HashSet::from([attachment.to_owned()]));

    let batch = r.next_batch();
    assert_eq!(batch[0].kind, "card.update");
    assert_eq!(batch[0].data, json!({ "cover": { "attachment_id": attachment, "size": "full" } }));

    // Quitarla
    r.update_card("c1", CardPatch { cover: Some(None), ..CardPatch::default() });
    assert_eq!(r.cards["c1"].cover_attachment(), None);
    assert!(r.cover_attachments().is_empty());
}

#[test]
fn ignores_cover_attachments_that_are_not_ids() {
    let mut r = replica();
    let mut card = card_json("c2", "l1", "Rara", 1);
    card["cover"] = json!({ "attachment_id": "../../etc/passwd", "size": "normal" });
    r.upsert("card", card, true);
    assert_eq!(r.cards["c2"].cover_attachment(), None);
    assert!(!r.cards["c2"].cover_full());
    assert!(r.cover_attachments().is_empty());
}

#[test]
fn sums_only_number_fields_and_sends_the_unit() {
    let mut r = replica();
    let hours = r.create_field("b1", "Horas", "number", Vec::new(), false, Some((true, Some("h".into()))));
    let notes = r.create_field("b1", "Notas", "text", Vec::new(), false, Some((true, Some("x".into()))));
    let batch = r.next_batch();
    assert_eq!((&batch[0].data["sum_in_lists"], &batch[0].data["unit"]), (&json!(true), &json!("h")));
    // Un campo de texto no se suma: ni se manda ni se guarda
    assert!(batch[1].data.get("sum_in_lists").is_none());
    assert!(r.custom_fields[&hours].sum_in_lists && !r.custom_fields[&notes].sum_in_lists);
    assert_eq!(r.custom_fields[&hours].unit.as_deref(), Some("h"));

    r.update_field(&hours, FieldPatch { sum_in_lists: Some(false), unit: Some(None), ..FieldPatch::default() });
    r.update_field(&notes, FieldPatch { sum_in_lists: Some(true), ..FieldPatch::default() });
    let ops = r.next_batch();
    let update = &ops[ops.len() - 2];
    assert_eq!(update.data, json!({ "sum_in_lists": false, "unit": null }));
    assert_eq!(ops[ops.len() - 1].data, json!({}));
    assert!(!r.custom_fields[&hours].sum_in_lists && r.custom_fields[&hours].unit.is_none());
}

#[test]
fn sets_list_limits_and_creates_lists_in_place() {
    let mut r = replica();
    r.set_list_limit("l1", Some(3));
    assert_eq!(r.lists["l1"].card_limit, Some(3));
    r.set_list_limit("l1", None);
    assert_eq!(r.lists["l1"].card_limit, None);
    let ops = r.next_batch();
    assert_eq!(ops[0].kind, "list.update");
    assert_eq!((&ops[0].data, &ops[1].data), (&json!({ "card_limit": 3 }), &json!({ "card_limit": null })));

    // Una copia de «Por hacer» justo detrás de ella
    let position = crate::fractional::position_between(Some("a0"), Some("a1"));
    let copy = r.create_list_at("b1", "Por hacer (copia)", Some(position), Some(5));
    assert_eq!(r.lists_of("b1").iter().map(|l| l.id.as_str()).collect::<Vec<_>>(), ["l1", copy.as_str(), "l2"]);
    assert_eq!(r.lists[&copy].card_limit, Some(5));
    assert_eq!(r.next_batch().last().unwrap().data["card_limit"], 5);
}

#[test]
fn sends_long_bulk_actions_in_batches() {
    let mut r = replica();
    // 250 tarjetas archivadas de una vez (como «Archivar todas»): lotes de BATCH_SIZE (< 200 de la API)
    for i in 0..250 {
        r.upsert("card", card_json(&format!("x{i}"), "l1", "Otra", 1), true);
    }
    for i in 0..250 {
        r.archive_card(&format!("x{i}"), true);
    }
    assert_eq!(r.pending_count(), 250);
    let mut sent = 0;
    while !r.next_batch().is_empty() {
        let batch = r.next_batch();
        assert!(batch.len() <= BATCH_SIZE && BATCH_SIZE <= 200);
        let results = batch.iter().map(|op| applied(op, None)).collect();
        r.settle(&batch, results);
        sent += batch.len();
    }
    assert_eq!(sent, 250);
    assert_eq!(r.pending_count(), 0);
}

// ---- Recordatorios, respuestas, comentarios fijados y borradores (tercera tanda) -------------

#[test]
fn keeps_my_card_reminders() {
    let mut r = replica();
    r.set_reminder("c1", Some("2027-01-07T08:00:00Z"));
    assert_eq!(r.reminder_of("c1"), Some("2027-01-07T08:00:00Z"));
    assert!(r.take_changes().cards.contains("c1"));
    let op = r.queue.back().unwrap().clone();
    assert_eq!(op.kind, "card.remind");
    assert_eq!(op.data, json!({ "remind_at": "2027-01-07T08:00:00Z" }));

    // Del servidor: entidad compuesta en el ámbito del usuario (cambio y borrado)
    r.upsert("card_reminder", json!({ "card_id": "c1", "remind_at": "2027-01-08T08:00:00Z" }), true);
    assert_eq!(r.reminder_of("c1"), Some("2027-01-08T08:00:00Z"));
    r.remove("card_reminder", "c1", None);
    assert_eq!(r.reminder_of("c1"), None);

    r.set_reminder("c1", Some("2027-02-01T08:00:00Z"));
    r.set_reminder("c1", None);
    assert_eq!(r.reminder_of("c1"), None);
    assert_eq!(r.queue.back().unwrap().data, json!({ "remind_at": null }));
}

#[test]
fn replies_hang_from_the_root_and_one_comment_is_pinned() {
    let mut r = replica();
    r.comments.entry("c1".into()).or_default();
    let root = r.create_comment("c1", "¿Lo revisas?");
    let reply = r.reply_comment("c1", "Sí", Some(&root));
    let nested = r.reply_comment("c1", "Y otra", Some(&reply));
    let comments = &r.comments["c1"];
    assert_eq!(comments[&reply].parent_id.as_deref(), Some(root.as_str()));
    assert_eq!(comments[&nested].parent_id.as_deref(), Some(root.as_str()));
    assert_eq!(r.queue.back().unwrap().data["parent_id"], json!(root));

    r.pin_comment(&root, true);
    r.pin_comment(&reply, true);
    let pinned: Vec<&str> = r.comments["c1"].values().filter(|c| c.is_pinned()).map(|c| c.id.as_str()).collect();
    assert_eq!(pinned, vec![reply.as_str()]);
    assert_eq!(r.queue.back().unwrap().kind, "comment.pin");
    r.pin_comment(&reply, false);
    assert!(r.comments["c1"].values().all(|c| !c.is_pinned()));
}

#[test]
fn keeps_comment_drafts_until_cleared() {
    let mut r = replica();
    assert_eq!(r.comment_draft("c1"), None);
    r.set_comment_draft("c1", "A medio escribir");
    assert_eq!(r.comment_draft("c1").as_deref(), Some("A medio escribir"));
    r.set_comment_draft("c1", "   ");
    assert_eq!(r.comment_draft("c1"), None);
}

#[test]
fn offers_blockers_from_every_board_or_from_one() {
    let mut r = replica_with_three();
    for (id, name) in [("b2", "Obra"), ("b3", "Cerrado")] {
        let mut board = board_json(id, 1);
        board["name"] = json!(name);
        if id == "b3" {
            board["closed_at"] = json!("2026-12-01T00:00:00Z");
        }
        r.upsert("board", board, true);
        r.upsert("list", json!({ "id": format!("l-{id}"), "board_id": id, "name": "Lista", "position": "a0" }), true);
        let mut card = card_json(&format!("c-{id}"), &format!("l-{id}"), "Ácido", 1);
        card["board_id"] = json!(id);
        r.upsert("card", card, true);
    }
    let ids = |query: &str, board: Option<&str>| -> Vec<String> {
        r.blocker_candidates("c1", query, board).into_iter().map(|c| c.id.clone()).collect()
    };
    let all = ids("", None);
    assert_eq!(all.len(), 3, "las otras dos de su tablero y la del otro abierto: {all:?}");
    assert_eq!(all[2], "c-b2", "primero las de su tablero");
    assert_eq!(ids("", Some("b2")), ["c-b2"]);
    assert_eq!(ids("acido", Some("b2")), ["c-b2"]);
    assert!(ids("acido", Some("b1")).is_empty());
    assert!(ids("", Some("b1")).iter().all(|id| id == "c2" || id == "c3"));
    assert!(!r.open_boards().iter().any(|b| b.id == "b3"));
}

#[test]
fn keeps_blocked_people_and_the_terms_with_the_profile() {
    let mut r = replica();
    // Sin perfil no hay a quién anotárselo
    r.set_blocked("u2", true);
    assert!(!r.has_blocked("u2"));
    let me: Me =
        serde_json::from_value(json!({ "id": "u1", "name": "Ana", "username": "ana", "email": "ana@x.test" })).unwrap();
    r.set_me(me);
    r.take_changes();

    r.set_blocked("u2", true);
    assert!(r.has_blocked("u2") && !r.has_blocked("u3"));
    // Cambia el perfil: quien muestra comentarios los vuelve a pintar
    assert!(r.take_changes().structure);
    // Bloquear dos veces no duplica ni avisa
    r.set_blocked("u2", true);
    assert_eq!(r.me.as_ref().unwrap().blocked_user_ids, ["u2"]);
    assert!(r.take_changes().is_empty());
    r.set_blocked("u2", false);
    assert!(!r.has_blocked("u2"));
    // La lista del servidor manda (bloqueos hechos desde otro dispositivo)
    r.set_blocked_users(vec!["u3".into(), "u4".into()]);
    assert!(r.has_blocked("u3") && r.has_blocked("u4"));

    assert_eq!(r.me.as_ref().unwrap().terms_accepted, None);
    r.set_terms_accepted(false);
    assert_eq!(r.me.as_ref().unwrap().terms_accepted, Some(false));
    r.take_changes();
    r.set_terms_accepted(false);
    assert!(r.take_changes().is_empty());
    r.set_terms_accepted(true);
    assert_eq!(r.me.as_ref().unwrap().terms_accepted, Some(true));
    // Aceptar los términos no toca los bloqueos
    assert!(r.has_blocked("u3"));
}

#[test]
fn descartar_avisos_los_quita_y_se_pueden_reponer() {
    let mut r = Replica::default();
    r.set_notifications(vec![
        json!({ "id": "n1", "type": "card_comment" }),
        json!({ "id": "n2", "type": "card_assigned" }),
        json!({ "id": "n3", "type": "card_mention" }),
    ]);

    // Uno solo
    let removed = r.dismiss_notifications(Some("n2"));
    assert_eq!(removed.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(), ["n2"]);
    assert!(!r.notifications.contains_key("n2"));
    assert_eq!(r.notifications.len(), 2);
    assert!(r.take_changes().notifications);

    // Uno que no existe no cambia nada
    assert!(r.dismiss_notifications(Some("n9")).is_empty());
    assert_eq!(r.notifications.len(), 2);

    // Todos, y vuelven si el servidor no los descartó
    let removed = r.dismiss_notifications(None);
    assert_eq!(removed.len(), 2);
    assert!(r.notifications.is_empty());
    r.restore_notifications(removed);
    assert_eq!(r.notifications.len(), 2);
    assert!(r.notifications.contains_key("n1") && r.notifications.contains_key("n3"));
}
