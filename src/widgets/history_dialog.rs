//! Historial de la descripción de una tarjeta (docs/personalizacion.md#historial-de-la-descripción):
//! las versiones anteriores, quién y cuándo, cada una con su diferencia con la actual, y
//! «Restaurar» (un cambio más, con *Deshacer*). Necesita conexión.

use adw::prelude::*;
use aediles_core::cards::{DiffLine, line_diff};
use aediles_core::markdown::escape;
use aediles_core::model::DescriptionVersion;
use aediles_core::replica::CardPatch;
use gettextrs::gettext;
use gtk::glib;

use crate::i18n::{fill, relative};
use crate::runtime::run;
use crate::session::Session;
use crate::window::toast_with_undo;

pub fn present(session: &Session, card_id: &str, parent: &impl IsA<gtk::Widget>) {
    let nav = adw::NavigationView::new();
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .valign(gtk::Align::Start)
        .build();
    list.update_property(&[gtk::accessible::Property::Label(&gettext("Versions"))]);
    let status = adw::StatusPage::builder()
        .icon_name("document-open-recent-symbolic")
        .title(gettext("Loading History…"))
        .vexpand(true)
        .build();
    let stack = gtk::Stack::new();
    stack.add_named(&status, Some("status"));
    let clamp = adw::Clamp::builder()
        .maximum_size(560)
        .child(&list)
        .margin_top(12)
        .margin_bottom(24)
        .margin_start(12)
        .margin_end(12)
        .build();
    let scroller = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&clamp).build();
    stack.add_named(&scroller, Some("list"));
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&stack));
    nav.add(&adw::NavigationPage::builder().title(gettext("Description History")).child(&toolbar).build());
    let dialog = adw::Dialog::builder().content_width(600).content_height(640).child(&nav).build();
    dialog.present(Some(parent));

    let (session, card_id) = (session.clone(), card_id.to_owned());
    let api = session.api();
    let id = card_id.clone();
    glib::spawn_future_local(async move {
        let result = run(async move { api.description_versions(&id).await }).await;
        let versions = match result {
            Ok(versions) => versions,
            Err(e) => {
                status.set_icon_name(Some("network-offline-symbolic"));
                status.set_title(&gettext("The History Could Not Be Loaded"));
                status.set_description(Some(&if e.is_transient() {
                    gettext("The history needs a connection.")
                } else {
                    glib::markup_escape_text(&e.to_string()).to_string()
                }));
                return;
            }
        };
        if versions.is_empty() {
            status.set_title(&gettext("No Earlier Versions"));
            status.set_description(Some(&gettext("Every change to the description will be kept here.")));
            return;
        }
        for (index, version) in versions.iter().enumerate() {
            let author = version.user.as_ref().map_or_else(|| gettext("Earlier text"), |u| u.name.clone());
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&author))
                .subtitle(relative(Some(&version.created_at)))
                .activatable(true)
                .build();
            if index == 0 {
                row.add_suffix(
                    &gtk::Label::builder().label(gettext("Latest")).css_classes(["caption", "dimmed"]).build(),
                );
            }
            row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            // La navegación, débil: la fila está dentro de ella y la sujetaría para siempre
            let (nav, session, card_id, version) = (nav.downgrade(), session.clone(), card_id.clone(), version.clone());
            row.connect_activated(move |_| {
                if let Some(nav) = nav.upgrade() {
                    show_version(&nav, &session, &card_id, &version);
                }
            });
            list.append(&row);
        }
        stack.set_visible_child_name("list");
    });
}

