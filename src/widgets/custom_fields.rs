//! Campos personalizados (docs/personalizacion.md): sus valores en el diálogo de la tarjeta y
//! la gestión de los campos del tablero.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use aediles_core::fields::{KINDS, MAX_TEXT, as_number, format_number, format_value, number_value, parse_number};
use aediles_core::fractional::position_between;
use aediles_core::model::{CustomField, FieldOption};
use aediles_core::replica::FieldPatch;
use gettextrs::{gettext, pgettext};
use gtk::glib;
use serde_json::Value;

use crate::i18n::{color_name, fill, parse_time, short_date};
use crate::session::Session;
use crate::widgets::common::{LABEL_COLORS, label_class};
use crate::widgets::dialogs::confirm;
use crate::window::toast;

/// Separador decimal del idioma de la interfaz (lo dan las traducciones).
pub fn decimal_separator() -> char {
    pgettext("decimal separator", ".").chars().next().unwrap_or('.')
}

pub fn kind_name(kind: &str) -> String {
    match kind {
        "number" => gettext("Number"),
        "date" => gettext("Date"),
        "checkbox" => gettext("Checkbox"),
        "list" => gettext("Dropdown"),
        _ => gettext("Text"),
    }
}

pub fn kind_icon(kind: &str) -> &'static str {
    match kind {
        "number" => "accessories-calculator-symbolic",
        "date" => "x-office-calendar-symbolic",
        "checkbox" => "checkbox-checked-symbolic",
        "list" => "view-list-symbolic",
        _ => "format-text-plaintext-symbolic",
    }
}

/// Texto de un valor para mostrarlo (frontal de la tarjeta y lectores de pantalla).
pub fn value_text(field: &CustomField, value: &Value) -> String {
    format_value(field, value, decimal_separator(), |iso| parse_time(iso).map(|t| short_date(&t)).unwrap_or_default())
}

// ---- Valores en el diálogo de la tarjeta ------------------------------------------------------

/// Grupo «Campos personalizados» del diálogo de una tarjeta.
pub struct CardFields {
    pub group: adw::PreferencesGroup,
    session: Session,
    card_id: String,
    signature: RefCell<String>,
}

impl CardFields {
    pub fn new(session: &Session, card_id: &str) -> Rc<CardFields> {
        let group = adw::PreferencesGroup::builder().title(gettext("Custom Fields")).build();
        Rc::new(CardFields {
            group,
            session: session.clone(),
            card_id: card_id.to_owned(),
            signature: RefCell::default(),
        })
    }

    /// Vuelve a construir las filas si han cambiado los campos o los valores (y no se está
    /// escribiendo en ninguna).
    pub fn refresh(self: &Rc<Self>, editable: bool) {
        let (fields, card) = {
            let r = self.session.replica();
            let card = r.cards.get(&self.card_id).cloned();
            let fields = card.as_ref().and_then(|c| c.board_id.as_deref()).map(|b| r.fields_of(b)).unwrap_or_default();
            (fields, card)
        };
        let Some(card) = card else { return };
        self.group.set_visible(!fields.is_empty());
        let signature = format!(
            "{}|{}|{editable}",
            serde_json::to_string(&fields).unwrap_or_default(),
            serde_json::to_string(&card.custom_fields).unwrap_or_default()
        );
        if *self.signature.borrow() == signature {
            return;
        }
        let typing = self.group.root().and_then(|r| r.focus()).is_some_and(|f| f.is_ancestor(&self.group));
        if typing && !self.signature.borrow().is_empty() {
            return;
        }
        *self.signature.borrow_mut() = signature;
        while let Some(row) = self.rows().first().cloned() {
            self.group.remove(&row);
        }
        for field in fields {
            let value = card.field_value(&field.id).cloned();
            let row = self.row(&field, value.as_ref(), editable);
            self.group.add(&row);
        }
    }

    fn rows(&self) -> Vec<gtk::Widget> {
        // Las filas viven dentro de la lista interna del grupo
        let mut rows = Vec::new();
        let mut index = 0;
        while let Some(row) = self.group.row(index) {
            rows.push(row.upcast());
            index += 1;
        }
        rows
    }

    fn set(&self, field_id: &str, value: Option<Value>) {
        self.session.apply(|r| r.set_field_value(&self.card_id, field_id, value));
    }

