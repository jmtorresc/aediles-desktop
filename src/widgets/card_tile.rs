//! Tarjeta tal como se ve en una lista del tablero o en la bandeja: portada, etiquetas,
//! título, campos del frontal e insignias (vencimiento, descripción, comentarios, checklist,
//! adjuntos, miembros). Las plantillas llevan su marca y las espejo se pintan con el contenido
//! de su original (docs/personalizacion.md).

use std::collections::HashMap;

use adw::prelude::*;
use aediles_core::fields::{front_fields, option_color};
use aediles_core::model::{Card, CustomField, Id, Label, UserSummary};
use gettextrs::{gettext, ngettext};
use gtk::{glib, pango};

use crate::covers;
use crate::i18n::{DueState, due_label, due_state, fill};
use crate::session::Session;
use crate::widgets::common::{avatar, badge, label_class, label_name, label_pill};
use crate::widgets::custom_fields::value_text;

pub struct TileContext<'a> {
    pub session: &'a Session,
    pub labels: &'a HashMap<Id, Label>,
    pub members: &'a HashMap<Id, UserSummary>,
    /// Campos personalizados del tablero (para los que se ven en el frontal).
    pub fields: &'a [CustomField],
    pub show_label_names: bool,
    pub watching: bool,
    /// Ajuste del tablero «Mostrar portadas» (`show_covers`): sin él, las portadas con imagen solo
    /// se ven en el detalle de la tarjeta (las de color, siempre).
    pub show_covers: bool,
}

/// Construye la tarjeta y su resumen para lectores de pantalla. Una espejo se pinta con su
/// original (con las etiquetas, campos y miembros del tablero de la original).
pub fn card_tile(card: &Card, ctx: &TileContext<'_>) -> (gtk::Box, String) {
    if card.mirror_of_id.is_none() {
        return tile_for(card, ctx, None);
    }
    let (original, board_name, labels, members, fields) = {
        let r = ctx.session.replica();
        let original = r.mirror_original(card).cloned();
        let board = original.as_ref().and_then(|o| o.board_id.clone()).unwrap_or_default();
        let labels: HashMap<Id, Label> = r.labels_of(&board).into_iter().map(|l| (l.id.clone(), l)).collect();
        let members: HashMap<Id, UserSummary> =
            r.members_of(&board).into_iter().map(|m| (m.user.id.clone(), m.user)).collect();
        (original, r.boards.get(&board).map(|b| b.name.clone()), labels, members, r.fields_of(&board))
    };
    let Some(original) = original else { return unavailable_tile() };
    let watching = ctx.session.replica().is_watching(&original.id);
    let mirror_ctx = TileContext { labels: &labels, members: &members, fields: &fields, watching, ..*ctx };
    let note = if original.board_id == card.board_id {
        gettext("Mirror card")
    } else {
        fill(&gettext("Mirror of “{board}”"), &[("board", &board_name.unwrap_or_default())])
    };
    tile_for(&original, &mirror_ctx, Some(note))
}

/// Espejo cuya original no está disponible: borrada, archivada o sin acceso.
fn unavailable_tile() -> (gtk::Box, String) {
    let tile = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    tile.add_css_class("card");
    tile.add_css_class("card-tile");
    tile.add_css_class("mirror");
    let text = gettext("Card not available");
    tile.append(&gtk::Image::from_icon_name("view-mirror-symbolic"));
    tile.append(&gtk::Label::builder().label(&text).xalign(0.0).css_classes(["dimmed"]).build());
    (tile, text)
}

