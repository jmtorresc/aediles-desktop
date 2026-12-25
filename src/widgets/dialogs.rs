//! Diálogos: mover, copiar o reflejar una tarjeta, ajustes y miembros del tablero, elementos
//! archivados, crear tableros (en blanco, desde una plantilla o como copia) y espacios de
//! trabajo, adjuntar un enlace y confirmaciones.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use aediles_core::api::BoardStart;
use aediles_core::background::{Look, PRESETS, to_hex};
use aediles_core::fractional::position_between;
use aediles_core::invitations::{Invited, Invitee};
use aediles_core::model::{Background, Board, BoardList, BoardMember, Id};
use aediles_core::replica::{CopyKeep, Place};
use gettextrs::{gettext, ngettext, pgettext};
use gtk::glib;
use serde_json::json;

use crate::backgrounds::swatch_class;
use crate::i18n::{background_name, fill};
use crate::runtime::run;
use crate::session::Session;
use crate::widgets::common::{avatar, upload_error};
use crate::widgets::markdown_editor::{MarkdownEditor, Toolbar};
use crate::window::{open_board, toast};

/// Diálogo con barra de cabecera, botón de cancelar y una acción principal.
pub fn form_dialog(title: &str, action: &str, content: &impl IsA<gtk::Widget>) -> (adw::Dialog, gtk::Button) {
    let cancel = gtk::Button::with_label(&gettext("Cancel"));
    let ok = gtk::Button::builder().label(action).css_classes(["suggested-action"]).build();
    let header = adw::HeaderBar::builder().show_start_title_buttons(false).show_end_title_buttons(false).build();
    header.pack_start(&cancel);
    header.pack_end(&ok);
    let page = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(18)
        .margin_top(12)
        .margin_bottom(24)
        .margin_start(12)
        .margin_end(12)
        .build();
    page.append(content);
    // Si no cabe en la ventana, el contenido se desplaza y la cabecera queda a la vista
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .child(&page)
        .build();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&scroller));
    let dialog = adw::Dialog::builder().title(title).content_width(420).child(&toolbar).build();
    dialog.set_default_widget(Some(&ok));
    let weak = dialog.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(d) = weak.upgrade() {
            d.close();
        }
    });
    (dialog, ok)
}

/// Pide un texto (renombrar, editar un comentario…).
pub fn ask_text(
    parent: &impl IsA<gtk::Widget>,
    title: &str,
    action: &str,
    current: &str,
    done: impl Fn(String) + 'static,
) {
    let row = adw::EntryRow::builder().title(title).text(current).activates_default(true).build();
    let group = adw::PreferencesGroup::new();
    group.add(&row);
    let (dialog, ok) = form_dialog(title, action, &group);
    // Se escribe directamente (si no, otra búsqueda abierta debajo se quedaría con las teclas)
    dialog.set_focus(Some(&row));
    let weak = dialog.downgrade();
    ok.connect_clicked(move |_| {
        let text = row.text().trim().to_owned();
        if text.is_empty() {
            return;
        }
        done(text);
        if let Some(d) = weak.upgrade() {
            d.close();
        }
    });
    dialog.present(Some(parent));
}

/// Como `ask_text`, para un texto con Markdown de varias líneas (Ctrl+Intro acepta).
pub fn ask_markdown(
    parent: &impl IsA<gtk::Widget>,
    title: &str,
    action: &str,
    current: &str,
    done: impl Fn(String) + 'static,
) {
    let editor = MarkdownEditor::new(title, None, (120, 360), Toolbar::Always);
    editor.set_text(current);
    let (dialog, ok) = form_dialog(title, action, &editor.widget);
    dialog.set_content_width(520);
    dialog.set_focus(Some(&editor.view));
    let keys = gtk::EventControllerKey::new();
    let accept = ok.downgrade();
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        if matches!(key, gtk::gdk::Key::Return | gtk::gdk::Key::KP_Enter)
            && modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK)
            && let Some(ok) = accept.upgrade()
        {
            ok.emit_clicked();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    editor.view.add_controller(keys);
    let weak = dialog.downgrade();
    ok.connect_clicked(move |_| {
        let text = editor.text();
        if text.is_empty() {
            return;
        }
        done(text);
        if let Some(d) = weak.upgrade() {
            d.close();
        }
    });
    dialog.present(Some(parent));
}

/// Confirmación de algo irreversible (botón destructivo).
pub fn confirm(parent: &impl IsA<gtk::Widget>, heading: &str, body: &str, action: &str, done: impl Fn() + 'static) {
    let alert = adw::AlertDialog::new(Some(heading), Some(body));
    alert.add_response("cancel", &gettext("Cancel"));
    alert.add_response("confirm", action);
    alert.set_response_appearance("confirm", adw::ResponseAppearance::Destructive);
    alert.set_default_response(Some("cancel"));
    alert.set_close_response("cancel");
    alert.connect_response(None, move |_, response| {
        if response == "confirm" {
            done();
        }
    });
    alert.present(Some(parent));
}

// ---- Destino de una tarjeta: mover, copiar, desde una plantilla o espejo ------------------------

/// Qué se hace con la tarjeta en el destino elegido (docs/personalizacion.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    Move,
    Copy,
    /// Tarjeta nueva a partir de una plantilla (pide el título).
    Template,
    /// Espejo en una lista (no puede ir a la bandeja).
    Mirror,
}

/// Mover una tarjeta a otra lista, tablero o a la bandeja, en la posición elegida.
pub fn move_card(session: &Session, card_id: &str, parent: &impl IsA<gtk::Widget>) {
    card_destination(session, card_id, Destination::Move, parent);
}

/// Elegir tablero, lista y posición para mover, copiar o reflejar una tarjeta.
#[allow(clippy::too_many_lines)]
pub fn card_destination(session: &Session, card_id: &str, mode: Destination, parent: &impl IsA<gtk::Widget>) {
    let (card, boards) = {
        let r = session.replica();
        let Some(card) = r.cards.get(card_id).cloned() else { return };
        let mut boards: Vec<Board> =
            r.boards.values().filter(|b| b.closed_at.is_none() && b.can_edit()).cloned().collect();
        boards.sort_by_key(|b| b.name.to_lowercase());
        (card, boards)
    };
    let creates = mode != Destination::Move;
    // Destinos: la bandeja (salvo para una espejo) y cada tablero editable
    let inbox_offset = u32::from(mode != Destination::Mirror);
    let mut names = Vec::new();
    if inbox_offset == 1 {
        names.push(gettext("Inbox"));
    }
    names.extend(boards.iter().map(|b| b.name.clone()));
    let title_row = adw::EntryRow::builder()
        .title(gettext("Title"))
        .text(if mode == Destination::Copy { card.title.clone() } else { String::new() })
        .max_length(512)
        .activates_default(true)
        .build();
    let board_row = adw::ComboRow::builder()
        .title(gettext("Board"))
        .model(&gtk::StringList::new(&names.iter().map(String::as_str).collect::<Vec<_>>()))
        .build();
    let list_row = adw::ComboRow::builder().title(gettext("List")).build();
    let position_row = adw::ComboRow::builder().title(gettext("Position")).build();
    let group = adw::PreferencesGroup::new();
    if matches!(mode, Destination::Copy | Destination::Template) {
        group.add(&title_row);
    }
    group.add(&board_row);
    group.add(&list_row);
    group.add(&position_row);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
    content.append(&group);
    // Qué conservar de la original al copiar
    let keep_rows: Vec<adw::SwitchRow> =
        [gettext("Checklists"), gettext("Labels"), gettext("Members"), gettext("Custom Fields")]
            .iter()
            .map(|title| adw::SwitchRow::builder().title(title).active(true).build())
            .collect();
    if matches!(mode, Destination::Copy | Destination::Template) {
        let keep = adw::PreferencesGroup::builder()
            .title(gettext("Keep"))
            .description(gettext(
                "On another board, labels are matched by color and name, members are kept only if they have access, and fields are not copied.",
            ))
            .build();
        for row in &keep_rows {
            keep.add(row);
        }
        content.append(&keep);
    }
    let (heading, action) = match mode {
        Destination::Move => (gettext("Move Card"), gettext("Move")),
        Destination::Copy => (gettext("Copy Card"), gettext("Copy")),
        Destination::Template => (gettext("New Card"), gettext("Create")),
        Destination::Mirror => (gettext("Mirror Card"), gettext("Create")),
    };
    let (dialog, ok) = form_dialog(&heading, &action, &content);
    if mode == Destination::Mirror {
        group.set_description(Some(&gettext(
            "Shows this card in another list or board too. Changes appear in both places.",
        )));
    }

    let lists: Rc<RefCell<Vec<BoardList>>> = Rc::default();
    let boards = Rc::new(boards);
    let s = session.clone();
    let card_id_owned = card.id.clone();
    // Hermanas en el destino: al mover, sin la propia tarjeta
    let siblings_of = {
        let s = s.clone();
        let card_id = card_id_owned.clone();
        move |place: &Place| -> Vec<aediles_core::model::Card> {
            let cards = match place {
                Place::Inbox => s.replica().inbox_cards(),
                Place::List(list) => s.replica().cards_of_list(list),
            };
            cards.into_iter().filter(|c| creates || c.id != card_id).collect()
        }
    };
    let siblings_of = Rc::new(siblings_of);
    let place_of = {
        let lists = lists.clone();
        // Débil: esto acaba conectado a la propia fila de la lista, que no se liberaría
        let list_row = list_row.downgrade();
        move |board_index: u32| -> Option<Place> {
            if board_index < inbox_offset {
                Some(Place::Inbox)
            } else {
                let row = list_row.upgrade()?;
                lists.borrow().get(row.selected() as usize).map(|l| Place::List(l.id.clone()))
            }
        }
    };
    let place_of = Rc::new(place_of);
    // Al cambiar de tablero se recalculan las listas; al cambiar de lista, las posiciones
    let update_positions = {
        let (position_row, siblings_of, place_of, card_id) =
            (position_row.clone(), siblings_of.clone(), place_of.clone(), card_id_owned.clone());
        move |board_index: u32| {
            let siblings = place_of(board_index).map(|p| siblings_of(&p)).unwrap_or_default();
            let count = siblings.len();
            let labels: Vec<String> = (1..=count + 1).map(|n| n.to_string()).collect();
            position_row.set_model(Some(&gtk::StringList::new(&labels.iter().map(String::as_str).collect::<Vec<_>>())));
            // Una copia va justo detrás de la original si comparten lista; si no, al final
            let after_source = siblings.iter().position(|c| c.id == card_id).map(|i| i + 1);
            position_row.set_selected(u32::try_from(after_source.unwrap_or(count)).unwrap_or(0));
        }
    };
    let update_positions = Rc::new(update_positions);
    let update_lists = {
        let (s, lists, list_row, boards, update_positions) =
            (s.clone(), lists.clone(), list_row.clone(), boards.clone(), update_positions.clone());
        move |board_index: u32| {
            let board = board_index.checked_sub(inbox_offset).and_then(|i| boards.get(i as usize));
            let items = board.map(|b| s.replica().lists_of(&b.id)).unwrap_or_default();
            let names: Vec<&str> = items.iter().map(|l| l.name.as_str()).collect();
            list_row.set_model(Some(&gtk::StringList::new(&names)));
            list_row.set_sensitive(board.is_some() && !items.is_empty());
            *lists.borrow_mut() = items;
            update_positions(board_index);
        }
    };
    let update_lists = Rc::new(update_lists);

    // Selección inicial: el tablero y la lista actuales
    let initial_board = card
        .board_id
        .as_ref()
        .and_then(|b| boards.iter().position(|x| &x.id == b))
        .map_or(0, |i| u32::try_from(i).unwrap_or(0) + inbox_offset);
    board_row.set_selected(initial_board);
    update_lists(initial_board);
    if let Some(list) = &card.list_id
        && let Some(index) = lists.borrow().iter().position(|l| &l.id == list)
    {
        list_row.set_selected(u32::try_from(index).unwrap_or(0));
    }
    if mode == Destination::Move {
        // Al mover se queda donde está si no se cambia nada
        let current = place_of(initial_board)
            .map(|p| match p {
                Place::Inbox => s.replica().inbox_cards(),
                Place::List(l) => s.replica().cards_of_list(&l),
            })
            .and_then(|cards| cards.iter().position(|c| c.id == card_id_owned));
        update_positions(initial_board);
        if let Some(index) = current {
            position_row.set_selected(u32::try_from(index).unwrap_or(0));
        }
    } else {
        update_positions(initial_board);
    }

    let u = update_lists.clone();
    board_row.connect_selected_notify(move |row| u(row.selected()));
    // La fila del tablero ya guarda la de la lista: aquí va débil para no cerrar el círculo
    let (u, board_row_weak) = (update_positions.clone(), board_row.downgrade());
    list_row.connect_selected_notify(move |_| {
        if let Some(board_row) = board_row_weak.upgrade() {
            u(board_row.selected());
        }
    });

    let weak = dialog.downgrade();
    let title_focus = title_row.clone();
    ok.connect_clicked(move |_| {
        let Some(place) = place_of(board_row.selected()) else { return };
        let title = title_row.text().trim().to_owned();
        if matches!(mode, Destination::Copy | Destination::Template) && title.is_empty() {
            title_row.add_css_class("error");
            title_row.grab_focus();
            return;
        }
        let index = position_row.selected() as usize;
        let siblings = siblings_of(&place);
        let prev = index.checked_sub(1).and_then(|i| siblings.get(i)).map(|c| c.position.as_str());
        let next = siblings.get(index).map(|c| c.position.as_str());
        let position = position_between(prev, next);
        let keep = CopyKeep {
            checklists: keep_rows[0].is_active(),
            labels: keep_rows[1].is_active(),
            members: keep_rows[2].is_active(),
            custom_fields: keep_rows[3].is_active(),
        };
        match (mode, &place) {
            (Destination::Move, _) => {
                s.apply(|r| r.move_card(&card_id_owned, &place, &position));
                toast(&gettext("Card moved"));
            }
            (Destination::Mirror, Place::List(list)) => {
                s.apply(|r| r.mirror_card(&card_id_owned, list, Some(position)));
                toast(&gettext("Mirror card created"));
            }
            (Destination::Mirror, Place::Inbox) => return,
            _ => {
                s.apply(|r| r.copy_card(&card_id_owned, &place, &title, keep, Some(position)));
                toast(&gettext("Card created"));
            }
        }
        if let Some(d) = weak.upgrade() {
            d.close();
        }
    });
    dialog.present(Some(parent));
    if matches!(mode, Destination::Copy | Destination::Template) {
        title_focus.grab_focus();
    }
}