    fn row(self: &Rc<Self>, field: &CustomField, value: Option<&Value>, editable: bool) -> gtk::Widget {
        let weak = Rc::downgrade(self);
        let id = field.id.clone();
        match field.kind.as_str() {
            "checkbox" => {
                let row = adw::SwitchRow::builder()
                    .title(glib::markup_escape_text(&field.name))
                    .active(value.and_then(Value::as_bool).unwrap_or(false))
                    .sensitive(editable)
                    .build();
                row.connect_active_notify(move |row| {
                    if let Some(view) = weak.upgrade() {
                        view.set(&id, row.is_active().then_some(Value::Bool(true)));
                    }
                });
                row.upcast()
            }
            "list" => {
                let mut names = vec![gettext("None")];
                names.extend(field.options.iter().map(|o| o.name.clone()));
                let selected = value
                    .and_then(Value::as_str)
                    .and_then(|v| field.options.iter().position(|o| o.id == v))
                    .map_or(0, |i| u32::try_from(i + 1).unwrap_or(0));
                let row = adw::ComboRow::builder()
                    .title(glib::markup_escape_text(&field.name))
                    .model(&gtk::StringList::new(&names.iter().map(String::as_str).collect::<Vec<_>>()))
                    .selected(selected)
                    .sensitive(editable)
                    .build();
                let options: Vec<String> = field.options.iter().map(|o| o.id.clone()).collect();
                row.connect_selected_notify(move |row| {
                    let Some(view) = weak.upgrade() else { return };
                    let value = (row.selected() as usize).checked_sub(1).and_then(|i| options.get(i)).cloned();
                    view.set(&id, value.map(Value::String));
                });
                row.upcast()
            }
            "date" => self.date_row(field, value, editable).upcast(),
            kind => {
                let number = kind == "number";
                let text = match value {
                    Some(v) if number => {
                        as_number(v).map(|n| format_number(n, decimal_separator())).unwrap_or_default()
                    }
                    Some(v) => v.as_str().unwrap_or_default().to_owned(),
                    None => String::new(),
                };
                let row = adw::EntryRow::builder()
                    .title(glib::markup_escape_text(&field.name))
                    .text(&text)
                    .show_apply_button(true)
                    .editable(editable)
                    .max_length(if number { 40 } else { i32::try_from(MAX_TEXT).unwrap_or(1000) })
                    .build();
                if number {
                    row.set_input_purpose(gtk::InputPurpose::Number);
                }
                row.connect_apply(move |row| {
                    let Some(view) = weak.upgrade() else { return };
                    let input = row.text().trim().to_owned();
                    row.remove_css_class("error");
                    let value = if input.is_empty() {
                        None
                    } else if number {
                        if let Some(n) = parse_number(&input, decimal_separator()) {
                            Some(number_value(n))
                        } else {
                            row.add_css_class("error");
                            toast(&gettext("Enter a number"));
                            return;
                        }
                    } else {
                        Some(Value::String(input))
                    };
                    view.set(&id, value);
                });
                row.upcast()
            }
        }
    }

