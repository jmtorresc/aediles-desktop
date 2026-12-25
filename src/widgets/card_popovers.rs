//! Ventanas emergentes de la tarjeta: etiquetas, fechas, miembros, checklist y portada.
//! Se rellenan al abrirse, con el estado actual de la réplica.

use std::rc::Rc;

use adw::prelude::*;
use aediles_core::model::{Attachment, Card, Label};
use gettextrs::gettext;
use gtk::glib;

use crate::i18n::{color_name, fill, parse_time};
use crate::runtime::run;
use crate::session::Session;
use crate::widgets::common::{LABEL_COLORS, avatar, label_class, label_name, label_pill};

fn clear(container: &gtk::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

fn popover_box() -> gtk::Box {
    gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(6)
        .margin_end(6)
        .width_request(280)
        .build()
}

// ---- Etiquetas --------------------------------------------------------------------------

/// Etiquetas del tablero con su casilla, y editor para crear o cambiar una.
pub fn labels(session: &Session, card_id: &str) -> gtk::Popover {
    let popover = gtk::Popover::new();
    let stack =
        gtk::Stack::builder().transition_type(gtk::StackTransitionType::SlideLeftRight).vhomogeneous(false).build();
    let list = popover_box();
    let editor = popover_box();
    stack.add_named(&list, Some("list"));
    stack.add_named(&editor, Some("editor"));
    popover.set_child(Some(&stack));

    // Con referencias débiles: los botones del contenido guardan este estado, y con las fuertes
    // el contenido se sujetaría a sí mismo y no se liberaría al cerrar la tarjeta
    let state = Rc::new((session.clone(), card_id.to_owned(), list.downgrade(), editor.downgrade(), stack.downgrade()));
    let refresh = {
        let state = state.clone();
        move || fill_labels(&state)
    };
    popover.connect_show(move |_| refresh());
    popover
}

type LabelsState = (Session, String, glib::WeakRef<gtk::Box>, glib::WeakRef<gtk::Box>, glib::WeakRef<gtk::Stack>);

fn fill_labels(state: &Rc<LabelsState>) {
    let (session, card_id, list, _, stack) = &**state;
    let (Some(list), Some(stack)) = (list.upgrade(), stack.upgrade()) else { return };
    clear(&list);
    stack.set_visible_child_name("list");
    let (labels, attached, show_names) = {
        let r = session.replica();
        let Some(card) = r.cards.get(card_id) else { return };
        let Some(board) = card.board_id.clone() else { return };
        (r.labels_of(&board), card.label_ids.clone(), r.me.as_ref().is_some_and(|m| m.colorblind_mode))
    };
    let heading = gtk::Label::builder().label(gettext("Labels")).css_classes(["heading"]).margin_bottom(6).build();
    list.append(&heading);
    for label in labels {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let check = gtk::CheckButton::builder().active(attached.contains(&label.id)).build();
        let pill = label_pill(&label, true);
        pill.set_hexpand(true);
        pill.set_halign(gtk::Align::Fill);
        pill.set_xalign(0.0);
        check.set_child(Some(&pill));
        check.set_hexpand(true);
        check.update_property(&[gtk::accessible::Property::Label(&label_name(&label))]);
        let _ = show_names;
        let (s, id) = (session.clone(), card_id.clone());
        let label_id = label.id.clone();
        check.connect_toggled(move |check| {
            let attached = check.is_active();
            s.apply(|r| r.toggle_label(&id, &label_id, attached));
        });
        let edit = gtk::Button::builder()
            .icon_name("document-edit-symbolic")
            .tooltip_text(gettext("Edit Label"))
            .css_classes(["flat"])
            .build();
        let state_edit = state.clone();
        edit.connect_clicked(move |_| edit_label(&state_edit, Some(label.clone())));
        row.append(&check);
        row.append(&edit);
        list.append(&row);
    }
    let create = gtk::Button::with_label(&gettext("Create a Label…"));
    create.set_margin_top(6);
    let state_new = state.clone();
    create.connect_clicked(move |_| edit_label(&state_new, None));
    list.append(&create);
}

fn edit_label(state: &Rc<LabelsState>, label: Option<Label>) {
    let (session, card_id, _, editor, stack) = &**state;
    let (Some(editor), Some(stack)) = (editor.upgrade(), stack.upgrade()) else { return };
    clear(&editor);
    let heading = gtk::Label::builder()
        .label(if label.is_some() { gettext("Edit Label") } else { gettext("New Label") })
        .css_classes(["heading"])
        .build();
    let name = gtk::Entry::builder()
        .placeholder_text(gettext("Name (optional)"))
        .text(label.as_ref().and_then(|l| l.name.clone()).unwrap_or_default())
        .max_length(100)
        .build();
    name.update_property(&[gtk::accessible::Property::Label(&gettext("Label name"))]);
    let grid = gtk::FlowBox::builder()
        .max_children_per_line(5)
        .min_children_per_line(5)
        .selection_mode(gtk::SelectionMode::None)
        .row_spacing(6)
        .column_spacing(6)
        .build();
    let selected =
        Rc::new(std::cell::RefCell::new(label.as_ref().map_or_else(|| "green".to_owned(), |l| l.color.clone())));
    let mut group: Option<gtk::ToggleButton> = None;
    for color in LABEL_COLORS {
        let swatch = gtk::ToggleButton::builder().tooltip_text(color_name(color)).build();
        swatch.add_css_class("label-swatch");
        swatch.add_css_class(&label_class(color));
        swatch.update_property(&[gtk::accessible::Property::Label(&color_name(color))]);
        swatch.set_active(*selected.borrow() == color);
        if let Some(first) = &group {
            swatch.set_group(Some(first));
        } else {
            group = Some(swatch.clone());
        }
        let selected = selected.clone();
        swatch.connect_toggled(move |s| {
            if s.is_active() {
                *selected.borrow_mut() = color.to_owned();
            }
        });
        grid.insert(&swatch, -1);
    }
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    buttons.set_margin_top(6);
    let back = gtk::Button::with_label(&gettext("Back"));
    let save = gtk::Button::builder().label(gettext("Save")).css_classes(["suggested-action"]).hexpand(true).build();
    buttons.append(&back);
    if label.is_some() {
        let delete = gtk::Button::builder().label(gettext("Delete")).css_classes(["destructive-action"]).build();
        let (s, l) = (session.clone(), label.clone());
        let state_delete = state.clone();
        delete.connect_clicked(move |_| {
            if let Some(l) = &l {
                s.apply(|r| r.delete_label(&l.id));
            }
            fill_labels(&state_delete);
        });
        buttons.append(&delete);
    }
    buttons.append(&save);
    editor.append(&heading);
    editor.append(&name);
    editor.append(&grid);
    editor.append(&buttons);

    let state_back = state.clone();
    back.connect_clicked(move |_| fill_labels(&state_back));
    let (s, id, state_save) = (session.clone(), card_id.clone(), state.clone());
    // Débil: `submit` se conecta al propio campo
    let name_entry = name.downgrade();
    let submit = move || {
        let Some(name_entry) = name_entry.upgrade() else { return };
        let text = name_entry.text().trim().to_owned();
        let text = (!text.is_empty()).then_some(text);
        let color = selected.borrow().clone();
        match &label {
            Some(l) => s.apply(|r| r.update_label(&l.id, Some(text.as_deref()), Some(&color))),
            None => {
                let board = s.replica().cards.get(&id).and_then(|c| c.board_id.clone());
                if let Some(board) = board {
                    let new = s.apply(|r| r.create_label(&board, &color, text.as_deref()));
                    s.apply(|r| r.toggle_label(&id, &new, true));
                }
            }
        }
        fill_labels(&state_save);
    };
    let submit = Rc::new(submit);
    let submit_clone = submit.clone();
    save.connect_clicked(move |_| submit_clone());
    name.connect_activate(move |_| submit());
    stack.set_visible_child_name("editor");
    name.grab_focus();
}

// ---- Fechas -----------------------------------------------------------------------------------

/// Minutos de antelación del recordatorio y su texto.
fn reminders() -> Vec<(Option<i64>, String)> {
    vec![
        (None, gettext("No reminder")),
        (Some(0), gettext("At the due time")),
        (Some(5), gettext("5 minutes before")),
        (Some(15), gettext("15 minutes before")),
        (Some(60), gettext("1 hour before")),
        (Some(1440), gettext("1 day before")),
        (Some(2880), gettext("2 days before")),
    ]
}

/// Fecha de vencimiento (día y hora) y recordatorio.
pub fn dates(session: &Session, card_id: &str) -> gtk::Popover {
    let popover = gtk::Popover::new();
    let content = popover_box();
    let heading = gtk::Label::builder().label(gettext("Due Date")).css_classes(["heading"]).build();
    let calendar = gtk::Calendar::new();
    let time_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let hour = gtk::SpinButton::with_range(0.0, 23.0, 1.0);
    let minute = gtk::SpinButton::with_range(0.0, 59.0, 5.0);
    hour.set_wrap(true);
    minute.set_wrap(true);
    hour.update_property(&[gtk::accessible::Property::Label(&gettext("Hour"))]);
    minute.update_property(&[gtk::accessible::Property::Label(&gettext("Minutes"))]);
    for spin in [&hour, &minute] {
        spin.set_orientation(gtk::Orientation::Horizontal);
        spin.connect_output(|spin| {
            spin.set_text(&format!("{:02}", spin.value() as i32));
            glib::Propagation::Stop
        });
    }
    let time_label = gtk::Label::builder().label(gettext("Time")).hexpand(true).xalign(0.0).build();
    time_row.append(&time_label);
    time_row.append(&hour);
    time_row.append(&gtk::Label::new(Some(":")));
    time_row.append(&minute);
    let options = reminders();
    let names: Vec<&str> = options.iter().map(|(_, n)| n.as_str()).collect();
    let reminder = gtk::DropDown::from_strings(&names);
    reminder.update_property(&[gtk::accessible::Property::Label(&gettext("Reminder"))]);
    let reminder_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    reminder_row.append(&gtk::Label::builder().label(gettext("Reminder")).hexpand(true).xalign(0.0).build());
    reminder_row.append(&reminder);
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    buttons.set_margin_top(6);
    let remove = gtk::Button::with_label(&gettext("Remove"));
    let save = gtk::Button::builder().label(gettext("Save")).css_classes(["suggested-action"]).hexpand(true).build();
    buttons.append(&remove);
    buttons.append(&save);
    for widget in [
        heading.upcast_ref::<gtk::Widget>(),
        calendar.upcast_ref(),
        time_row.upcast_ref(),
        reminder_row.upcast_ref(),
        buttons.upcast_ref(),
    ] {
        content.append(widget);
    }
    popover.set_child(Some(&content));

    let (s, id) = (session.clone(), card_id.to_owned());
    let (c, h, m, rem) = (calendar.clone(), hour.clone(), minute.clone(), reminder.clone());
    let minutes: Vec<Option<i64>> = options.iter().map(|(m, _)| *m).collect();
    let minutes_show = minutes.clone();
    popover.connect_show(move |_| {
        let card = s.replica().cards.get(&id).cloned();
        let due = card.as_ref().and_then(|c| c.due_at.as_deref()).and_then(parse_time);
        let now = glib::DateTime::now_local().ok();
        let base = due.clone().or(now);
        if let Some(base) = &base {
            c.set_date(base);
        }
        h.set_value(due.as_ref().map_or(12.0, |d| f64::from(d.hour())));
        m.set_value(due.as_ref().map_or(0.0, |d| f64::from(d.minute())));
        let current = card.and_then(|c| c.due_reminder_minutes);
        let index = minutes_show.iter().position(|m| *m == current).unwrap_or(0);
        rem.set_selected(u32::try_from(index).unwrap_or(0));
    });

    let (s, id, p) = (session.clone(), card_id.to_owned(), popover.downgrade());
    save.connect_clicked(move |_| {
        let day = calendar.date();
        let Ok(local) = glib::DateTime::from_local(
            day.year(),
            day.month(),
            day.day_of_month(),
            hour.value() as i32,
            minute.value() as i32,
            0.0,
        ) else {
            return;
        };
        let Ok(utc) = local.to_utc() else { return };
        let Ok(iso) = utc.format_iso8601() else { return };
        let reminder_minutes = minutes.get(reminder.selected() as usize).copied().flatten();
        let patch = aediles_core::replica::CardPatch {
            due_at: Some(Some(iso.to_string())),
            due_reminder_minutes: Some(reminder_minutes),
            ..Default::default()
        };
        s.apply(|r| r.update_card(&id, patch));
        if let Some(p) = p.upgrade() {
            p.popdown();
        }
    });
    let (s, id, p) = (session.clone(), card_id.to_owned(), popover.downgrade());
    remove.connect_clicked(move |_| {
        let patch = aediles_core::replica::CardPatch {
            due_at: Some(None),
            due_reminder_minutes: Some(None),
            ..Default::default()
        };
        s.apply(|r| r.update_card(&id, patch));
        if let Some(p) = p.upgrade() {
            p.popdown();
        }
    });
    popover
}

// ---- Recordatorio personal (docs/personalizacion.md#recordatorios-personales) --------------------

/// Fecha local a ISO 8601 en UTC.
fn local_iso(date: &glib::DateTime) -> Option<String> {
    date.to_utc().ok()?.format_iso8601().ok().map(|s| s.to_string())
}

/// Hoy (o dentro de `days` días) a una hora.
fn day_at(days: i32, hour: i32) -> Option<glib::DateTime> {
    let now = glib::DateTime::now_local().ok()?;
    let day = now.add_days(days).ok()?;
    glib::DateTime::from_local(day.year(), day.month(), day.day_of_month(), hour, 0, 0.0).ok()
}

/// «Recordármelo»: un aviso solo para mí, sin cambiar el vencimiento ni avisar a nadie más.
/// Basta con ver la tarjeta.
pub fn my_reminder(session: &Session, card_id: &str) -> gtk::Popover {
    let popover = gtk::Popover::new();
    let content = popover_box();
    let heading = gtk::Label::builder().label(gettext("Remind Me")).css_classes(["heading"]).build();
    let note = gtk::Label::builder()
        .label(gettext("Only you get this reminder. The due date does not change."))
        .wrap(true)
        .max_width_chars(28)
        .xalign(0.0)
        .css_classes(["caption", "dimmed"])
        .build();
    content.append(&heading);
    content.append(&note);

    let set = {
        let (s, id, p) = (session.clone(), card_id.to_owned(), popover.downgrade());
        move |at: Option<glib::DateTime>| {
            let Some(iso) = at.as_ref().and_then(local_iso) else { return };
            s.apply(|r| r.set_reminder(&id, Some(&iso)));
            crate::window::toast(&fill(
                &gettext("You will be reminded {date}"),
                &[("date", &crate::i18n::due_label(&iso))],
            ));
            if let Some(p) = p.upgrade() {
                p.popdown();
            }
        }
    };
    let set = Rc::new(set);
    let quick = gtk::Box::new(gtk::Orientation::Vertical, 0);
    quick.add_css_class("linked");
    quick.set_orientation(gtk::Orientation::Vertical);
    type When = fn() -> Option<glib::DateTime>;
    let options: [(String, When); 4] = [
        (gettext("In an Hour"), || glib::DateTime::now_local().ok()?.add_hours(1).ok()),
        (gettext("This Evening"), || day_at(0, 18).filter(|d| glib::DateTime::now_local().is_ok_and(|n| d > &n))),
        (gettext("Tomorrow Morning"), || day_at(1, 9)),
        (gettext("Next Monday"), || {
            let now = glib::DateTime::now_local().ok()?;
            let ahead = 8 - now.day_of_week();
            day_at(ahead, 9)
        }),
    ];
    for (label, when) in options {
        if when().is_none() {
            continue;
        }
        let button = gtk::Button::builder().label(label).css_classes(["flat"]).build();
        if let Some(child) = button.child().and_downcast::<gtk::Label>() {
            child.set_xalign(0.0);
        }
        let set = set.clone();
        button.connect_clicked(move |_| set(when()));
        quick.append(&button);
    }
    content.append(&quick);

    let calendar = gtk::Calendar::new();
    let time_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let hour = gtk::SpinButton::with_range(0.0, 23.0, 1.0);
    let minute = gtk::SpinButton::with_range(0.0, 59.0, 5.0);
    hour.update_property(&[gtk::accessible::Property::Label(&gettext("Hour"))]);
    minute.update_property(&[gtk::accessible::Property::Label(&gettext("Minutes"))]);
    for spin in [&hour, &minute] {
        spin.set_wrap(true);
        spin.connect_output(|spin| {
            spin.set_text(&format!("{:02}", spin.value() as i32));
            glib::Propagation::Stop
        });
    }
    time_row.append(&gtk::Label::builder().label(gettext("Time")).hexpand(true).xalign(0.0).build());
    time_row.append(&hour);
    time_row.append(&gtk::Label::new(Some(":")));
    time_row.append(&minute);
    // «Guardar» va con la fecha elegida; «Quitar», fuera, solo si ya hay un recordatorio
    let save = gtk::Button::builder().label(gettext("Save")).css_classes(["suggested-action"]).margin_top(6).build();
    let remove = gtk::Button::builder()
        .label(gettext("Remove Reminder"))
        .css_classes(["destructive-action"])
        .margin_top(6)
        .build();
    let expander = gtk::Expander::builder().label(gettext("Choose a Date…")).build();
    // Sin esto, su nombre accesible sería el calendario entero
    expander.update_property(&[gtk::accessible::Property::Label(&gettext("Choose a Date…"))]);
    let custom = gtk::Box::new(gtk::Orientation::Vertical, 6);
    custom.append(&calendar);
    custom.append(&time_row);
    custom.append(&save);
    expander.set_child(Some(&custom));
    content.append(&expander);
    content.append(&remove);
    popover.set_child(Some(&content));

    let (s, id, c, h, m, r, e) = (
        session.clone(),
        card_id.to_owned(),
        calendar.clone(),
        hour.clone(),
        minute.clone(),
        remove.clone(),
        expander.clone(),
    );
    popover.connect_show(move |_| {
        let current = s.replica().reminder_of(&id).and_then(parse_time);
        let base = current.clone().or_else(|| day_at(1, 9));
        if let Some(base) = &base {
            c.set_date(base);
            h.set_value(f64::from(base.hour()));
            m.set_value(f64::from(base.minute()));
        }
        r.set_visible(current.is_some());
        e.set_expanded(current.is_some());
    });
    let set_custom = set.clone();
    save.connect_clicked(move |_| {
        let day = calendar.date();
        set_custom(
            glib::DateTime::from_local(
                day.year(),
                day.month(),
                day.day_of_month(),
                hour.value() as i32,
                minute.value() as i32,
                0.0,
            )
            .ok(),
        );
    });
    let (s, id, p) = (session.clone(), card_id.to_owned(), popover.downgrade());
    remove.connect_clicked(move |_| {
        s.apply(|r| r.set_reminder(&id, None));
        if let Some(p) = p.upgrade() {
            p.popdown();
        }
    });
    popover
}

// ---- Miembros ------------------------------------------------------------------------------------

pub fn members(session: &Session, card_id: &str) -> gtk::Popover {
    let popover = gtk::Popover::new();
    let content = popover_box();
    popover.set_child(Some(&content));
    let (s, id) = (session.clone(), card_id.to_owned());
    popover.connect_show(move |_| {
        clear(&content);
        content
            .append(&gtk::Label::builder().label(gettext("Members")).css_classes(["heading"]).margin_bottom(6).build());
        let (members, assigned) = {
            let r = s.replica();
            let Some(card) = r.cards.get(&id) else { return };
            let Some(board) = card.board_id.clone() else { return };
            (r.members_of(&board), card.member_ids.clone())
        };
        for member in members {
            let check = gtk::CheckButton::builder().active(assigned.contains(&member.user.id)).build();
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            row.append(&avatar(&s, &member.user, 24));
            row.append(&gtk::Label::new(Some(&member.user.name)));
            check.set_child(Some(&row));
            check.update_property(&[gtk::accessible::Property::Label(&member.user.name)]);
            let (s2, id2, user) = (s.clone(), id.clone(), member.user.id.clone());
            check.connect_toggled(move |check| {
                let attached = check.is_active();
                s2.apply(|r| r.toggle_member(&id2, &user, attached));
            });
            content.append(&check);
        }
    });
    popover
}

// ---- Checklist ----------------------------------------------------------------------------------

pub fn new_checklist(session: &Session, card_id: &str) -> gtk::Popover {
    let popover = gtk::Popover::new();
    let content = popover_box();
    let entry = gtk::Entry::builder().text(gettext("Checklist")).max_length(255).activates_default(true).build();
    entry.update_property(&[gtk::accessible::Property::Label(&gettext("Checklist title"))]);
    let add = gtk::Button::builder().label(gettext("Add")).css_classes(["suggested-action"]).build();
    content.append(&gtk::Label::builder().label(gettext("Add a Checklist")).css_classes(["heading"]).build());
    content.append(&entry);
    content.append(&add);
    popover.set_child(Some(&content));
    // El campo, débil: `submit` se conecta a él mismo y, con una referencia fuerte, no se liberaría
    let (s, id, e, p) = (session.clone(), card_id.to_owned(), entry.downgrade(), popover.downgrade());
    let submit = Rc::new(move || {
        let Some(e) = e.upgrade() else { return };
        let title = e.text().trim().to_owned();
        if title.is_empty() {
            return;
        }
        s.apply(|r| r.create_checklist(&id, &title));
        e.set_text(&gettext("Checklist"));
        if let Some(p) = p.upgrade() {
            p.popdown();
        }
    });
    let submit_clone = submit.clone();
    add.connect_clicked(move |_| submit_clone());
    entry.connect_activate(move |_| submit());
    let e = entry.clone();
    popover.connect_show(move |_| {
        e.grab_focus();
        e.select_region(0, -1);
    });
    popover
}

// ---- Portada ----------------------------------------------------------------------------------------

pub fn cover(session: &Session, card_id: &str) -> gtk::Popover {
    let popover = gtk::Popover::new();
    let content = popover_box();
    content.append(&gtk::Label::builder().label(gettext("Cover")).css_classes(["heading"]).build());
    let grid = gtk::FlowBox::builder()
        .max_children_per_line(5)
        .min_children_per_line(5)
        .selection_mode(gtk::SelectionMode::None)
        .row_spacing(6)
        .column_spacing(6)
        .build();
    for color in LABEL_COLORS {
        let swatch = gtk::Button::builder().tooltip_text(color_name(color)).build();
        swatch.add_css_class("cover-swatch");
        swatch.add_css_class(&label_class(color));
        swatch.update_property(&[gtk::accessible::Property::Label(&fill(
            &gettext("{color} cover"),
            &[("color", &color_name(color))],
        ))]);
        let (s, id, p) = (session.clone(), card_id.to_owned(), popover.downgrade());
        swatch.connect_clicked(move |_| {
            set_cover(&s, &id, Some(serde_json::json!({ "color": color })));
            if let Some(p) = p.upgrade() {
                p.popdown();
            }
        });
        grid.insert(&swatch, -1);
    }
    content.append(&grid);

    // Imágenes adjuntas (docs/personalizacion.md#portadas-con-imagen): se piden al abrir, con
    // sus miniaturas firmadas recién emitidas
    content
        .append(&gtk::Label::builder().label(gettext("Images")).xalign(0.0).css_classes(["caption-heading"]).build());
    let images = gtk::FlowBox::builder()
        .max_children_per_line(3)
        .min_children_per_line(3)
        .selection_mode(gtk::SelectionMode::None)
        .row_spacing(6)
        .column_spacing(6)
        .homogeneous(true)
        .build();
    let images_note = gtk::Label::builder().wrap(true).xalign(0.0).css_classes(["dimmed", "caption"]).build();
    content.append(&images);
    content.append(&images_note);

    // Tamaño de una portada de imagen: encima del título o de fondo de toda la tarjeta
    let size = adw::ToggleGroup::builder().halign(gtk::Align::Fill).build();
    size.add(adw::Toggle::builder().name("normal").label(gettext("Normal")).build());
    size.add(adw::Toggle::builder().name("full").label(gettext("Full Size")).build());
    let (s, id) = (session.clone(), card_id.to_owned());
    size.connect_active_name_notify(move |group| {
        let Some(name) = group.active_name() else { return };
        let card = s.replica().cards.get(&id).cloned();
        let Some(attachment) = card.as_ref().and_then(|c| c.cover_attachment()).map(str::to_owned) else { return };
        let current = if card.is_some_and(|c| c.cover_full()) { "full" } else { "normal" };
        if name != current {
            set_cover(&s, &id, Some(serde_json::json!({ "attachment_id": attachment, "size": name.as_str() })));
        }
    });
    let size_title =
        gtk::Label::builder().label(gettext("Image Size")).xalign(0.0).css_classes(["caption-heading"]).build();
    content.append(&size_title);
    content.append(&size);

    let remove = gtk::Button::with_label(&gettext("Remove Cover"));
    let (s, id, p) = (session.clone(), card_id.to_owned(), popover.downgrade());
    remove.connect_clicked(move |_| {
        set_cover(&s, &id, None);
        if let Some(p) = p.upgrade() {
            p.popdown();
        }
    });
    content.append(&remove);
    popover.set_child(Some(&content));

    let (s, id, p) = (session.clone(), card_id.to_owned(), popover.downgrade());
    popover.connect_show(move |_| {
        let card = s.replica().cards.get(&id).cloned();
        let image_cover = card.as_ref().and_then(|c| c.cover_attachment()).map(str::to_owned);
        size.set_visible(image_cover.is_some());
        size_title.set_visible(image_cover.is_some());
        size.set_active_name(Some(if card.as_ref().is_some_and(Card::cover_full) { "full" } else { "normal" }));
        remove.set_sensitive(card.as_ref().is_some_and(|c| c.cover.is_some()));
        while let Some(child) = images.first_child() {
            images.remove(&child);
        }
        images_note.set_label(&gettext("Loading images…"));
        images_note.set_visible(true);
        let (s, id, p, images, note) = (s.clone(), id.clone(), p.clone(), images.clone(), images_note.clone());
        glib::spawn_future_local(async move {
            let api = s.api();
            let card_id = id.clone();
            let result = run(async move { api.card(&card_id).await }).await;
            let attachments: Vec<Attachment> = match result {
                Ok(detail) => {
                    detail.get("attachments").and_then(|a| serde_json::from_value(a.clone()).ok()).unwrap_or_default()
                }
                Err(_) => {
                    note.set_label(&gettext("Images can be chosen with a connection."));
                    return;
                }
            };
            let pictures: Vec<Attachment> = attachments.into_iter().filter(is_cover_image).collect();
            if pictures.is_empty() {
                note.set_label(&gettext("Attach an image to the card to use it as its cover."));
                return;
            }
            note.set_visible(false);
            for attachment in pictures {
                images.insert(&image_choice(&s, &id, &attachment, image_cover.as_deref(), &p), -1);
            }
        });
    });
    popover
}

/// Una imagen adjunta que puede ser portada: un fichero de imagen con miniatura.
pub fn is_cover_image(attachment: &Attachment) -> bool {
    attachment.kind != "link"
        && attachment.thumbnail_url.is_some()
        && attachment.mime.as_deref().is_some_and(|m| m.starts_with("image/"))
}

/// Cambia la portada (o la quita con `None`), por la cola: también sin conexión.
pub fn set_cover(session: &Session, card_id: &str, cover: Option<serde_json::Value>) {
    let patch = aediles_core::replica::CardPatch { cover: Some(cover), ..Default::default() };
    session.apply(|r| r.update_card(card_id, patch));
}

/// Botón con la miniatura de una imagen adjunta para ponerla de portada.
fn image_choice(
    session: &Session,
    card_id: &str,
    attachment: &Attachment,
    current: Option<&str>,
    popover: &glib::WeakRef<gtk::Popover>,
) -> gtk::Button {
    let picture = gtk::Picture::builder()
        .content_fit(gtk::ContentFit::Cover)
        .can_shrink(true)
        .width_request(84)
        .height_request(56)
        .css_classes(["card-cover-image"])
        .build();
    // Una miniatura de 84 × 56 como mucho: sin esto la imagen pide su tamaño natural
    let tall = adw::Clamp::builder().orientation(gtk::Orientation::Vertical).maximum_size(56).child(&picture).build();
    let thumbnail = adw::Clamp::builder().maximum_size(84).child(&tall).build();
    let button = gtk::Button::builder().child(&thumbnail).tooltip_text(&attachment.name).build();
    button.add_css_class("cover-image-choice");
    let is_current = current == Some(attachment.id.as_str());
    if is_current {
        button.add_css_class("current");
    }
    button.update_property(&[gtk::accessible::Property::Label(&fill(
        &if is_current { gettext("{name}, current cover") } else { gettext("Use “{name}” as cover") },
        &[("name", &attachment.name)],
    ))]);
    if let Some(url) = attachment.thumbnail_url.clone() {
        let (api, picture) = (session.api(), picture.downgrade());
        glib::spawn_future_local(async move {
            let Ok(bytes) = run(async move { api.download(&url).await }).await else { return };
            let (Some(picture), Ok(texture)) =
                (picture.upgrade(), gtk::gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)))
            else {
                return;
            };
            picture.set_paintable(Some(&texture));
        });
    }
    let (s, id, attachment_id, p) = (session.clone(), card_id.to_owned(), attachment.id.clone(), popover.clone());
    button.connect_clicked(move |_| {
        let full = s.replica().cards.get(&id).is_some_and(Card::cover_full);
        let size = if full { "full" } else { "normal" };
        set_cover(&s, &id, Some(serde_json::json!({ "attachment_id": attachment_id, "size": size })));
        if let Some(p) = p.upgrade() {
            p.popdown();
        }
    });
    button
}