// ---- Tableros ------------------------------------------------------------------------------------

/// Lo elegido en el selector de fondo.
#[derive(Clone)]
enum BackgroundChoice {
    /// Un fondo: el que ya tenía (imagen incluida), uno de la paleta o un color libre.
    Background(Background),
    /// Imagen nueva, que se sube al guardar: nombre del fichero, contenido y tipo.
    Image { name: String, bytes: glib::Bytes, mime: String },
    /// Ilustración de la galería del servidor (docs/personalizacion.md#galería-de-fondos).
    Gallery(String),
}

/// Tipos de imagen que admite la API para el fondo, y su tamaño máximo.
const BACKGROUND_MIMES: [&str; 4] = ["image/jpeg", "image/png", "image/webp", "image/gif"];
const BACKGROUND_MAX_BYTES: usize = 10 * 1024 * 1024;

struct BackgroundPicker {
    /// La paleta y, debajo, las filas de color libre e imagen.
    widget: gtk::Box,
    choice: Rc<RefCell<BackgroundChoice>>,
}

/// Fondo del tablero: la paleta, un color libre (con `GtkColorDialog`) y, en los ajustes de un
/// tablero que ya existe, una imagen elegida con el portal de ficheros, que se sube al guardar.
fn background_picker(session: &Session, current: &Background, allow_image: bool) -> BackgroundPicker {
    let group = adw::PreferencesGroup::builder().title(gettext("Background")).build();
    let choice = Rc::new(RefCell::new(BackgroundChoice::Background(current.clone())));
    let flow = gtk::FlowBox::builder()
        .max_children_per_line(7)
        .min_children_per_line(4)
        .selection_mode(gtk::SelectionMode::None)
        .row_spacing(6)
        .column_spacing(6)
        .build();
    let look = current.look();
    let mut swatches: Vec<gtk::ToggleButton> = Vec::new();
    for (key, ..) in PRESETS {
        let swatch = gtk::ToggleButton::builder().tooltip_text(background_name(key)).build();
        swatch.add_css_class("background-swatch");
        swatch.add_css_class(&swatch_class(&Background::color(key)));
        swatch.update_property(&[gtk::accessible::Property::Label(&background_name(key))]);
        swatch.set_active(look == Look::Preset(key));
        if let Some(group) = swatches.first() {
            swatch.set_group(Some(group));
        }
        swatches.push(swatch.clone());
        flow.insert(&swatch, -1);
    }
    group.add(&flow);
    // Las filas van en otro grupo: en uno con la paleta quedarían por encima de ella
    let rows = adw::PreferencesGroup::new();

    // Marca de la opción elegida en las filas de color libre e imagen
    let check = || {
        let icon = gtk::Image::from_icon_name("object-select-symbolic");
        icon.set_tooltip_text(Some(&gettext("Selected")));
        icon
    };
    let color_check = check();
    color_check.set_visible(matches!(look, Look::Color(_)));
    let image_check = check();
    image_check.set_visible(matches!(look, Look::Image { .. }));

    let swatches = Rc::new(swatches);
    // Los botones, débiles: `select` se conecta a cada uno de ellos y, con referencias fuertes,
    // ninguno se liberaría al cerrar el diálogo
    let gallery_buttons: Rc<RefCell<Vec<glib::WeakRef<gtk::ToggleButton>>>> = Rc::default();
    let select = {
        let swatches: Vec<glib::WeakRef<gtk::ToggleButton>> = swatches.iter().map(ObjectExt::downgrade).collect();
        let (color_check, image_check, gallery_buttons) =
            (color_check.clone(), image_check.clone(), gallery_buttons.clone());
        move |kind: &str| {
            color_check.set_visible(kind == "color");
            image_check.set_visible(kind == "image");
            if kind != "preset" {
                for swatch in swatches.iter().filter_map(glib::WeakRef::upgrade) {
                    swatch.set_active(false);
                }
            }
            if kind != "gallery" {
                // Fuera del préstamo: desactivar uno avisa a su manejador
                let buttons: Vec<gtk::ToggleButton> =
                    gallery_buttons.borrow().iter().filter_map(glib::WeakRef::upgrade).collect();
                for button in buttons {
                    button.set_active(false);
                }
            }
        }
    };
    let select = Rc::new(select);
    for (swatch, (key, ..)) in swatches.iter().zip(PRESETS) {
        let (choice, select) = (choice.clone(), select.clone());
        swatch.connect_toggled(move |s| {
            if s.is_active() {
                *choice.borrow_mut() = BackgroundChoice::Background(Background::color(key));
                select("preset");
            }
        });
    }

    let color_dialog = gtk::ColorDialog::builder().title(gettext("Board Color")).with_alpha(false).modal(true).build();
    let color_button = gtk::ColorDialogButton::builder().dialog(&color_dialog).valign(gtk::Align::Center).build();
    let (r, g, b) = current.rgb();
    color_button.set_rgba(&gtk::gdk::RGBA::new(f32::from(r) / 255.0, f32::from(g) / 255.0, f32::from(b) / 255.0, 1.0));
    color_button.update_property(&[gtk::accessible::Property::Label(&gettext("Custom Color"))]);
    {
        let (choice, select) = (choice.clone(), select.clone());
        color_button.connect_rgba_notify(move |button| {
            let rgba = button.rgba();
            let channel = |c: f32| (c.clamp(0.0, 1.0) * 255.0).round() as u8;
            let hex = to_hex((channel(rgba.red()), channel(rgba.green()), channel(rgba.blue())));
            *choice.borrow_mut() = BackgroundChoice::Background(Background::color(&hex));
            select("color");
        });
    }
    let color_row = adw::ActionRow::builder()
        .title(gettext("Custom Color"))
        .subtitle(gettext("Any color, chosen with the color picker"))
        .activatable_widget(&color_button)
        .build();
    color_row.add_suffix(&color_check);
    color_row.add_suffix(&color_button);
    rows.add(&color_row);

    if allow_image {
        let hint = gettext("JPEG, PNG or WebP, up to 10 MB. Needs a connection.");
        let image_row = adw::ActionRow::builder()
            .title(gettext("Image"))
            .subtitle(if matches!(look, Look::Image { .. }) { gettext("Current image") } else { hint })
            .build();
        let choose = gtk::Button::builder().label(gettext("Choose…")).valign(gtk::Align::Center).build();
        image_row.add_suffix(&image_check);
        image_row.add_suffix(&choose);
        image_row.set_activatable_widget(Some(&choose));
        let (choice, select, row) = (choice.clone(), select.clone(), image_row.downgrade());
        choose.connect_clicked(move |button| {
            let filter = gtk::FileFilter::new();
            filter.set_name(Some(&gettext("Images")));
            for mime in BACKGROUND_MIMES {
                filter.add_mime_type(mime);
            }
            let filters = gtk::gio::ListStore::new::<gtk::FileFilter>();
            filters.append(&filter);
            let dialog = gtk::FileDialog::builder()
                .title(gettext("Choose a Background Image"))
                .modal(true)
                .filters(&filters)
                .default_filter(&filter)
                .build();
            let root = button.root().and_downcast::<gtk::Window>();
            let (choice, select, row) = (choice.clone(), select.clone(), row.clone());
            glib::spawn_future_local(async move {
                let Ok(file) = dialog.open_future(root.as_ref()).await else { return };
                let Ok((bytes, _)) = file.load_contents_future().await else {
                    toast(&gettext("The file could not be read"));
                    return;
                };
                if bytes.len() > BACKGROUND_MAX_BYTES {
                    toast(&gettext("The image is too big: it can be up to 10 MB"));
                    return;
                }
                let name = file
                    .basename()
                    .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                    .unwrap_or_else(|| "image".to_owned());
                let (content_type, _) = gtk::gio::content_type_guess(Some(&name), Some(&*bytes));
                let mime =
                    gtk::gio::content_type_get_mime_type(&content_type).map(|m| m.to_string()).unwrap_or_default();
                if !BACKGROUND_MIMES.contains(&mime.as_str()) {
                    toast(&gettext("Choose an image in JPEG, PNG or WebP"));
                    return;
                }
                if let Some(row) = row.upgrade() {
                    row.set_subtitle(&glib::markup_escape_text(&name));
                }
                *choice.borrow_mut() = BackgroundChoice::Image { name, bytes: glib::Bytes::from(&bytes[..]), mime };
                select("image");
            });
        });
        rows.add(&image_row);
    }
    let widget = gtk::Box::new(gtk::Orientation::Vertical, 12);
    widget.append(&group);
    if allow_image {
        widget.append(&gallery_group(session, &choice, &select, &gallery_buttons));
    }
    widget.append(&rows);
    BackgroundPicker { widget, choice }
}