fn tile_for(card: &Card, ctx: &TileContext<'_>, mirror_note: Option<String>) -> (gtk::Box, String) {
    let tile = gtk::Box::new(gtk::Orientation::Vertical, 6);
    tile.add_css_class("card");
    tile.add_css_class("card-tile");
    let mut summary = vec![card.title.clone()];

    let body = cover(card, ctx, &tile, &mut summary);
    if card.is_template {
        tile.add_css_class("template");
        let badge = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        badge.add_css_class("template-badge");
        badge.append(&gtk::Image::from_icon_name("edit-copy-symbolic"));
        badge.append(&gtk::Label::new(Some(&gettext("Template"))));
        body.append(&badge);
        summary.push(gettext("Template"));
    }
    if let Some(note) = &mirror_note {
        tile.add_css_class("mirror");
        summary.push(note.clone());
    }

    let labels: Vec<&Label> = card.label_ids.iter().filter_map(|id| ctx.labels.get(id)).collect();
    if !labels.is_empty() {
        let wrap = adw::WrapBox::builder().child_spacing(4).line_spacing(4).build();
        for label in &labels {
            wrap.append(&label_pill(label, ctx.show_label_names));
        }
        body.append(&wrap);
        let names: Vec<String> = labels.iter().map(|l| label_name(l)).collect();
        summary.push(fill(&gettext("Labels: {labels}"), &[("labels", &names.join(", "))]));
    }

    let title_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    if card.is_completed() {
        let done = gtk::Image::from_icon_name("object-select-symbolic");
        done.add_css_class("success");
        done.set_tooltip_text(Some(&gettext("Completed")));
        title_row.append(&done);
        summary.push(gettext("Completed"));
    }
    let title = gtk::Label::builder()
        .label(&card.title)
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .xalign(0.0)
        .hexpand(true)
        .build();
    title.add_css_class("card-title");
    title_row.append(&title);
    body.append(&title_row);
    if card.is_completed() {
        tile.add_css_class("completed");
    }

    let front = front_fields(card, ctx.fields);
    if !front.is_empty() {
        let wrap = adw::WrapBox::builder().child_spacing(4).line_spacing(4).build();
        for (field, value) in front {
            let text = value_text(field, value);
            let chip = gtk::Label::builder().xalign(0.0).ellipsize(pango::EllipsizeMode::End).build();
            chip.add_css_class("field-chip");
            if field.kind == "checkbox" {
                chip.set_label(&format!("✓ {text}"));
                summary.push(text);
            } else {
                let markup = format!(
                    "<span alpha=\"75%\">{}:</span> {}",
                    glib::markup_escape_text(&field.name),
                    glib::markup_escape_text(&text)
                );
                chip.set_markup(&markup);
                summary.push(format!("{}: {text}", field.name));
            }
            if let Some(color) = option_color(field, value) {
                chip.add_css_class(&label_class(color));
                chip.add_css_class("colored");
            }
            wrap.append(&chip);
        }
        body.append(&wrap);
    }

    // Los indicadores pasan a otra línea si no caben; los miembros, siempre a la derecha
    let footer = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    footer.add_css_class("badges");
    let badges = adw::WrapBox::builder().child_spacing(6).line_spacing(2).hexpand(true).build();
    footer.append(&badges);
    let mut has_badges = false;
    let mut add = |widget: &gtk::Box, text: String| {
        badges.append(widget);
        summary.push(text);
        has_badges = true;
    };

    if let (Some(due), Some(state)) = (card.due_at.as_deref(), due_state(card)) {
        let text = due_label(due);
        let (css, description) = match state {
            DueState::Done => ("done", gettext("Completed on time")),
            DueState::Overdue => ("overdue", gettext("Overdue")),
            DueState::Soon => ("due-soon", gettext("Due soon")),
            DueState::Later => ("", gettext("Due date")),
        };
        let widget = badge("clock-symbolic", Some(&text), &description);
        if !css.is_empty() {
            widget.remove_css_class("dimmed");
            widget.add_css_class(css);
        }
        add(&widget, format!("{description}: {text}"));
    }
    // Bloqueada por otra tarjeta pendiente (docs/personalizacion.md#dependencias)
    if ctx.session.replica().is_blocked(card) {
        let text = gettext("Blocked by another card");
        let widget = badge("changes-prevent-symbolic", None, &text);
        widget.remove_css_class("dimmed");
        widget.add_css_class("blocked");
        add(&widget, text);
    }
    if ctx.watching {
        let text = gettext("You are watching this card");
        add(&badge("view-reveal-symbolic", None, &text), text);
    }
    // Mi recordatorio personal (docs/personalizacion.md#recordatorios-personales)
    let reminder = ctx.session.replica().reminder_of(&card.id).map(str::to_owned);
    if let Some(at) = reminder {
        let text = fill(&gettext("You have a reminder: {date}"), &[("date", &crate::i18n::due_label(&at))]);
        add(&badge("alarm-symbolic", None, &text), text);
    }
    if card.has_description() {
        let text = gettext("This card has a description");
        add(&badge("description-symbolic", None, &text), text);
    }
    let b = &card.badges;
    if b.comments > 0 {
        let n = u32::try_from(b.comments).unwrap_or(u32::MAX);
        let text = fill(&ngettext("{n} comment", "{n} comments", n), &[("n", &b.comments.to_string())]);
        add(&badge("comment-symbolic", Some(&b.comments.to_string()), &text), text);
    }
    if b.attachments > 0 {
        let n = u32::try_from(b.attachments).unwrap_or(u32::MAX);
        let text = fill(&ngettext("{n} attachment", "{n} attachments", n), &[("n", &b.attachments.to_string())]);
        add(&badge("mail-attachment-symbolic", Some(&b.attachments.to_string()), &text), text);
    }
    if b.checklist_items > 0 {
        let count = format!("{}/{}", b.checklist_items_checked, b.checklist_items);
        let text = fill(
            &gettext("{done} of {total} checklist items done"),
            &[("done", &b.checklist_items_checked.to_string()), ("total", &b.checklist_items.to_string())],
        );
        let widget = badge("checkbox-checked-symbolic", Some(&count), &text);
        if b.checklist_items_checked == b.checklist_items {
            widget.remove_css_class("dimmed");
            widget.add_css_class("done");
        }
        add(&widget, text);
    }

    let members: Vec<&UserSummary> = card.member_ids.iter().filter_map(|id| ctx.members.get(id)).collect();
    if !members.is_empty() {
        let avatars = gtk::Box::builder().spacing(2).valign(gtk::Align::End).build();
        for member in members.iter().take(4) {
            avatars.append(&avatar(ctx.session, member, 22));
        }
        footer.append(&avatars);
        let names: Vec<&str> = members.iter().map(|m| m.name.as_str()).collect();
        summary.push(fill(&gettext("Members: {members}"), &[("members", &names.join(", "))]));
        has_badges = true;
    }
    if has_badges {
        body.append(&footer);
    }
    if let Some(note) = mirror_note {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        row.add_css_class("mirror-note");
        row.append(&gtk::Image::from_icon_name("view-mirror-symbolic"));
        row.append(&gtk::Label::builder().label(&note).ellipsize(pango::EllipsizeMode::End).build());
        body.append(&row);
    }
    (tile, summary.join(". "))
}