    /// Fecha y hora con el mismo selector que el vencimiento de la tarjeta.
    fn date_row(self: &Rc<Self>, field: &CustomField, value: Option<&Value>, editable: bool) -> adw::ActionRow {
        let current = value.and_then(Value::as_str).and_then(parse_time);
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&field.name))
            .subtitle(current.as_ref().map_or_else(|| gettext("No date"), short_date))
            .build();
        row.add_css_class("property");
        let popover = gtk::Popover::new();
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .build();
        let calendar = gtk::Calendar::new();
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
        if let Some(base) = current.clone().or_else(|| glib::DateTime::now_local().ok()) {
            calendar.set_date(&base);
        }
        hour.set_value(current.as_ref().map_or(9.0, |d| f64::from(d.hour())));
        minute.set_value(current.as_ref().map_or(0.0, |d| f64::from(d.minute())));
        let time_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        time_row.append(&gtk::Label::builder().label(gettext("Time")).hexpand(true).xalign(0.0).build());
        time_row.append(&hour);
        time_row.append(&gtk::Label::new(Some(":")));
        time_row.append(&minute);
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let remove = gtk::Button::with_label(&gettext("Remove"));
        let save =
            gtk::Button::builder().label(gettext("Save")).css_classes(["suggested-action"]).hexpand(true).build();
        buttons.append(&remove);
        buttons.append(&save);
        content.append(&calendar);
        content.append(&time_row);
        content.append(&buttons);
        popover.set_child(Some(&content));
        let button = gtk::MenuButton::builder()
            .icon_name("x-office-calendar-symbolic")
            .tooltip_text(fill(&gettext("Change {field}"), &[("field", &field.name)]))
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .popover(&popover)
            .sensitive(editable)
            .build();
        // Con solo un icono, el lector tomaría como nombre todo el texto del calendario
        button.update_property(&[gtk::accessible::Property::Label(&fill(
            &gettext("Change {field}"),
            &[("field", &field.name)],
        ))]);
        row.add_suffix(&button);
        row.set_activatable_widget(Some(&button));

        let (weak, id, p) = (Rc::downgrade(self), field.id.clone(), popover.downgrade());
        save.connect_clicked(move |_| {
            let day = calendar.date();
            let local = glib::DateTime::from_local(
                day.year(),
                day.month(),
                day.day_of_month(),
                hour.value() as i32,
                minute.value() as i32,
                0.0,
            );
            let iso = local.and_then(|l| l.to_utc()).and_then(|u| u.format_iso8601());
            if let (Some(view), Ok(iso)) = (weak.upgrade(), iso) {
                view.set(&id, Some(Value::String(iso.to_string())));
            }
            if let Some(p) = p.upgrade() {
                p.popdown();
            }
        });
        let (weak, id, p) = (Rc::downgrade(self), field.id.clone(), popover.downgrade());
        remove.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.set(&id, None);
            }
            if let Some(p) = p.upgrade() {
                p.popdown();
            }
        });
        row
    }
}

// ---- Gestión de los campos del tablero -----------------------------------------------------------

/// Diálogo con la lista de campos del tablero y una página para crear o editar cada uno.
pub fn manage(session: &Session, board_id: &str, editable: bool, parent: &impl IsA<gtk::Widget>) {
    let nav = adw::NavigationView::new();
    let list = adw::PreferencesGroup::builder()
        .description(gettext("Extra data for the cards of this board, such as a priority or an estimate."))
        .build();
    let page = adw::PreferencesPage::new();
    page.add(&list);
    let empty = adw::StatusPage::builder()
        .icon_name("view-list-symbolic")
        .title(gettext("No Custom Fields"))
        .description(gettext("Add fields to record your own data on every card."))
        .build();
    let stack = gtk::Stack::new();
    stack.add_named(&page, Some("list"));
    stack.add_named(&empty, Some("empty"));
    let header = adw::HeaderBar::new();
    let add = gtk::Button::builder().icon_name("list-add-symbolic").tooltip_text(gettext("Add Field")).build();
    add.set_visible(editable);
    header.pack_start(&add);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&stack));
    nav.add(&adw::NavigationPage::builder().title(gettext("Custom Fields")).tag("list").child(&toolbar).build());
    let dialog = adw::Dialog::builder().content_width(460).content_height(560).child(&nav).build();

    let rows: Rc<RefCell<Vec<adw::ActionRow>>> = Rc::default();
    let refresh: Rc<dyn Fn()> = {
        let (s, board, list, stack, rows, nav) =
            (session.clone(), board_id.to_owned(), list.clone(), stack.clone(), rows.clone(), nav.downgrade());
        Rc::new(move || {
            for row in rows.borrow_mut().drain(..) {
                list.remove(&row);
            }
            let fields = s.replica().fields_of(&board);
            stack.set_visible_child_name(if fields.is_empty() { "empty" } else { "list" });
            let count = fields.len();
            for (index, field) in fields.into_iter().enumerate() {
                let row = adw::ActionRow::builder()
                    .title(glib::markup_escape_text(&field.name))
                    .subtitle(kind_name(&field.kind))
                    .activatable(editable)
                    .build();
                row.add_prefix(&gtk::Image::from_icon_name(kind_icon(&field.kind)));
                if editable {
                    for (icon, tooltip, delta, enabled) in [
                        ("go-up-symbolic", gettext("Move Up"), -1_isize, index > 0),
                        ("go-down-symbolic", gettext("Move Down"), 1, index + 1 < count),
                    ] {
                        let button = gtk::Button::builder()
                            .icon_name(icon)
                            .tooltip_text(&tooltip)
                            .valign(gtk::Align::Center)
                            .css_classes(["flat"])
                            .sensitive(enabled)
                            .build();
                        let (s, board, id) = (s.clone(), board.clone(), field.id.clone());
                        button.connect_clicked(move |_| move_field(&s, &board, &id, delta));
                        row.add_suffix(&button);
                    }
                    row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
                    // La navegación, débil: la fila está dentro de ella y la sujetaría para siempre
                    let (s, board, nav, id) = (s.clone(), board.clone(), nav.clone(), field.id.clone());
                    row.connect_activated(move |_| {
                        if let Some(nav) = nav.upgrade() {
                            edit_page(&s, &board, Some(&id), &nav);
                        }
                    });
                }
                list.add(&row);
                rows.borrow_mut().push(row);
            }
        })
    };
    refresh();
    let (s, board, nav_add) = (session.clone(), board_id.to_owned(), nav.downgrade());
    add.connect_clicked(move |_| {
        if let Some(nav) = nav_add.upgrade() {
            edit_page(&s, &board, None, &nav);
        }
    });

    let (r, board) = (refresh.clone(), board_id.to_owned());
    let listener = session.connect(move |_, event| {
        if let crate::session::Event::Changed(changes) = event
            && changes.boards.contains(&board)
        {
            r();
        }
    });
    let s = session.clone();
    dialog.connect_closed(move |_| s.disconnect(listener));
    dialog.present(Some(parent));
}