/// Galería de ilustraciones del servidor (docs/personalizacion.md#galería-de-fondos): las
/// miniaturas se piden al abrir los ajustes y se guardan en caché; sin conexión, solo un aviso.
fn gallery_group(
    session: &Session,
    choice: &Rc<RefCell<BackgroundChoice>>,
    select: &Rc<impl Fn(&str) + 'static>,
    buttons: &Rc<RefCell<Vec<glib::WeakRef<gtk::ToggleButton>>>>,
) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title(gettext("Gallery"))
        .description(gettext("Illustrations included with Aediles"))
        .build();
    let flow = gtk::FlowBox::builder()
        .max_children_per_line(4)
        .min_children_per_line(2)
        .selection_mode(gtk::SelectionMode::None)
        .row_spacing(6)
        .column_spacing(6)
        .homogeneous(true)
        .build();
    let status =
        gtk::Label::builder().label(gettext("Loading the gallery…")).xalign(0.0).css_classes(["dimmed"]).build();
    group.add(&status);
    group.add(&flow);
    let (session, choice, select, buttons) = (session.clone(), choice.clone(), select.clone(), buttons.clone());
    let (flow_weak, status_weak) = (flow.downgrade(), status.downgrade());
    glib::spawn_future_local(async move {
        let api = session.api();
        let result = run(async move { api.background_gallery().await }).await;
        let (Some(flow), Some(status)) = (flow_weak.upgrade(), status_weak.upgrade()) else { return };
        let items = match result {
            Ok(items) if !items.is_empty() => items,
            Ok(_) => {
                status.set_label(&gettext("This server has no gallery"));
                return;
            }
            Err(_) => {
                status.set_label(&gettext("The gallery is shown with a connection."));
                return;
            }
        };
        status.set_visible(false);
        for item in items {
            let picture = gtk::Picture::builder()
                .content_fit(gtk::ContentFit::Cover)
                .width_request(112)
                .height_request(70)
                .can_shrink(true)
                .build();
            picture.add_css_class("gallery-thumbnail");
            // El tamaño natural de la imagen es el de la miniatura (640 px): se limita a 112
            let clamp = adw::Clamp::builder().maximum_size(112).tightening_threshold(112).child(&picture).build();
            let button = gtk::ToggleButton::builder().child(&clamp).tooltip_text(&item.name).build();
            button.add_css_class("gallery-item");
            button.update_property(&[gtk::accessible::Property::Label(&item.name)]);
            if let Some(first) = buttons.borrow().first().and_then(glib::WeakRef::upgrade) {
                button.set_group(Some(&first));
            }
            buttons.borrow_mut().push(button.downgrade());
            let picture_weak = picture.downgrade();
            session.texture(&item.thumbnail_url, move |texture| {
                if let Some(picture) = picture_weak.upgrade() {
                    picture.set_paintable(Some(&texture));
                }
            });
            let (choice, select, id) = (choice.clone(), select.clone(), item.id.clone());
            button.connect_toggled(move |b| {
                if b.is_active() {
                    *choice.borrow_mut() = BackgroundChoice::Gallery(id.clone());
                    select("gallery");
                }
            });
            flow.insert(&button, -1);
        }
    });
    group
}

/// Fondo que se manda al servidor al guardar los ajustes (necesita conexión).
enum Upload {
    Image(String, glib::Bytes, String),
    Gallery(String),
}

/// Visibilidades de un tablero, en el orden del selector.
const VISIBILITIES: [&str; 3] = ["private", "workspace", "public"];

fn visibility_hint(visibility: &str) -> String {
    match visibility {
        "workspace" => gettext("The whole workspace can see and join it"),
        "public" => gettext("Anyone with an account"),
        _ => gettext("Only board members"),
    }
}

/// Ajustes de tablero que son interruptores (`settings`), con su título y su explicación.
fn board_switches() -> [(&'static str, String, String); 3] {
    [
        (
            "show_covers",
            gettext("Show Covers"),
            gettext("Cover images on the front of cards. Color covers are always shown."),
        ),
        (
            "members_can_invite",
            gettext("Members Can Invite"),
            gettext("Not only administrators can invite people to the board"),
        ),
        ("observers_can_comment", gettext("Observers Can Comment"), gettext("Observers can also comment and react")),
    ]
}

/// Nombre, descripción y fondo del tablero (administradores; funcionan sin conexión), y sus
/// opciones: portadas, quién invita y comenta, visibilidad y plantilla (REST, con conexión).
#[allow(clippy::too_many_lines)]
pub fn board_settings(session: &Session, board_id: &str, parent: &impl IsA<gtk::Widget>) {
    let Some(board) = session.replica().boards.get(board_id).cloned() else { return };
    let name = adw::EntryRow::builder().title(gettext("Name")).text(&board.name).build();
    let description = adw::EntryRow::builder()
        .title(gettext("Description"))
        .text(board.description.clone().unwrap_or_default())
        .build();
    let group = adw::PreferencesGroup::new();
    group.add(&name);
    group.add(&description);
    let picker = background_picker(session, &board.background, true);
    // Opciones: son ajustes del tablero (REST, necesitan conexión)
    let options = adw::PreferencesGroup::builder().title(gettext("Options")).build();
    let setting = |key: &str| board.settings.get(key).and_then(serde_json::Value::as_bool).unwrap_or(true);
    let switches: Vec<(&'static str, adw::SwitchRow, bool)> = board_switches()
        .into_iter()
        .map(|(key, title, subtitle)| {
            let row = adw::SwitchRow::builder().title(title).subtitle(subtitle).active(setting(key)).build();
            options.add(&row);
            (key, row, setting(key))
        })
        .collect();
    let visibility_names = [gettext("Private"), gettext("Workspace"), gettext("Public")];
    let visibility = adw::ComboRow::builder()
        .title(gettext("Visibility"))
        .model(&gtk::StringList::new(&visibility_names.iter().map(String::as_str).collect::<Vec<_>>()))
        .build();
    let current_visibility = VISIBILITIES.iter().position(|v| *v == board.visibility).unwrap_or(0);
    visibility.set_selected(u32::try_from(current_visibility).unwrap_or(0));
    // En la lista desplegada, cada visibilidad con lo que significa
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
        let content = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(2).hexpand(true).build();
        content.append(&gtk::Label::builder().xalign(0.0).build());
        content.append(
            &gtk::Label::builder()
                .xalign(0.0)
                .wrap(true)
                .max_width_chars(30)
                .css_classes(["caption", "dimmed"])
                .build(),
        );
        // La marca de la elegida, como en la lista de serie
        let check = gtk::Image::builder().icon_name("object-select-symbolic").valign(gtk::Align::Center).build();
        item.bind_property("selected", &check, "visible").sync_create().build();
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        row.append(&content);
        row.append(&check);
        item.set_child(Some(&row));
    });
    let names = visibility_names.clone();
    factory.connect_bind(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
        let index = item.position() as usize;
        let Some(content) = item.child().and_then(|row| row.first_child()) else { return };
        if let Some(name) = content.first_child().and_downcast::<gtk::Label>() {
            name.set_label(names.get(index).map_or("", String::as_str));
        }
        if let Some(hint) = content.last_child().and_downcast::<gtk::Label>() {
            hint.set_label(&visibility_hint(VISIBILITIES.get(index).copied().unwrap_or("private")));
        }
    });
    visibility.set_list_factory(Some(&factory));
    options.add(&visibility);
    let template = adw::SwitchRow::builder()
        .title(gettext("Use as Template"))
        .subtitle(gettext("Offered when creating boards, to start with its lists, labels, fields and cards"))
        .active(board.is_template)
        .build();
    options.add(&template);
    if session.connection() != crate::session::Connection::Online {
        options.set_sensitive(false);
        options.set_description(Some(&gettext("Changing the options needs a connection.")));
    }
    let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
    content.append(&group);
    content.append(&picker.widget);
    content.append(&options);
    let (dialog, ok) = form_dialog(&gettext("Board Settings"), &gettext("Save"), &content);
    let (s, id, weak, choice) = (session.clone(), board_id.to_owned(), dialog.downgrade(), picker.choice);
    ok.connect_clicked(move |button| {
        let new_name = name.text().trim().to_owned();
        if new_name.is_empty() {
            return;
        }
        // Solo lo que cambia de las opciones, en una petición
        let mut rest = serde_json::Map::new();
        let mut settings = serde_json::Map::new();
        for (key, row, initial) in &switches {
            if row.is_active() != *initial {
                settings.insert((*key).to_owned(), json!(row.is_active()));
            }
        }
        if !settings.is_empty() {
            rest.insert("settings".into(), serde_json::Value::Object(settings));
        }
        let chosen = VISIBILITIES.get(visibility.selected() as usize).copied().unwrap_or("private");
        if chosen != board.visibility {
            rest.insert("visibility".into(), json!(chosen));
        }
        if template.is_active() != board.is_template {
            rest.insert("is_template".into(), json!(template.is_active()));
        }
        if !rest.is_empty() {
            let (s, id, body) = (s.clone(), id.clone(), serde_json::Value::Object(rest));
            glib::spawn_future_local(async move {
                let (api, board) = (s.api(), id.clone());
                match run(async move { api.update_board_rest(&board, &body).await }).await {
                    Ok(value) => s.apply(|r| r.upsert("board", value, true)),
                    Err(e) if e.is_transient() => toast(&gettext("Changing the options needs a connection.")),
                    Err(e) => toast(&e.to_string()),
                }
            });
        }
        let text = description.text().trim().to_owned();
        let mut changes = json!({
            "name": new_name,
            "description": if text.is_empty() { None } else { Some(text) },
        });
        let image = match choice.borrow().clone() {
            // Solo si cambia: la imagen que ya tiene no se vuelve a mandar
            BackgroundChoice::Background(chosen) => {
                if chosen.look() != board.background.look() {
                    changes["background"] = json!({ "type": "color", "value": chosen.value });
                }
                None
            }
            BackgroundChoice::Image { name, bytes, mime } => Some(Upload::Image(name, bytes, mime)),
            BackgroundChoice::Gallery(gallery) => Some(Upload::Gallery(gallery)),
        };
        s.apply(|r| r.update_board(&id, changes));
        let Some(upload) = image else {
            if let Some(d) = weak.upgrade() {
                d.close();
            }
            return;
        };
        // La imagen se sube ahora (necesita conexión); el diálogo espera abierto
        button.set_sensitive(false);
        // Mismo ancho con el indicador que con el texto
        button.set_size_request(button.width(), -1);
        button.set_child(Some(&adw::Spinner::new()));
        button.update_property(&[gtk::accessible::Property::Label(&gettext("Uploading the image…"))]);
        let (s, id, weak, button) = (s.clone(), id.clone(), weak.clone(), button.clone());
        glib::spawn_future_local(async move {
            let api = s.api();
            let board = id.clone();
            let result = run(async move {
                match upload {
                    Upload::Image(name, bytes, mime) => {
                        api.upload_board_background(&board, &name, bytes.to_vec(), &mime).await
                    }
                    Upload::Gallery(gallery) => api.set_board_background_gallery(&board, &gallery).await,
                }
            })
            .await;
            button.set_label(&gettext("Save"));
            button.set_size_request(-1, -1);
            button.set_sensitive(true);
            match result {
                Ok(value) => {
                    s.apply(|r| r.upsert("board", value, true));
                    if let Some(d) = weak.upgrade() {
                        d.close();
                    }
                }
                Err(e) => toast(&upload_error(&e, &gettext("Changing the background image needs a connection"))),
            }
        });
    });
    dialog.present(Some(parent));
}