/// Una versión: su texto, marcado lo que cambia respecto de la descripción actual.
fn show_version(nav: &adw::NavigationView, session: &Session, card_id: &str, version: &DescriptionVersion) {
    let current = session.replica().cards.get(card_id).and_then(|c| c.description.clone()).unwrap_or_default();
    let text = version.description.clone().unwrap_or_default();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    let who = version.user.as_ref().map_or_else(|| gettext("Earlier text"), |u| u.name.clone());
    content.append(
        &gtk::Label::builder()
            .label(fill(
                &gettext("{author}, {time}"),
                &[("author", &who), ("time", &relative(Some(&version.created_at)))],
            ))
            .xalign(0.0)
            .css_classes(["dimmed"])
            .build(),
    );
    let same = text.trim() == current.trim();
    let caption = if same {
        gettext("This is the current description.")
    } else {
        gettext(
            "Compared with the current description: lines that this version adds are marked with +, and lines it removes with −.",
        )
    };
    content.append(&gtk::Label::builder().label(caption).wrap(true).xalign(0.0).css_classes(["caption"]).build());

    // Los colores de éxito y error de libadwaita en claro u oscuro: en oscuro, los de siempre
    // apenas contrastan con el fondo (el + y el − dicen lo mismo sin color)
    let (green, red) =
        if adw::StyleManager::default().is_dark() { ("#78e9ab", "#ff938c") } else { ("#1b8553", "#c30000") };
    let mut markup = String::new();
    for line in line_diff(&current, &text) {
        let (prefix, class, body) = match &line {
            DiffLine::Same(l) => ("  ", None, l),
            DiffLine::Added(l) => ("+ ", Some("diff-added"), l),
            DiffLine::Removed(l) => ("− ", Some("diff-removed"), l),
        };
        let body = escape(body);
        match class {
            Some("diff-added") => markup.push_str(&format!("<span foreground=\"{green}\">{prefix}{body}</span>\n")),
            Some(_) => {
                markup.push_str(&format!("<span foreground=\"{red}\" strikethrough=\"true\">{prefix}{body}</span>\n"));
            }
            None => markup.push_str(&format!("{prefix}{body}\n")),
        }
    }
    let view = gtk::Label::builder()
        .use_markup(true)
        .label(markup.trim_end())
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .selectable(false)
        .xalign(0.0)
        .css_classes(["monospace", "card", "description-diff"])
        .build();
    if text.is_empty() {
        view.set_label(&gettext("(empty description)"));
    }
    content.append(&view);

    let restore = gtk::Button::builder()
        .label(gettext("_Restore This Version"))
        .use_underline(true)
        .css_classes(["pill", "suggested-action"])
        .halign(gtk::Align::Center)
        .sensitive(!same)
        .build();
    let editable = session.replica().cards.get(card_id).is_some_and(|c| {
        c.inbox || c.board_id.as_ref().is_some_and(|b| session.replica().boards.get(b).is_some_and(|b| b.can_edit()))
    });
    restore.set_visible(editable);
    let (s, id, nav_weak) = (session.clone(), card_id.to_owned(), nav.downgrade());
    restore.connect_clicked(move |_| {
        let previous = s.replica().cards.get(&id).and_then(|c| c.description.clone());
        let value = (!text.trim().is_empty()).then(|| text.clone());
        s.apply(|r| r.update_card(&id, CardPatch { description: Some(value), ..CardPatch::default() }));
        // El aviso, cuando el historial ya se ha cerrado: así sale sobre el detalle de la tarjeta
        // (con su *Deshacer* a mano) y no en la ventana, tapado por él
        let (s2, id2) = (s.clone(), id.clone());
        let undo = move || {
            toast_with_undo(&gettext("Description restored"), {
                let (s2, id2, previous) = (s2.clone(), id2.clone(), previous.clone());
                move || {
                    s2.apply(|r| {
                        r.update_card(&id2, CardPatch { description: Some(previous.clone()), ..CardPatch::default() });
                    });
                }
            });
        };
        match nav_weak.upgrade().and_then(|n| n.ancestor(adw::Dialog::static_type())).and_downcast::<adw::Dialog>() {
            Some(dialog) => {
                let undo = std::cell::Cell::new(Some(undo));
                dialog.connect_closed(move |_| {
                    if let Some(undo) = undo.take() {
                        undo();
                    }
                });
                dialog.close();
            }
            None => undo(),
        }
    });
    content.append(&restore);

    let clamp = adw::Clamp::builder()
        .maximum_size(560)
        .child(&content)
        .margin_top(12)
        .margin_bottom(24)
        .margin_start(12)
        .margin_end(12)
        .build();
    let scroller = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&clamp).build();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&scroller));
    nav.push(&adw::NavigationPage::builder().title(relative(Some(&version.created_at))).child(&toolbar).build());
}