fn move_field(session: &Session, board_id: &str, field_id: &str, delta: isize) {
    let fields = session.replica().fields_of(board_id);
    let Some(index) = fields.iter().position(|f| f.id == field_id) else { return };
    let rest: Vec<&CustomField> = fields.iter().filter(|f| f.id != field_id).collect();
    let target = index.saturating_add_signed(delta);
    let prev = target.checked_sub(1).and_then(|i| rest.get(i)).map(|f| f.position.as_str());
    let next = rest.get(target).map(|f| f.position.as_str());
    let patch = FieldPatch { position: Some(position_between(prev, next)), ..FieldPatch::default() };
    session.apply(|r| r.update_field(field_id, patch));
}

/// Página para crear (`field_id = None`) o editar un campo.
#[allow(clippy::too_many_lines)]
fn edit_page(session: &Session, board_id: &str, field_id: Option<&str>, nav: &adw::NavigationView) {
    let existing = field_id.and_then(|id| session.replica().custom_fields.get(id).cloned());
    let name = adw::EntryRow::builder()
        .title(gettext("Name"))
        .text(existing.as_ref().map(|f| f.name.clone()).unwrap_or_default())
        .max_length(120)
        .build();
    let kinds: Vec<String> = KINDS.iter().map(|k| kind_name(k)).collect();
    let kind = adw::ComboRow::builder()
        .title(gettext("Type"))
        .model(&gtk::StringList::new(&kinds.iter().map(String::as_str).collect::<Vec<_>>()))
        .build();
    if let Some(field) = &existing {
        kind.set_selected(KINDS.iter().position(|k| *k == field.kind).and_then(|i| u32::try_from(i).ok()).unwrap_or(0));
        kind.set_sensitive(false);
        kind.set_subtitle(&gettext("The type can't be changed"));
    }
    let front = adw::SwitchRow::builder()
        .title(gettext("Show on Card Front"))
        .active(existing.as_ref().is_some_and(|f| f.show_on_front))
        .build();
    let general = adw::PreferencesGroup::new();
    general.add(&name);
    general.add(&kind);
    general.add(&front);

    // Los de número se pueden sumar en la cabecera de cada lista y en las estadísticas
    let sum = adw::SwitchRow::builder()
        .title(gettext("Sum in Lists"))
        .subtitle(gettext("Show the total of the cards in each list header and in the statistics"))
        .active(existing.as_ref().is_some_and(|f| f.sum_in_lists))
        .build();
    let unit = adw::EntryRow::builder()
        .title(gettext("Unit"))
        .text(existing.as_ref().and_then(|f| f.unit.clone()).unwrap_or_default())
        .max_length(16)
        .build();
    unit.set_tooltip_text(Some(&gettext("For example h, € or points")));
    let total_group = adw::PreferencesGroup::builder().title(gettext("Total")).build();
    total_group.add(&sum);
    total_group.add(&unit);

    // Opciones de las listas: nombre y color de cada una
    let options_group = adw::PreferencesGroup::builder().title(gettext("Options")).build();
    let add_option = gtk::Button::builder()
        .icon_name("list-add-symbolic")
        .tooltip_text(gettext("Add Option"))
        .css_classes(["flat"])
        .build();
    options_group.set_header_suffix(Some(&add_option));
    if existing.is_some() {
        options_group.set_description(Some(&gettext("Removing an option clears it from the cards that have it.")));
    }
    /// Cada opción: su id, su color (se cambia en el selector) y la fila con su nombre.
    type OptionRow = (String, Rc<RefCell<Option<String>>>, adw::EntryRow);
    let options: Rc<RefCell<Vec<OptionRow>>> = Rc::default();
    let add_row: Rc<dyn Fn(FieldOption)> = {
        // El grupo, débil: su botón de añadir guarda esta función y lo sujetaría para siempre
        let (group, options) = (options_group.downgrade(), options.clone());
        Rc::new(move |option: FieldOption| {
            let Some(group) = group.upgrade() else { return };
            let row = adw::EntryRow::builder().title(gettext("Option")).text(&option.name).max_length(120).build();
            let color = Rc::new(RefCell::new(option.color.clone()));
            // Sin flecha: el botón es la muestra del color
            let swatch = gtk::MenuButton::builder()
                .child(&gtk::Box::new(gtk::Orientation::Horizontal, 0))
                .valign(gtk::Align::Center)
                .tooltip_text(gettext("Color"))
                .css_classes(["flat", "option-color"])
                .build();
            // Solo un color: sin un nombre propio, el lector leería los nombres de todo el menú
            swatch.update_property(&[gtk::accessible::Property::Label(&gettext("Color"))]);
            let paint = |swatch: &gtk::MenuButton, value: Option<&str>| {
                for c in LABEL_COLORS {
                    swatch.remove_css_class(&label_class(c));
                }
                swatch.remove_css_class("no-color");
                match value {
                    Some(c) => swatch.add_css_class(&label_class(c)),
                    None => swatch.add_css_class("no-color"),
                }
                swatch.update_property(&[gtk::accessible::Property::Label(&fill(
                    &gettext("Color: {color}"),
                    &[("color", &value.map_or_else(|| gettext("No color"), color_name))],
                ))]);
            };
            paint(&swatch, option.color.as_deref());
            let grid = gtk::FlowBox::builder()
                .max_children_per_line(6)
                .selection_mode(gtk::SelectionMode::None)
                .margin_top(6)
                .margin_bottom(6)
                .margin_start(6)
                .margin_end(6)
                .build();
            let popover = gtk::Popover::builder().child(&grid).build();
            swatch.set_popover(Some(&popover));
            for value in std::iter::once(None).chain(LABEL_COLORS.iter().map(|c| Some(*c))) {
                let button = gtk::Button::builder().css_classes(["color-swatch"]).build();
                let name = value.map_or_else(|| gettext("No color"), color_name);
                button.set_tooltip_text(Some(&name));
                button.update_property(&[gtk::accessible::Property::Label(&name)]);
                button.add_css_class(&value.map_or_else(|| "no-color".to_owned(), label_class));
                let (color, swatch_weak, popover_weak) = (color.clone(), swatch.downgrade(), popover.downgrade());
                button.connect_clicked(move |_| {
                    *color.borrow_mut() = value.map(str::to_owned);
                    if let Some(swatch) = swatch_weak.upgrade() {
                        paint(&swatch, value);
                    }
                    if let Some(p) = popover_weak.upgrade() {
                        p.popdown();
                    }
                });
                grid.insert(&button, -1);
            }
            row.add_prefix(&swatch);
            let remove = gtk::Button::builder()
                .icon_name("user-trash-symbolic")
                .tooltip_text(gettext("Remove Option"))
                .valign(gtk::Align::Center)
                .css_classes(["flat"])
                .build();
            row.add_suffix(&remove);
            group.add(&row);
            // La lista de opciones guarda la fila: desde su botón, débil
            let (group_weak, row_weak, list) = (group.downgrade(), row.downgrade(), Rc::downgrade(&options));
            remove.connect_clicked(move |_| {
                if let (Some(group), Some(row), Some(list)) = (group_weak.upgrade(), row_weak.upgrade(), list.upgrade())
                {
                    group.remove(&row);
                    list.borrow_mut().retain(|(_, _, r)| r != &row);
                }
            });
            options.borrow_mut().push((option.id, color, row));
        })
    };
    for option in existing.as_ref().map(|f| f.options.clone()).unwrap_or_default() {
        add_row(option);
    }
    if existing.is_none() {
        add_row(FieldOption { id: aediles_core::new_id(), name: String::new(), color: None });
    }
    let add_row_clone = add_row.clone();
    add_option.connect_clicked(move |_| {
        add_row_clone(FieldOption { id: aediles_core::new_id(), name: String::new(), color: None });
    });
    let is_list = |kind: &adw::ComboRow| KINDS.get(kind.selected() as usize) == Some(&"list");
    let is_number = |kind: &adw::ComboRow| KINDS.get(kind.selected() as usize) == Some(&"number");
    options_group.set_visible(is_list(&kind));
    total_group.set_visible(is_number(&kind));
    let (og, tg) = (options_group.clone(), total_group.clone());
    kind.connect_selected_notify(move |k| {
        og.set_visible(KINDS.get(k.selected() as usize) == Some(&"list"));
        tg.set_visible(KINDS.get(k.selected() as usize) == Some(&"number"));
    });

    let page = adw::PreferencesPage::new();
    page.add(&general);
    page.add(&options_group);
    page.add(&total_group);
    let delete_group = adw::PreferencesGroup::new();
    let delete = gtk::Button::builder()
        .label(gettext("Delete Field"))
        .css_classes(["destructive-action", "pill"])
        .halign(gtk::Align::Center)
        .build();
    delete_group.add(&delete);
    delete_group.set_visible(existing.is_some());
    page.add(&delete_group);

    let save = gtk::Button::builder()
        .label(if existing.is_some() { gettext("Save") } else { gettext("Create") })
        .css_classes(["suggested-action"])
        .build();
    let header = adw::HeaderBar::new();
    header.pack_end(&save);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&page));
    let title = if existing.is_some() { gettext("Edit Field") } else { gettext("New Field") };
    let nav_page = adw::NavigationPage::builder().title(&title).child(&toolbar).build();
    nav.push(&nav_page);
    name.grab_focus();

    let (s, board, nav_weak, field_id) =
        (session.clone(), board_id.to_owned(), nav.downgrade(), field_id.map(str::to_owned));
    save.connect_clicked(move |_| {
        let field_name = name.text().trim().to_owned();
        if field_name.is_empty() {
            name.add_css_class("error");
            name.grab_focus();
            return;
        }
        let kind_value = KINDS.get(kind.selected() as usize).copied().unwrap_or("text");
        let opts: Vec<FieldOption> = options
            .borrow()
            .iter()
            .map(|(id, color, row)| FieldOption {
                id: id.clone(),
                name: row.text().trim().to_owned(),
                color: color.borrow().clone(),
            })
            .collect();
        if kind_value == "list" && (opts.is_empty() || opts.iter().any(|o| o.name.is_empty())) {
            toast(&gettext("Give every option a name"));
            return;
        }
        let unit_text: String = unit.text().trim().chars().take(16).collect();
        let unit_value = (!unit_text.is_empty()).then_some(unit_text);
        let number = kind_value == "number";
        match &field_id {
            Some(id) => {
                let patch = FieldPatch {
                    name: Some(field_name),
                    options: (kind_value == "list").then_some(opts),
                    show_on_front: Some(front.is_active()),
                    sum_in_lists: number.then(|| sum.is_active()),
                    unit: number.then_some(unit_value),
                    position: None,
                };
                s.apply(|r| r.update_field(id, patch));
            }
            None => {
                let total = number.then(|| (sum.is_active(), unit_value));
                s.apply(|r| r.create_field(&board, &field_name, kind_value, opts, front.is_active(), total));
            }
        }
        if let Some(nav) = nav_weak.upgrade() {
            nav.pop();
        }
    });
    let (s, nav_weak, field) = (session.clone(), nav.downgrade(), existing);
    delete.connect_clicked(move |button| {
        let Some(field) = field.clone() else { return };
        let (s, nav_weak) = (s.clone(), nav_weak.clone());
        confirm(
            button,
            &gettext("Delete Field?"),
            &fill(&gettext("“{field}” and its value on every card will be deleted."), &[("field", &field.name)]),
            &gettext("Delete"),
            move || {
                s.apply(|r| r.delete_field(&field.id));
                if let Some(nav) = nav_weak.upgrade() {
                    nav.pop();
                }
            },
        );
    });
}