/// Miembros del tablero. Quien puede invitar (los administradores, y los miembros si el tablero
/// lo permite, como comprueba la API) añade aquí a gente del espacio de trabajo o invita por
/// correo o por nombre de usuario; las dos cosas van por REST y necesitan conexión. Los roles se cambian en la web.
pub fn board_members(session: &Session, board_id: &str, parent: &impl IsA<gtk::Widget>) {
    let Some(board) = session.replica().boards.get(board_id).cloned() else { return };
    let members = session.replica().members_of(board_id);
    let group = adw::PreferencesGroup::new();
    if board.is_admin() {
        group.set_description(Some(&gettext("Roles are changed from the web application.")));
    }
    for member in &members {
        group.add(&member_row(session, member));
    }
    let page = adw::PreferencesPage::new();
    page.add(&group);
    let toasts = adw::ToastOverlay::new();
    let can_invite = board.is_admin()
        || (board.my_role.as_deref() == Some("member")
            && board.settings.get("members_can_invite").and_then(serde_json::Value::as_bool).unwrap_or(true));
    if can_invite {
        let offline = session.connection() != crate::session::Connection::Online;
        let candidates = Candidates::new(session, &board, &members, &group, &toasts);
        let mut groups: Vec<adw::PreferencesGroup> = candidates.iter().map(|c| c.group.clone()).collect();
        groups.push(invite(session, &board, &group, candidates, &toasts));
        // Sin conexión, todo desactivado y el aviso una sola vez, en el primer grupo
        if offline && let Some(first) = groups.first() {
            first.set_description(Some(&gettext("Adding people needs a connection.")));
        }
        for added in &groups {
            added.set_sensitive(!offline);
            page.add(added);
        }
    }
    toasts.set_child(Some(&page));
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&toasts));
    let height = if can_invite { 620 } else { 480 };
    let dialog = adw::Dialog::builder()
        .title(gettext("Members"))
        .content_width(440)
        .content_height(height)
        .child(&toolbar)
        .build();
    dialog.present(Some(parent));
}

fn role_name(role: &str) -> String {
    match role {
        "admin" => gettext("Administrator"),
        "observer" => gettext("Observer"),
        _ => gettext("Member"),
    }
}

fn member_row(session: &Session, member: &BoardMember) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(glib::markup_escape_text(&member.user.name))
        .subtitle(fill(
            &gettext("@{username} · {role}"),
            &[("username", &member.user.username), ("role", &role_name(&member.role))],
        ))
        .build();
    row.add_prefix(&avatar(session, &member.user, 32));
    // A los demás se les puede denunciar y bloquear
    if let Some(menu) = crate::widgets::moderation::person_menu(session, &member.user) {
        row.add_suffix(&menu);
    }
    row
}

/// El fallo al añadir o invitar: sin red, el aviso de siempre; si no, el mensaje de la API (ya
/// traducido), que dice por qué (correo no válido, límite de invitaciones…).
fn invite_error(error: &aediles_core::Error) -> String {
    if matches!(error, aediles_core::Error::Network(_) | aediles_core::Error::Certificate(_)) {
        gettext("Adding people needs a connection.")
    } else {
        error.to_string()
    }
}

fn show_toast(toasts: &adw::ToastOverlay, text: &str) {
    toasts.add_toast(adw::Toast::new(&glib::markup_escape_text(text)));
}

/// Gente del espacio de trabajo que aún no está en el tablero, cada una con su botón para
/// añadirla. Al añadirla pasa a la lista de miembros.
struct Candidates {
    group: adw::PreferencesGroup,
    rows: RefCell<HashMap<Id, adw::ActionRow>>,
}

impl Candidates {
    /// `None` si no queda nadie por añadir.
    fn new(
        session: &Session,
        board: &Board,
        members: &[BoardMember],
        member_group: &adw::PreferencesGroup,
        toasts: &adw::ToastOverlay,
    ) -> Option<Rc<Candidates>> {
        let mut people: Vec<_> = session
            .replica()
            .workspace_members
            .values()
            .filter(|m| m.workspace_id == board.workspace_id && !members.iter().any(|b| b.user.id == m.user.id))
            .cloned()
            .collect();
        if people.is_empty() {
            return None;
        }
        people.sort_by_key(|m| m.user.name.to_lowercase());
        let group = adw::PreferencesGroup::builder()
            .title(gettext("From the Workspace"))
            .description(gettext("They join the board right away, as members."))
            .build();
        let candidates = Rc::new(Candidates { group, rows: RefCell::new(HashMap::new()) });
        for person in people {
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&person.user.name))
                .subtitle(format!("@{}", person.user.username))
                .build();
            row.add_prefix(&avatar(session, &person.user, 32));
            let add = gtk::Button::builder().label(gettext("Add")).valign(gtk::Align::Center).build();
            add.update_property(&[gtk::accessible::Property::Label(&fill(
                &gettext("Add {name} to the board"),
                &[("name", &person.user.name)],
            ))]);
            let (s, board_id, user_id) = (session.clone(), board.id.clone(), person.user.id.clone());
            let (weak, members_weak, toasts) = (Rc::downgrade(&candidates), member_group.downgrade(), toasts.clone());
            add.connect_clicked(move |button| {
                button.set_sensitive(false);
                let (s, board_id, user_id, button) = (s.clone(), board_id.clone(), user_id.clone(), button.clone());
                let (weak, members_weak, toasts) = (weak.clone(), members_weak.clone(), toasts.clone());
                glib::spawn_future_local(async move {
                    let api = s.api();
                    match run(async move { api.add_board_member(&board_id, &user_id).await }).await {
                        Ok(member) => member_added(&s, &member, members_weak.upgrade(), weak.upgrade()),
                        Err(e) => {
                            button.set_sensitive(true);
                            show_toast(&toasts, &invite_error(&e));
                        }
                    }
                });
            });
            row.add_suffix(&add);
            if let Some(menu) = crate::widgets::moderation::person_menu(session, &person.user) {
                row.add_suffix(&menu);
            }
            candidates.group.add(&row);
            candidates.rows.borrow_mut().insert(person.user.id, row);
        }
        Some(candidates)
    }

    fn remove(&self, user_id: &str) {
        if let Some(row) = self.rows.borrow_mut().remove(user_id) {
            self.group.remove(&row);
        }
        self.group.set_visible(!self.rows.borrow().is_empty());
    }
}

/// Alguien ha entrado en el tablero: a la réplica y de las personas por añadir a los miembros.
fn member_added(
    session: &Session,
    member: &BoardMember,
    members: Option<adw::PreferencesGroup>,
    candidates: Option<Rc<Candidates>>,
) {
    if let Ok(value) = serde_json::to_value(member) {
        session.apply(|r| r.upsert("board_member", value, true));
    }
    if let Some(candidates) = candidates {
        candidates.remove(&member.user.id);
    }
    if let Some(members) = members {
        members.add(&member_row(session, member));
    }
}

/// Invitación por correo o por nombre de usuario, con su rol (administrador solo si quien invita
/// lo es, como exige la API). La persona recibe un enlace para unirse y, si ya tiene cuenta, un
/// aviso; quien ya es del espacio de trabajo entra directamente. El envío es un botón de verdad
/// bajo los campos: como fila (`AdwButtonRow`) se confundía con la lista.
fn invite(
    session: &Session,
    board: &Board,
    members: &adw::PreferencesGroup,
    candidates: Option<Rc<Candidates>>,
    toasts: &adw::ToastOverlay,
) -> adw::PreferencesGroup {
    let who =
        adw::EntryRow::builder().title(gettext("Email or @username")).input_purpose(gtk::InputPurpose::Email).build();
    let mut roles = vec![("member", gettext("Member")), ("observer", gettext("Observer"))];
    if board.is_admin() {
        roles.push(("admin", gettext("Administrator")));
    }
    let names: Vec<&str> = roles.iter().map(|(_, name)| name.as_str()).collect();
    let role = adw::ComboRow::builder().title(gettext("Role")).model(&gtk::StringList::new(&names)).build();
    let group = adw::PreferencesGroup::builder()
        .title(gettext("Invite"))
        .description(gettext(
            "They get an email with a link to join, valid for 7 days, and a notification if they already use Aediles.",
        ))
        .build();
    group.add(&who);
    group.add(&role);
    let send = gtk::Button::builder()
        .label(gettext("Send Invitation"))
        .css_classes(["pill", "suggested-action"])
        .halign(gtk::Align::Center)
        .margin_top(18)
        .sensitive(false)
        .build();
    // Lo que no es una fila va debajo de la lista del grupo
    group.add(&send);
    let weak = send.downgrade();
    who.connect_changed(move |entry| {
        if let Some(send) = weak.upgrade() {
            send.set_sensitive(Invitee::parse(&entry.text()).is_some());
        }
    });
    let (s, board_id, toasts) = (session.clone(), board.id.clone(), toasts.clone());
    let keys: Vec<&'static str> = roles.iter().map(|(key, _)| *key).collect();
    let (entry_weak, role_weak, members_weak) = (who.downgrade(), role.downgrade(), members.downgrade());
    send.connect_clicked(move |button| {
        let (Some(entry), Some(role)) = (entry_weak.upgrade(), role_weak.upgrade()) else { return };
        let Some(invitee) = Invitee::parse(&entry.text()) else { return };
        let written = entry.text().trim().to_owned();
        let chosen = keys.get(role.selected() as usize).copied().unwrap_or("member");
        button.set_sensitive(false);
        let (s, board_id, toasts, button) = (s.clone(), board_id.clone(), toasts.clone(), button.clone());
        let (members, candidates) = (members_weak.upgrade(), candidates.clone());
        glib::spawn_future_local(async move {
            let api = s.api();
            match run(async move { api.invite_to_board(&board_id, &invitee, chosen).await }).await {
                Ok(outcome) => {
                    // Al vaciarlo, el botón queda desactivado
                    entry.set_text("");
                    let text = match outcome {
                        Invited::Sent => fill(&gettext("Invitation sent to {who}"), &[("who", &written)]),
                        Invited::Added(member) => {
                            member_added(&s, &member, members, candidates);
                            fill(&gettext("{name} is now on the board"), &[("name", &member.user.name)])
                        }
                    };
                    show_toast(&toasts, &text);
                }
                Err(e) => {
                    button.set_sensitive(true);
                    show_toast(&toasts, &invite_error(&e));
                }
            }
        });
    });
    // Intro en el campo envía, como el botón
    let weak = send.downgrade();
    who.connect_entry_activated(move |_| {
        if let Some(send) = weak.upgrade().filter(gtk::prelude::WidgetExt::is_sensitive) {
            send.emit_clicked();
        }
    });
    group
}