/// Portada (docs/personalizacion.md#portadas-con-imagen): un color, siempre, o una imagen si el
/// tablero muestra portadas (`show_covers`). Con una imagen a tamaño completo, la imagen es el
/// fondo de toda la tarjeta y el contenido va encima, sobre un velo oscuro para que se lea.
/// Devuelve dónde va el contenido: la propia tarjeta o la capa de encima de la imagen.
fn cover(card: &Card, ctx: &TileContext<'_>, tile: &gtk::Box, summary: &mut Vec<String>) -> gtk::Box {
    let image = if ctx.show_covers { card.cover_attachment() } else { None };
    match image {
        Some(attachment) if card.cover_full() => {
            tile.add_css_class("card-cover-full");
            tile.set_overflow(gtk::Overflow::Hidden);
            let picture = covers::picture(ctx.session, &card.id, attachment);
            picture.set_size_request(-1, 140);
            let body = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(6)
                .valign(gtk::Align::End)
                .css_classes(["card-cover-body"])
                .build();
            let overlay = gtk::Overlay::builder().child(&picture).build();
            overlay.add_overlay(&body);
            overlay.set_measure_overlay(&body, true);
            tile.append(&overlay);
            summary.push(gettext("Cover image"));
            body
        }
        Some(attachment) => {
            let picture = covers::picture(ctx.session, &card.id, attachment);
            picture.set_size_request(-1, 96);
            // Recortada a lo ancho y como mucho 160 px de alto
            let frame = adw::Clamp::builder()
                .orientation(gtk::Orientation::Vertical)
                .maximum_size(160)
                .tightening_threshold(160)
                .overflow(gtk::Overflow::Hidden)
                .css_classes(["card-cover-frame"])
                .child(&picture)
                .build();
            tile.append(&frame);
            summary.push(gettext("Cover image"));
            tile.clone()
        }
        None => {
            if let Some(color) = card.cover_color() {
                let cover = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                cover.add_css_class("card-cover");
                cover.add_css_class(&label_class(color));
                tile.append(&cover);
            }
            tile.clone()
        }
    }
}