/// Tarjetas y listas archivadas del tablero, con opción de restaurarlas (necesita conexión para verlas).
pub fn archived_items(session: &Session, board_id: &str, parent: &impl IsA<gtk::Widget>) {
    let page = adw::PreferencesPage::new();
    let cards = adw::PreferencesGroup::builder().title(gettext("Cards")).build();
    let lists = adw::PreferencesGroup::builder().title(gettext("Lists")).build();
    page.add(&cards);
    page.add(&lists);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&page));
    let dialog = adw::Dialog::builder()
        .title(gettext("Archived Items"))
        .content_width(460)
        .content_height(560)
        .child(&toolbar)
        .build();
    dialog.present(Some(parent));

    let (s, id) = (session.clone(), board_id.to_owned());
    glib::spawn_future_local(async move {
        let (api, card_path, list_path) =
            (s.api(), format!("boards/{id}/archived-cards"), format!("boards/{id}/archived-lists"));
        let result = run(async move {
            let cards: serde_json::Value = api.get(&card_path).await?;
            let lists: serde_json::Value = api.get(&list_path).await?;
            Ok((cards, lists))
        })
        .await;
        let Ok((card_values, list_values)) = result else {
            cards.set_description(Some(&gettext("Archived items are shown with a connection.")));
            return;
        };
        let items = |v: &serde_json::Value| v.get("data").and_then(|d| d.as_array()).cloned().unwrap_or_default();
        let (card_items, list_items) = (items(&card_values), items(&list_values));
        if card_items.is_empty() {
            cards.set_description(Some(&gettext("No archived cards")));
        }
        if list_items.is_empty() {
            lists.set_description(Some(&gettext("No archived lists")));
        }
        for (group, values, entity) in [(&cards, card_items, "card"), (&lists, list_items, "list")] {
            for value in values {
                let title = value
                    .get(if entity == "card" { "title" } else { "name" })
                    .and_then(|t| t.as_str())
                    .unwrap_or_default();
                let row = adw::ActionRow::builder().title(glib::markup_escape_text(title)).build();
                let restore = gtk::Button::builder().label(gettext("Restore")).valign(gtk::Align::Center).build();
                let (s, group_weak, row_weak) = (s.clone(), group.downgrade(), row.downgrade());
                restore.connect_clicked(move |_| {
                    let Some(item_id) = value.get("id").and_then(|i| i.as_str()).map(str::to_owned) else { return };
                    let value = value.clone();
                    s.apply(|r| {
                        r.upsert(entity, value, false);
                        if entity == "card" {
                            r.archive_card(&item_id, false);
                        } else {
                            r.archive_list(&item_id, false);
                        }
                    });
                    if let (Some(group), Some(row)) = (group_weak.upgrade(), row_weak.upgrade()) {
                        group.remove(&row);
                    }
                });
                row.add_suffix(&restore);
                group.add(&row);
            }
        }
    });
}

pub fn delete_board(session: &Session, board_id: &str, parent: &impl IsA<gtk::Widget>) {
    let name = session.replica().boards.get(board_id).map(|b| b.name.clone()).unwrap_or_default();
    let (s, id, name_for_delete) = (session.clone(), board_id.to_owned(), name.clone());
    confirm(
        parent,
        &gettext("Delete Board?"),
        &fill(
            &gettext(
                "“{board}”, its lists and all its cards will be deleted for everyone. It can be restored from Deleted Boards for 90 days.",
            ),
            &[("board", &name)],
        ),
        &gettext("Delete"),
        move || {
            let (s, id, name) = (s.clone(), id.clone(), name_for_delete.clone());
            glib::spawn_future_local(async move {
                let (api, board) = (s.api(), id.clone());
                match run(async move { api.delete_board(&board, &name).await }).await {
                    Ok(()) => {
                        crate::window::open_inbox();
                        s.apply(|r| r.purge_board(&id));
                        toast(&gettext("Board deleted"));
                    }
                    Err(e) if e.is_transient() => toast(&gettext("Deleting a board needs a connection")),
                    Err(e) => toast(&e.to_string()),
                }
            });
        },
    );
}

/// Borrar un espacio de trabajo con todos sus tableros (solo sus administradores, con conexión).
/// Como no se puede deshacer desde la aplicación, se pide escribir su nombre, igual que el servidor.
pub fn delete_workspace(session: &Session, workspace_id: &str, parent: &impl IsA<gtk::Widget>) {
    let (name, boards) = {
        let r = session.replica();
        let name = r.workspaces.get(workspace_id).map(|w| w.name.clone()).unwrap_or_default();
        // Todos sus tableros, también los cerrados
        let boards = r.boards.values().filter(|b| b.workspace_id == workspace_id).count();
        (name, boards)
    };
    let body = if boards == 0 {
        fill(
            &gettext("“{workspace}” will be deleted for everyone. This cannot be undone from the app."),
            &[("workspace", &name)],
        )
    } else {
        fill(
            &ngettext(
                "“{workspace}” and its board will be deleted for everyone, with all its lists and cards. This cannot be undone from the app.",
                "“{workspace}” and its {count} boards will be deleted for everyone, with all their lists and cards. This cannot be undone from the app.",
                u32::try_from(boards).unwrap_or(u32::MAX),
            ),
            &[("workspace", &name), ("count", &boards.to_string())],
        )
    };
    let alert = adw::AlertDialog::new(Some(&gettext("Delete Workspace?")), Some(&body));
    let entry = adw::EntryRow::builder()
        // El título de la fila interpreta marcado
        .title(glib::markup_escape_text(&fill(&gettext("Type “{workspace}” to confirm"), &[("workspace", &name)])))
        .build();
    let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
    list.add_css_class("boxed-list");
    list.append(&entry);
    alert.set_extra_child(Some(&list));
    alert.add_response("cancel", &gettext("Cancel"));
    alert.add_response("delete", &gettext("_Delete"));
    alert.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
    alert.set_response_enabled("delete", false);
    alert.set_default_response(Some("cancel"));
    alert.set_close_response("cancel");
    // El botón solo se activa con el nombre escrito tal cual (sin contar espacios a los lados)
    let (alert_weak, expected) = (alert.downgrade(), name.clone());
    entry.connect_changed(move |entry| {
        if let Some(alert) = alert_weak.upgrade() {
            alert.set_response_enabled("delete", !expected.is_empty() && entry.text().trim() == expected);
        }
    });
    let (s, id) = (session.clone(), workspace_id.to_owned());
    alert.connect_response(Some("delete"), move |_, _| {
        let (s, id, name) = (s.clone(), id.clone(), name.clone());
        glib::spawn_future_local(async move {
            let (api, workspace, confirm) = (s.api(), id.clone(), name.clone());
            match run(async move { api.delete_workspace(&workspace, &confirm).await }).await {
                Ok(()) => {
                    // Si se estaba viendo uno de sus tableros, a la bandeja (sin el aviso de
                    // «ya no tienes acceso» que daría la purga)
                    let viewing = crate::window::current_board()
                        .is_some_and(|board| s.replica().boards.get(&board).is_some_and(|b| b.workspace_id == id));
                    if viewing {
                        crate::window::open_inbox();
                    }
                    s.apply(|r| r.purge_workspace(&id));
                    toast(&fill(&gettext("Workspace “{workspace}” deleted"), &[("workspace", &name)]));
                }
                Err(e) if e.is_transient() => toast(&gettext("Deleting a workspace needs a connection")),
                Err(e) => toast(&e.to_string()),
            }
        });
    });
    alert.present(Some(parent));
    entry.grab_focus();
}

/// Usar un tablero como plantilla o dejar de hacerlo (docs/personalizacion.md#plantillas-de-tablero;
/// necesita conexión y administrar el tablero, que comprueba la API).
pub fn set_board_template(session: &Session, board_id: &str, template: bool) {
    let (s, id) = (session.clone(), board_id.to_owned());
    glib::spawn_future_local(async move {
        let (api, board) = (s.api(), id.clone());
        let body = json!({ "is_template": template });
        match run(async move { api.update_board_rest(&board, &body).await }).await {
            Ok(value) => {
                s.apply(|r| r.upsert("board", value, true));
                toast(&if template {
                    gettext("The board is now a template")
                } else {
                    gettext("The board is no longer a template")
                });
            }
            Err(e) if e.is_transient() => toast(&gettext("Changing the options needs a connection.")),
            Err(e) => toast(&e.to_string()),
        }
    });
}

/// Crear un tablero (necesita conexión: lo crea el servidor con sus listas iniciales).
pub fn create_board(session: &Session, parent: &impl IsA<gtk::Widget>) {
    create_board_from(session, None, parent);
}

/// Cómo empieza el tablero que se va a crear.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Start {
    Blank,
    /// Una plantilla incluida en el servidor (clave y nombre).
    Template(String, String),
    /// Copia de un tablero: una plantilla del usuario o el tablero de partida.
    Copy(String, String),
}

/// Fila con un botón de opción, para elegir cómo empieza el tablero; `image` (la miniatura o el
/// color) va detrás del botón.
fn start_row(
    title: &str,
    subtitle: &str,
    group: Option<&gtk::CheckButton>,
    image: Option<&gtk::Widget>,
) -> (adw::ActionRow, gtk::CheckButton) {
    let check = gtk::CheckButton::builder().valign(gtk::Align::Center).build();
    if let Some(group) = group {
        check.set_group(Some(group));
    }
    let row = adw::ActionRow::builder()
        .title(glib::markup_escape_text(title))
        .subtitle(glib::markup_escape_text(subtitle))
        .subtitle_lines(3)
        .activatable_widget(&check)
        .build();
    // Cada prefijo se pone delante de los anteriores
    if let Some(image) = image {
        row.add_prefix(image);
    }
    row.add_prefix(&check);
    (row, check)
}

/// Crear un tablero en blanco, a partir de una plantilla (incluida o propia) o como copia de
/// `source` (docs/personalizacion.md#plantillas-de-tablero). Las plantillas incluidas se piden al
/// servidor al abrir el diálogo; sin conexión solo se ofrece el tablero en blanco, porque crear
/// un tablero la necesita igualmente.
#[allow(clippy::too_many_lines)]
pub fn create_board_from(session: &Session, source: Option<&str>, parent: &impl IsA<gtk::Widget>) {
    let (workspaces, mut sources) = {
        let r = session.replica();
        (r.sorted_workspaces(), r.board_templates())
    };
    if workspaces.is_empty() {
        create_workspace(session, parent);
        return;
    }
    let online = session.connection() == crate::session::Connection::Online;
    // Plantillas propias y, al copiar, el tablero de partida aunque no sea plantilla
    let from = source.and_then(|id| session.replica().boards.get(id).cloned());
    if let Some(board) = &from
        && !board.is_template
    {
        sources.insert(0, board.clone());
    }
    let workspace_names: std::collections::HashMap<String, String> =
        workspaces.iter().map(|w| (w.id.clone(), w.name.clone())).collect();
    let name = adw::EntryRow::builder().title(gettext("Name")).activates_default(true).build();
    let names: Vec<&str> = workspaces.iter().map(|w| w.name.as_str()).collect();
    let workspace = adw::ComboRow::builder().title(gettext("Workspace")).model(&gtk::StringList::new(&names)).build();
    if let Some(index) = from.as_ref().and_then(|b| workspaces.iter().position(|w| w.id == b.workspace_id)) {
        workspace.set_selected(u32::try_from(index).unwrap_or(0));
    }
    let group = adw::PreferencesGroup::new();
    group.add(&name);
    group.add(&workspace);

    let start = Rc::new(RefCell::new(Start::Blank));
    // Nombre que se puso solo al elegir: se cambia al elegir otra opción si nadie lo ha tocado
    let autofilled = Rc::new(RefCell::new(String::new()));
    let keep_cards =
        adw::SwitchRow::builder().title(gettext("Also Copy the Cards")).active(true).visible(false).build();
    let hint = gtk::Label::builder()
        .label(gettext("Unless you choose another one, the board keeps the background of what it starts with."))
        .wrap(true)
        .xalign(0.0)
        .css_classes(["dimmed", "caption"])
        .visible(false)
        .build();
    let choose = {
        let (start, autofilled, name, keep_cards, hint) =
            (start.clone(), autofilled.clone(), name.clone(), keep_cards.clone(), hint.clone());
        Rc::new(move |choice: Start| {
            let suggested = match &choice {
                Start::Blank => String::new(),
                Start::Template(_, title) => title.clone(),
                Start::Copy(_, title) => title.clone(),
            };
            let current = name.text().to_string();
            if current.trim().is_empty() || current == *autofilled.borrow() {
                name.set_text(&suggested);
                autofilled.replace(suggested);
            }
            keep_cards.set_visible(matches!(choice, Start::Copy(..)));
            hint.set_visible(!matches!(choice, Start::Blank));
            start.replace(choice);
        })
    };

    // En blanco
    let start_group = adw::PreferencesGroup::builder().title(gettext("Start With")).build();
    let (blank_row, blank) =
        start_row(&gettext("Blank Board"), &gettext("Only colored labels, to fill in yourself"), None, None);
    blank.set_active(true);
    start_group.add(&blank_row);
    {
        let choose = choose.clone();
        blank.connect_toggled(move |c| {
            if c.is_active() {
                choose(Start::Blank);
            }
        });
    }

    // Plantillas incluidas: llegan del servidor
    let builtin = adw::PreferencesGroup::builder()
        .title(gettext("Templates"))
        .description(gettext("Ready-made boards included with Aediles"))
        .build();
    let status =
        gtk::Label::builder().label(gettext("Loading the templates…")).xalign(0.0).css_classes(["dimmed"]).build();
    builtin.add(&status);

    // Tus plantillas (y el tablero de partida, al copiar)
    let own = adw::PreferencesGroup::builder().title(gettext("Your Templates")).build();
    let mut preselect: Option<gtk::CheckButton> = None;
    for board in &sources {
        let subtitle = if board.is_template {
            workspace_names.get(&board.workspace_id).cloned().unwrap_or_default()
        } else {
            gettext("A copy of this board")
        };
        let dot = gtk::Box::builder().width_request(16).height_request(16).valign(gtk::Align::Center).build();
        dot.add_css_class(&swatch_class(&board.background));
        dot.add_css_class("sidebar-swatch");
        let (row, check) = start_row(&board.name, &subtitle, Some(&blank), Some(dot.upcast_ref()));
        own.add(&row);
        let title = if board.is_template {
            board.name.clone()
        } else {
            fill(&gettext("{board} (copy)"), &[("board", &board.name)])
        };
        let (choose, id) = (choose.clone(), board.id.clone());
        check.connect_toggled(move |c| {
            if c.is_active() {
                choose(Start::Copy(id.clone(), title.clone()));
            }
        });
        if from.as_ref().is_some_and(|f| f.id == board.id) {
            preselect = Some(check);
        }
    }
    own.add(&keep_cards);
    own.set_visible(!sources.is_empty());

    let shown_background = from.as_ref().map_or_else(|| Background::color("blue"), |b| b.background.clone());
    let picker = background_picker(session, &shown_background, false);
    let background = picker.choice;
    let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
    content.append(&group);
    content.append(&start_group);
    if online {
        content.append(&builtin);
    } else {
        start_group.set_description(Some(&gettext("Templates are available with a connection.")));
    }
    if online || from.is_some() {
        content.append(&own);
    }
    let background_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    background_box.append(&picker.widget);
    background_box.append(&hint);
    content.append(&background_box);
    if let Some(check) = &preselect {
        check.set_active(true);
    }

    if online {
        let (session, blank, choose, builtin, status) =
            (session.clone(), blank.clone(), choose.clone(), builtin.downgrade(), status.downgrade());
        glib::spawn_future_local(async move {
            let api = session.api();
            let result = run(async move {
                let (templates, gallery) = tokio::join!(api.board_templates(), api.background_gallery());
                Ok((templates?, gallery.unwrap_or_default()))
            })
            .await;
            let (Some(group), Some(status)) = (builtin.upgrade(), status.upgrade()) else { return };
            let (templates, gallery) = match result {
                Ok((templates, _)) if templates.is_empty() => {
                    group.set_visible(false);
                    return;
                }
                Ok(found) => found,
                Err(_) => {
                    status.set_label(&gettext("The templates are shown with a connection."));
                    return;
                }
            };
            status.set_visible(false);
            for template in templates {
                let mut subtitle = template.description.clone().unwrap_or_default();
                if !template.lists.is_empty() {
                    if !subtitle.is_empty() {
                        subtitle.push('\n');
                    }
                    subtitle.push_str(&template.lists.join(" · "));
                }
                let picture = gtk::Picture::builder()
                    .content_fit(gtk::ContentFit::Cover)
                    .width_request(64)
                    .height_request(40)
                    .can_shrink(true)
                    .valign(gtk::Align::Center)
                    .build();
                picture.add_css_class("gallery-thumbnail");
                picture.set_accessible_role(gtk::AccessibleRole::Presentation);
                let clamp = adw::Clamp::builder().maximum_size(64).tightening_threshold(64).child(&picture).build();
                let (row, check) = start_row(&template.name, &subtitle, Some(&blank), Some(clamp.upcast_ref()));
                if let Some(url) = template
                    .gallery
                    .as_ref()
                    .and_then(|g| gallery.iter().find(|item| &item.id == g))
                    .map(|item| item.thumbnail_url.clone())
                {
                    let weak = picture.downgrade();
                    session.texture(&url, move |texture| {
                        if let Some(picture) = weak.upgrade() {
                            picture.set_paintable(Some(&texture));
                        }
                    });
                }
                let (choose, key, title) = (choose.clone(), template.key.clone(), template.name.clone());
                check.connect_toggled(move |c| {
                    if c.is_active() {
                        choose(Start::Template(key.clone(), title.clone()));
                    }
                });
                group.add(&row);
            }
        });
    }

    let (dialog, ok) = form_dialog(&gettext("New Board"), &gettext("Create"), &content);
    dialog.set_content_width(480);
    let name_focus = name.clone();
    let (s, weak) = (session.clone(), dialog.downgrade());
    ok.connect_clicked(move |button| {
        let title = name.text().trim().to_owned();
        let Some(ws) = workspaces.get(workspace.selected() as usize) else { return };
        if title.is_empty() {
            name.grab_focus();
            return;
        }
        button.set_sensitive(false);
        let chosen_start = start.borrow().clone();
        // A partir de algo se conserva su fondo (imagen incluida) salvo que se elija otro
        let bg = match &*background.borrow() {
            BackgroundChoice::Background(chosen)
                if chosen_start == Start::Blank || chosen.look() != shown_background.look() =>
            {
                Some(chosen.value.clone())
            }
            _ => None,
        };
        let keep = keep_cards.is_active();
        let (s, weak, button, ws_id) = (s.clone(), weak.clone(), button.clone(), ws.id.clone());
        glib::spawn_future_local(async move {
            let api = s.api();
            let result = run(async move {
                let start = match &chosen_start {
                    Start::Blank => BoardStart::Blank,
                    Start::Template(key, _) => BoardStart::Template(key),
                    Start::Copy(id, _) => BoardStart::Copy { board_id: id, keep_cards: keep },
                };
                api.create_board(&ws_id, &title, bg.as_deref(), start).await
            })
            .await;
            button.set_sensitive(true);
            match result {
                Ok(board) => {
                    let id = board.get("id").and_then(|i| i.as_str()).map(str::to_owned);
                    s.apply(|r| r.upsert("board", board, false));
                    if let Some(d) = weak.upgrade() {
                        d.close();
                    }
                    if let Some(id) = id {
                        open_board(&id);
                    }
                }
                Err(e) if e.is_transient() => toast(&gettext("Creating a board needs a connection")),
                Err(e) => toast(&e.to_string()),
            }
        });
    });
    dialog.present(Some(parent));
    name_focus.grab_focus();
}

pub fn create_workspace(session: &Session, parent: &impl IsA<gtk::Widget>) {
    let (s, parent_widget) = (session.clone(), parent.clone().upcast::<gtk::Widget>());
    ask_text(parent, &gettext("New Workspace"), &gettext("Create"), "", move |title| {
        let (s, parent_widget) = (s.clone(), parent_widget.clone());
        glib::spawn_future_local(async move {
            let api = s.api();
            match run(async move { api.create_workspace(&title).await }).await {
                Ok(workspace) => {
                    s.apply(|r| r.upsert("workspace", workspace, false));
                    s.sync();
                    toast(&gettext("Workspace created"));
                    let _ = parent_widget;
                }
                Err(e) if e.is_transient() => toast(&gettext("Creating a workspace needs a connection")),
                Err(e) => toast(&e.to_string()),
            }
        });
    });
}

/// Adjuntar un enlace a una tarjeta.
pub fn attach_link(session: &Session, card_id: &str, parent: &impl IsA<gtk::Widget>, done: impl Fn() + 'static) {
    let url = adw::EntryRow::builder().title(gettext("Address")).input_purpose(gtk::InputPurpose::Url).build();
    let name = adw::EntryRow::builder().title(gettext("Name (optional)")).activates_default(true).build();
    let group = adw::PreferencesGroup::new();
    group.add(&url);
    group.add(&name);
    let (dialog, ok) = form_dialog(&gettext("Attach a Link"), &gettext("Attach"), &group);
    let (s, id, weak) = (session.clone(), card_id.to_owned(), dialog.downgrade());
    let done = Rc::new(done);
    ok.connect_clicked(move |_| {
        let address = url.text().trim().to_owned();
        let Some(address) = aediles_core::markdown::safe_link(&address).filter(|a| a.starts_with("http")) else {
            url.add_css_class("error");
            return;
        };
        let label = name.text().trim().to_owned();
        let (s, id, weak, done) = (s.clone(), id.clone(), weak.clone(), done.clone());
        glib::spawn_future_local(async move {
            let (api, key) = (s.api(), aediles_core::new_id());
            let result = run(async move { api.upload_attachment(&id, None, Some((label, address)), &key).await }).await;
            match result {
                Ok(_) => {
                    s.sync();
                    done();
                    if let Some(d) = weak.upgrade() {
                        d.close();
                    }
                }
                Err(e) => toast(&upload_error(&e, &gettext("Attaching needs a connection"))),
            }
        });
    });
    dialog.present(Some(parent));
}

// ---- Convertir un elemento de checklist en tarjeta (docs/personalizacion.md) -------------------

/// «Convertir en tarjeta»: elige la lista de destino (la de la tarjeta de origen, si se puede
/// editar) entre los tableros editables. Funciona sin conexión, como el resto de operaciones.
pub fn convert_item(session: &Session, item_id: &str, source_card_id: &str, parent: &impl IsA<gtk::Widget>) {
    let (boards, initial) = {
        let r = session.replica();
        let mut boards: Vec<Board> =
            r.boards.values().filter(|b| b.closed_at.is_none() && b.can_edit()).cloned().collect();
        boards.sort_by_key(|b| b.name.to_lowercase());
        let source = r.cards.get(source_card_id).cloned();
        (boards, source)
    };
    if boards.is_empty() {
        toast(&gettext("There is no board where you can add cards"));
        return;
    }
    let names: Vec<&str> = boards.iter().map(|b| b.name.as_str()).collect();
    let board_row = adw::ComboRow::builder().title(gettext("Board")).model(&gtk::StringList::new(&names)).build();
    let list_row = adw::ComboRow::builder().title(gettext("List")).build();
    let group = adw::PreferencesGroup::builder()
        .description(gettext("The item becomes a card with its text, due date and assignee, and leaves the checklist."))
        .build();
    group.add(&board_row);
    group.add(&list_row);
    let (dialog, ok) = form_dialog(&gettext("Convert to Card"), &gettext("Convert"), &group);

    let lists: Rc<RefCell<Vec<BoardList>>> = Rc::default();
    let boards = Rc::new(boards);
    let update_lists = {
        let (s, lists, list_row, boards, ok) =
            (session.clone(), lists.clone(), list_row.clone(), boards.clone(), ok.clone());
        move |index: u32| {
            let items = boards.get(index as usize).map(|b| s.replica().lists_of(&b.id)).unwrap_or_default();
            let names: Vec<&str> = items.iter().map(|l| l.name.as_str()).collect();
            list_row.set_model(Some(&gtk::StringList::new(&names)));
            list_row.set_sensitive(!items.is_empty());
            ok.set_sensitive(!items.is_empty());
            *lists.borrow_mut() = items;
        }
    };
    // Por defecto, el tablero y la lista de la tarjeta de origen
    let board_index = initial
        .as_ref()
        .and_then(|c| c.board_id.as_ref())
        .and_then(|b| boards.iter().position(|x| &x.id == b))
        .map_or(0, |i| u32::try_from(i).unwrap_or(0));
    board_row.set_selected(board_index);
    update_lists(board_index);
    if let Some(list) = initial.as_ref().and_then(|c| c.list_id.as_ref())
        && let Some(index) = lists.borrow().iter().position(|l| &l.id == list)
    {
        list_row.set_selected(u32::try_from(index).unwrap_or(0));
    }
    board_row.connect_selected_notify(move |row| update_lists(row.selected()));

    let (s, item_id, weak) = (session.clone(), item_id.to_owned(), dialog.downgrade());
    ok.connect_clicked(move |_| {
        let Some(list) = lists.borrow().get(list_row.selected() as usize).map(|l| l.id.clone()) else { return };
        if s.apply(|r| r.convert_item(&item_id, &list)).is_some() {
            toast(&gettext("Card created"));
        }
        if let Some(d) = weak.upgrade() {
            d.close();
        }
    });
    dialog.present(Some(parent));
}

// ---- Exportar un tablero (docs/personalizacion.md#exportar-un-tablero) ----------------------------

/// «Exportar…»: JSON completo o CSV para una hoja de cálculo, guardado con el portal de ficheros.
pub fn export_board(session: &Session, board_id: &str, parent: &impl IsA<gtk::Widget>) {
    let json_check = gtk::CheckButton::builder().active(true).valign(gtk::Align::Center).build();
    let csv_check = gtk::CheckButton::builder().group(&json_check).valign(gtk::Align::Center).build();
    let json_row = adw::ActionRow::builder()
        .title(gettext("JSON"))
        .subtitle(gettext("Everything on the board, to keep it or take it to another server"))
        .activatable_widget(&json_check)
        .build();
    json_row.add_prefix(&json_check);
    let csv_row = adw::ActionRow::builder()
        .title(gettext("CSV"))
        .subtitle(gettext("One row per card, for a spreadsheet"))
        .activatable_widget(&csv_check)
        .build();
    csv_row.add_prefix(&csv_check);
    let group = adw::PreferencesGroup::builder()
        .title(gettext("Format"))
        .description(gettext("Archived cards are included. Attached files are not: only their names and links."))
        .build();
    group.add(&json_row);
    group.add(&csv_row);
    let (dialog, ok) = form_dialog(&gettext("Export Board"), &gettext("Export"), &group);

    let (s, board_id, weak) = (session.clone(), board_id.to_owned(), dialog.downgrade());
    ok.connect_clicked(move |button| {
        let format = if csv_check.is_active() { "csv" } else { "json" };
        // Ocupado: un indicador en el botón, con el mismo ancho, y su nombre para los lectores
        button.set_sensitive(false);
        let width = button.width();
        button.set_size_request(width, -1);
        button.set_child(Some(&adw::Spinner::new()));
        button.update_property(&[gtk::accessible::Property::Label(&gettext("Exporting…"))]);
        let (api, id, weak, button) = (s.api(), board_id.clone(), weak.clone(), button.clone());
        glib::spawn_future_local(async move {
            let result = run(async move { api.export_board(&id, format).await }).await;
            button.set_child(None::<&gtk::Widget>);
            button.set_label(&gettext("Export"));
            button.set_size_request(-1, -1);
            button.set_sensitive(true);
            let (name, bytes) = match result {
                Ok(export) => export,
                Err(e) if e.is_transient() => return toast(&gettext("Exporting needs a connection")),
                Err(e) => return toast(&e.to_string()),
            };
            let Some(dialog) = weak.upgrade() else { return };
            let root = dialog.root().and_downcast::<gtk::Window>();
            let chooser =
                gtk::FileDialog::builder().title(gettext("Save Export")).initial_name(&name).modal(true).build();
            let Ok(file) = chooser.save_future(root.as_ref()).await else { return };
            match file.replace_contents_future(bytes, None, false, gtk::gio::FileCreateFlags::REPLACE_DESTINATION).await
            {
                Ok(_) => {
                    toast(&gettext("Board exported"));
                    dialog.close();
                }
                Err((_, e)) => {
                    tracing::warn!("could not save the export: {e}");
                    toast(&gettext("The export could not be saved"));
                }
            }
        });
    });
    dialog.present(Some(parent));
}

// ---- Papelera de tableros (docs/personalizacion.md#papelera-de-tableros) -------------------------

/// Días enteros que quedan hasta la purga, redondeando hacia arriba.
fn days_until(iso: Option<&str>) -> Option<i64> {
    let purge = crate::i18n::parse_time(iso?)?;
    let now = glib::DateTime::now_local().ok()?;
    let seconds = purge.difference(&now).as_seconds();
    Some(((seconds + 86_399) / 86_400).max(0))
}

/// Tableros borrados que la cuenta puede restaurar, agrupados por espacio de trabajo. Al
/// restaurar uno vuelve a la réplica (y a la de los demás) por la sincronización.
pub fn deleted_boards(session: &Session, parent: &impl IsA<gtk::Widget>) {
    let page = adw::PreferencesPage::new();
    let loading = adw::StatusPage::builder().title(gettext("Loading…")).build();
    loading.set_paintable(Some(&adw::SpinnerPaintable::new(Some(&loading))));
    let empty = adw::StatusPage::builder()
        .icon_name("user-trash-symbolic")
        .title(gettext("No Deleted Boards"))
        .description(gettext("Deleted boards can be restored here for 90 days."))
        .build();
    let stack = gtk::Stack::new();
    stack.add_named(&loading, Some("loading"));
    stack.add_named(&empty, Some("empty"));
    stack.add_named(&page, Some("boards"));
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&stack));
    let dialog = adw::Dialog::builder()
        .title(gettext("Deleted Boards"))
        .content_width(460)
        .content_height(520)
        .child(&toolbar)
        .build();
    dialog.present(Some(parent));

    let workspaces = session.replica().sorted_workspaces();
    let s = session.clone();
    glib::spawn_future_local(async move {
        let api = s.api();
        let ids: Vec<String> = workspaces.iter().map(|w| w.id.clone()).collect();
        let result = run(async move {
            let mut all = Vec::new();
            for id in ids {
                all.push(api.deleted_boards(&id).await?);
            }
            Ok::<_, aediles_core::Error>(all)
        })
        .await;
        let found = match result {
            Ok(found) => found,
            Err(e) => {
                empty.set_icon_name(Some("network-offline-symbolic"));
                empty.set_title(&gettext("Not Available Offline"));
                empty.set_description(Some(&if e.is_transient() {
                    gettext("Deleted boards are shown with a connection.")
                } else {
                    glib::markup_escape_text(&e.to_string()).to_string()
                }));
                stack.set_visible_child_name("empty");
                return;
            }
        };
        let remaining = Rc::new(std::cell::Cell::new(0usize));
        for (workspace, boards) in workspaces.iter().zip(found) {
            if boards.is_empty() {
                continue;
            }
            let group = adw::PreferencesGroup::builder().title(glib::markup_escape_text(&workspace.name)).build();
            for board in boards {
                remaining.set(remaining.get() + 1);
                let days = days_until(board.purge_at.as_deref()).unwrap_or(0);
                let n = u32::try_from(days).unwrap_or(u32::MAX);
                let subtitle = [
                    fill(&gettext("Deleted: {when}"), &[("when", &crate::i18n::relative(board.deleted_at.as_deref()))]),
                    fill(
                        &ngettext("Deleted permanently in {n} day", "Deleted permanently in {n} days", n),
                        &[("n", &days.to_string())],
                    ),
                ]
                .join(" · ");
                let row = adw::ActionRow::builder()
                    .title(glib::markup_escape_text(&board.name))
                    .subtitle(glib::markup_escape_text(&subtitle))
                    .build();
                let swatch =
                    gtk::Box::builder().width_request(16).height_request(16).valign(gtk::Align::Center).build();
                swatch.add_css_class(&swatch_class(&board.background));
                swatch.add_css_class("sidebar-swatch");
                row.add_prefix(&swatch);
                let restore = gtk::Button::builder().label(gettext("Restore")).valign(gtk::Align::Center).build();
                let (s, id, row_weak, group_weak, stack_weak, remaining) = (
                    s.clone(),
                    board.id.clone(),
                    row.downgrade(),
                    group.downgrade(),
                    stack.downgrade(),
                    remaining.clone(),
                );
                restore.connect_clicked(move |button| {
                    button.set_sensitive(false);
                    let (s, id, button) = (s.clone(), id.clone(), button.clone());
                    let (row_weak, group_weak, stack_weak, remaining) =
                        (row_weak.clone(), group_weak.clone(), stack_weak.clone(), remaining.clone());
                    glib::spawn_future_local(async move {
                        let (api, board) = (s.api(), id.clone());
                        match run(async move { api.restore_board(&board).await }).await {
                            Ok(value) => {
                                s.apply(|r| r.upsert("board", value, true));
                                s.load_board_in_background(&id);
                                s.sync();
                                toast(&gettext("Board restored"));
                                if let (Some(row), Some(group)) = (row_weak.upgrade(), group_weak.upgrade()) {
                                    group.remove(&row);
                                }
                                remaining.set(remaining.get().saturating_sub(1));
                                if remaining.get() == 0
                                    && let Some(stack) = stack_weak.upgrade()
                                {
                                    stack.set_visible_child_name("empty");
                                }
                            }
                            Err(e) => {
                                button.set_sensitive(true);
                                toast(&if e.is_transient() {
                                    gettext("Restoring a board needs a connection")
                                } else {
                                    e.to_string()
                                });
                            }
                        }
                    });
                });
                row.add_suffix(&restore);
                group.add(&row);
            }
            page.add(&group);
        }
        stack.set_visible_child_name(if remaining.get() == 0 { "empty" } else { "boards" });
    });
}

// ---- Papelera de tarjetas (docs/personalizacion.md#papelera-de-tarjetas) -------------------------

/// Tarjetas borradas del tablero (para quien puede editarlo), de 50 en 50. Las restaura quien
/// las creó o las borró, o un administrador del tablero; lo que cuelga de ellas (checklists,
/// comentarios, adjuntos) vuelve con la sincronización.
pub fn deleted_cards(session: &Session, board_id: &str, parent: &impl IsA<gtk::Widget>) {
    let group = adw::PreferencesGroup::builder()
        .description(gettext(
            "Deleted cards can be restored for 90 days, with their checklists, comments and attachments.",
        ))
        .build();
    let more = gtk::Button::builder()
        .label(gettext("Show _More"))
        .use_underline(true)
        .halign(gtk::Align::Center)
        .css_classes(["pill"])
        .visible(false)
        .build();
    let more_group = adw::PreferencesGroup::new();
    more_group.add(&more);
    let page = adw::PreferencesPage::new();
    page.add(&group);
    page.add(&more_group);
    let loading = adw::StatusPage::builder().title(gettext("Loading…")).build();
    loading.set_paintable(Some(&adw::SpinnerPaintable::new(Some(&loading))));
    let empty = adw::StatusPage::builder()
        .icon_name("user-trash-symbolic")
        .title(gettext("No Deleted Cards"))
        .description(gettext("Cards deleted from this board can be restored here for 90 days."))
        .build();
    let stack = gtk::Stack::new();
    stack.add_named(&loading, Some("loading"));
    stack.add_named(&empty, Some("empty"));
    stack.add_named(&page, Some("cards"));
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&stack));
    let dialog = adw::Dialog::builder()
        .title(gettext("Deleted Cards"))
        .content_width(480)
        .content_height(560)
        .child(&toolbar)
        .build();
    dialog.present(Some(parent));

    let cursor: Rc<RefCell<Option<String>>> = Rc::default();
    let shown = Rc::new(std::cell::Cell::new(0usize));
    let loader: Rc<dyn Fn()> = {
        let (s, board, group, more, stack, empty, cursor, shown) = (
            session.clone(),
            board_id.to_owned(),
            group.clone(),
            // Débil: esto se conecta al propio botón, que con una referencia fuerte no se liberaría
            more.downgrade(),
            stack.clone(),
            empty.clone(),
            cursor.clone(),
            shown.clone(),
        );
        Rc::new(move || {
            let Some(more) = more.upgrade() else { return };
            more.set_sensitive(false);
            let (s, board, group, more, stack, empty, cursor, shown) = (
                s.clone(),
                board.clone(),
                group.clone(),
                more.clone(),
                stack.clone(),
                empty.clone(),
                cursor.clone(),
                shown.clone(),
            );
            glib::spawn_future_local(async move {
                let (api, id, from) = (s.api(), board.clone(), cursor.borrow().clone());
                let result = run(async move { api.deleted_cards(&id, from.as_deref()).await }).await;
                more.set_sensitive(true);
                let page = match result {
                    Ok(page) => page,
                    Err(e) => {
                        if shown.get() == 0 {
                            empty.set_icon_name(Some("network-offline-symbolic"));
                            empty.set_title(&gettext("Not Available Offline"));
                            empty.set_description(Some(&if e.is_transient() {
                                gettext("Deleted cards are shown with a connection.")
                            } else {
                                glib::markup_escape_text(&e.to_string()).to_string()
                            }));
                            stack.set_visible_child_name("empty");
                        } else {
                            toast(&e.to_string());
                        }
                        return;
                    }
                };
                for card in page.data {
                    shown.set(shown.get() + 1);
                    group.add(&deleted_card_row(&s, &card, &group, &stack, &shown));
                }
                more.set_visible(page.next_cursor.is_some());
                *cursor.borrow_mut() = page.next_cursor;
                stack.set_visible_child_name(if shown.get() == 0 { "empty" } else { "cards" });
            });
        })
    };
    let more_loader = loader.clone();
    more.connect_clicked(move |_| more_loader());
    loader();
}

fn deleted_card_row(
    session: &Session,
    card: &aediles_core::model::DeletedCard,
    group: &adw::PreferencesGroup,
    stack: &gtk::Stack,
    shown: &Rc<std::cell::Cell<usize>>,
) -> adw::ActionRow {
    let title = match card.number {
        Some(n) => format!("#{n} {}", card.title),
        None => card.title.clone(),
    };
    let when = crate::i18n::relative(card.deleted_at.as_deref());
    let mut lines = vec![match &card.deleted_by {
        Some(by) => fill(&gettext("Deleted by {name} · {when}"), &[("name", &by.name), ("when", &when)]),
        None => fill(&pgettext("deleted card", "Deleted: {when}"), &[("when", &when)]),
    }];
    let list = card.list_name.clone().unwrap_or_default();
    lines.push(if card.list_open {
        fill(&gettext("Returns to “{list}”"), &[("list", &list)])
    } else {
        gettext("Its list is no longer open: it will go to the end of the first list")
    });
    let days = days_until(card.purge_at.as_deref()).unwrap_or(0);
    lines.push(fill(
        &ngettext(
            "Deleted permanently in {n} day",
            "Deleted permanently in {n} days",
            u32::try_from(days).unwrap_or(u32::MAX),
        ),
        &[("n", &days.to_string())],
    ));
    let row = adw::ActionRow::builder()
        .title(glib::markup_escape_text(&title))
        .subtitle(glib::markup_escape_text(&lines.join("\n")))
        .subtitle_lines(3)
        .build();
    if !card.can_restore {
        row.set_tooltip_text(Some(&gettext(
            "Only whoever created or deleted it, or a board administrator, can restore it",
        )));
        return row;
    }
    let restore = gtk::Button::builder().label(gettext("Restore")).valign(gtk::Align::Center).build();
    let (s, id, row_weak, group_weak, stack_weak, shown) =
        (session.clone(), card.id.clone(), row.downgrade(), group.downgrade(), stack.downgrade(), shown.clone());
    restore.connect_clicked(move |button| {
        button.set_sensitive(false);
        let (s, id, button) = (s.clone(), id.clone(), button.clone());
        let (row_weak, group_weak, stack_weak, shown) =
            (row_weak.clone(), group_weak.clone(), stack_weak.clone(), shown.clone());
        glib::spawn_future_local(async move {
            let (api, card) = (s.api(), id.clone());
            match run(async move { api.restore_card(&card).await }).await {
                Ok(value) => {
                    s.apply(|r| r.upsert("card", value, true));
                    // Sus checklists, comentarios y adjuntos llegan con la sincronización
                    s.sync();
                    toast(&gettext("Card restored"));
                    if let (Some(row), Some(group)) = (row_weak.upgrade(), group_weak.upgrade()) {
                        group.remove(&row);
                    }
                    shown.set(shown.get().saturating_sub(1));
                    if shown.get() == 0
                        && let Some(stack) = stack_weak.upgrade()
                    {
                        stack.set_visible_child_name("empty");
                    }
                }
                Err(e) => {
                    button.set_sensitive(true);
                    toast(&if e.is_transient() {
                        gettext("Restoring a card needs a connection")
                    } else {
                        e.to_string()
                    });
                }
            }
        });
    });
    row.add_suffix(&restore);
    row
}
