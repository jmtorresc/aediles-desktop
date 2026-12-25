//! Detalle de una tarjeta en un `AdwDialog` (flota en pantallas anchas y es una hoja
//! inferior en las estrechas): título, acciones, campos personalizados, descripción en
//! Markdown, checklists, adjuntos, comentarios con reacciones y actividad. Una tarjeta espejo
//! abre su original, con un aviso para gestionar la espejo (docs/personalizacion.md).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use aediles_core::cards::{Snooze, snoozed, threads};
use aediles_core::markdown::{Segment, image_reference, segments};
use aediles_core::model::{Attachment, Card, ChecklistItem, Comment, Id};
use aediles_core::moderation::{SubjectKind, can_act_on};
use aediles_core::replica::CardPatch;
use gettextrs::gettext;
use gtk::{gdk, gio, glib};

use crate::i18n::{DueState, due_label, due_state, file_size, fill, relative};
use crate::runtime::run;
use crate::session::{Event, Session};
use crate::widgets::common::{avatar, icon_label_button, label_pill, markdown_markup};
use crate::widgets::custom_fields::CardFields;
use crate::widgets::dialogs::{self, Destination};
use crate::widgets::markdown_editor::{self, MarkdownEditor};
use crate::widgets::{attach, card_popovers, moderation, preview_dialog};
use crate::window::toast;

const REACTIONS: [&str; 6] = ["👍", "🎉", "❤️", "😄", "👀", "🚀"];

/// Acciones del menú de la tarjeta.
type DialogAction = (&'static str, fn(&Rc<CardDialog>));

pub fn present(session: &Session, card_id: &str, parent: &impl IsA<gtk::Widget>) {
    let (card, original) = {
        let r = session.replica();
        let Some(card) = r.cards.get(card_id).cloned() else { return };
        let original = r.mirror_original(&card).map(|o| o.id.clone());
        (card, original)
    };
    if card.mirror_of_id.is_none() {
        CardDialog::new(session, card_id, None).dialog.present(Some(parent));
    } else if let Some(original) = original {
        CardDialog::new(session, &original, Some(card_id)).dialog.present(Some(parent));
    } else {
        unavailable_mirror(session, &card, parent);
    }
}

/// Espejo sin original disponible: solo se puede quitar del tablero.
fn unavailable_mirror(session: &Session, card: &Card, parent: &impl IsA<gtk::Widget>) {
    let alert = adw::AlertDialog::new(
        Some(&gettext("Card Not Available")),
        Some(&gettext("The original card was deleted, is archived, or you don't have access to its board.")),
    );
    alert.add_response("close", &gettext("Close"));
    let editable =
        card.board_id.as_ref().and_then(|b| session.replica().boards.get(b).map(|b| b.can_edit())) == Some(true);
    if editable {
        alert.add_response("remove", &gettext("Remove Mirror"));
        alert.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
    }
    alert.set_default_response(Some("close"));
    alert.set_close_response("close");
    let (s, id) = (session.clone(), card.id.clone());
    alert.connect_response(Some("remove"), move |_, _| s.apply(|r| r.delete_card(&id)));
    alert.present(Some(parent));
}

/// Dónde se pinta un comentario: raíz de un hilo, respuesta (sangrada) o el fijado, arriba.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CommentPlace {
    Root,
    Reply,
    PinnedOnTop,
}

struct ChecklistGroup {
    group: adw::PreferencesGroup,
    rows: RefCell<Vec<gtk::Widget>>,
    add: adw::EntryRow,
    signature: RefCell<String>,
}

struct CardDialog {
    dialog: adw::Dialog,
    session: Session,
    card_id: Id,
    /// Espejo desde la que se ha abierto la original.
    mirror_id: Option<Id>,
    mirror_banner: adw::Banner,
    template_banner: adw::Banner,
    fields: Rc<CardFields>,
    action_group: gio::SimpleActionGroup,
    window_title: adw::WindowTitle,
    complete: gtk::CheckButton,
    title: gtk::EditableLabel,
    actions: adw::WrapBox,
    info: adw::WrapBox,
    description_stack: gtk::Stack,
    /// Descripción pintada: trozos de texto e imágenes adjuntas (docs/personalizacion.md#imágenes-en-el-texto).
    description_box: gtk::Box,
    /// Texto que se pintó por última vez (y si ya se conocían los adjuntos), para no repintar igual.
    description_shown: RefCell<Option<(String, bool)>>,
    description_editor: MarkdownEditor,
    /// «Insertar imagen» del editor: las imágenes ya adjuntas.
    insert_image: gtk::MenuButton,
    description_edit: gtk::Button,
    checklists_box: gtk::Box,
    checklists: RefCell<HashMap<Id, Rc<ChecklistGroup>>>,
    attachments: adw::PreferencesGroup,
    attachment_rows: RefCell<Vec<adw::ActionRow>>,
    attachments_count: Cell<i64>,
    /// Los adjuntos que se muestran (para repintar sus filas si cambia la portada).
    attachments_data: RefCell<Vec<Attachment>>,
    /// Portada de imagen arriba del detalle (docs/personalizacion.md#portadas-con-imagen), y el
    /// adjunto que enseña ahora.
    cover_slot: gtk::Box,
    cover_shown: RefCell<Option<String>>,
    comments_list: gtk::ListBox,
    comments_signature: RefCell<String>,
    /// Comentarios de personas bloqueadas que se han desplegado con «Mostrar», solo mientras
    /// este detalle siga abierto.
    revealed_comments: RefCell<HashSet<Id>>,
    /// Caja del comentario nuevo (con su borrador) y a qué comentario responde.
    composer: MarkdownEditor,
    reply_bar: gtk::Box,
    reply_label: gtk::Label,
    reply_to: RefCell<Option<Id>>,
    activity: adw::ExpanderRow,
    menu: gtk::MenuButton,
    watch_action: gio::SimpleAction,
    listener: Cell<u64>,
    updating: Cell<bool>,
    /// Número de la tarjeta (#42), junto al título.
    number: gtk::Label,
    /// Botones de tarjeta de las automatizaciones (docs/automatizaciones.md#botones).
    buttons: adw::WrapBox,
    /// Aviso de que otra persona está editando esta tarjeta (docs/sincronizacion.md#presencia).
    editing_notice: gtk::Label,
    /// Tablero de la tarjeta al abrirla, para la presencia.
    presence_board: Option<Id>,
    /// Las que la bloquean y las que bloquea (docs/personalizacion.md#dependencias).
    dependencies: Rc<crate::widgets::dependencies::Dependencies>,
}

impl Drop for CardDialog {
    fn drop(&mut self) {
        self.session.disconnect(self.listener.get());
        self.session.set_presence_card(self.presence_board.as_deref(), None, None);
    }
}

fn section(title: &str) -> adw::PreferencesGroup {
    adw::PreferencesGroup::builder().title(title).build()
}

impl CardDialog {
    #[allow(clippy::too_many_lines)]
    fn new(session: &Session, card_id: &str, mirror_id: Option<&str>) -> Rc<CardDialog> {
        let window_title = adw::WindowTitle::new("", "");
        let menu =
            gtk::MenuButton::builder().icon_name("view-more-symbolic").tooltip_text(gettext("Card Menu")).build();
        let header = adw::HeaderBar::builder().title_widget(&window_title).build();
        header.pack_end(&menu);
        // Recordatorio personal: basta con ver la tarjeta (docs/personalizacion.md#recordatorios-personales)
        let remind = gtk::MenuButton::builder()
            .icon_name("alarm-symbolic")
            .tooltip_text(gettext("Remind Me"))
            .popover(&card_popovers::my_reminder(session, card_id))
            .build();
        // Con solo un icono, el lector tomaría como nombre todo el texto de su menú
        remind.update_property(&[gtk::accessible::Property::Label(&gettext("Remind Me"))]);
        header.pack_end(&remind);

        let complete =
            gtk::CheckButton::builder().valign(gtk::Align::Center).tooltip_text(gettext("Completed")).build();
        complete.update_property(&[gtk::accessible::Property::Label(&gettext("Completed"))]);
        let title = gtk::EditableLabel::builder().hexpand(true).build();
        title.add_css_class("card-dialog-title");
        crate::widgets::common::label_editable(&title, &gettext("Card title"));
        // Un título largo se parte en líneas en vez de ensanchar el diálogo
        crate::widgets::common::wrap_editable_label(&title);
        let number = gtk::Label::builder().valign(gtk::Align::Center).visible(false).selectable(true).build();
        number.add_css_class("dimmed");
        number.add_css_class("numeric");
        let title_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        title_row.append(&complete);
        title_row.append(&title);
        title_row.append(&number);
        let editing_notice = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .visible(false)
            .css_classes(["dimmed", "editing-notice"])
            .build();
        let buttons = adw::WrapBox::builder().child_spacing(6).line_spacing(6).visible(false).build();

        let actions = adw::WrapBox::builder().child_spacing(6).line_spacing(6).build();
        let info = adw::WrapBox::builder().child_spacing(24).line_spacing(12).build();
        let fields = CardFields::new(session, card_id);
        let template_banner = adw::Banner::builder()
            .title(gettext("This card is a template"))
            .button_label(gettext("_Create Card"))
            .action_name("card.from-template")
            .build();
        let mirror_banner =
            adw::Banner::builder().button_label(gettext("_Remove Mirror")).action_name("card.remove-mirror").build();

        // Descripción: vista con Markdown y edición
        let description_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
        description_box.add_css_class("description-view");
        let description_card = gtk::Box::new(gtk::Orientation::Vertical, 0);
        description_card.add_css_class("card");
        description_card.append(&description_box);
        let empty_label = gtk::Label::builder()
            .label(gettext("Add a more detailed description…"))
            .xalign(0.0)
            .css_classes(["dimmed"])
            .build();
        let empty_description =
            gtk::Button::builder().child(&empty_label).css_classes(["card", "empty-description"]).build();
        let description_editor =
            MarkdownEditor::new(&gettext("Description"), None, (160, 360), markdown_editor::Toolbar::Always);
        let editor_buttons = gtk::Box::builder().spacing(6).build();
        let insert_image = gtk::MenuButton::builder()
            .child(&icon_label_button("image-x-generic-symbolic", &gettext("Insert _Image")))
            .tooltip_text(gettext("Insert an image attached to this card (or paste one with Ctrl+V)"))
            .popover(&gtk::Popover::new())
            .hexpand(true)
            .halign(gtk::Align::Start)
            .build();
        insert_image.update_property(&[gtk::accessible::Property::Label(&gettext("Insert _Image").replace('_', ""))]);
        editor_buttons.append(&insert_image);
        let cancel = gtk::Button::with_label(&gettext("Cancel"));
        let save = gtk::Button::builder().label(gettext("Save")).css_classes(["suggested-action"]).build();
        editor_buttons.append(&cancel);
        editor_buttons.append(&save);
        let editor = gtk::Box::new(gtk::Orientation::Vertical, 6);
        editor.append(&description_editor.widget);
        editor.append(
            &gtk::Label::builder()
                .label(gettext("You can also write Markdown directly: **bold**, *italics*, lists and links."))
                .css_classes(["caption", "dimmed"])
                .wrap(true)
                .xalign(0.0)
                .build(),
        );
        editor.append(&editor_buttons);
        let description_stack = gtk::Stack::builder().vhomogeneous(false).build();
        description_stack.add_named(&description_card, Some("view"));
        description_stack.add_named(&empty_description, Some("empty"));
        description_stack.add_named(&editor, Some("edit"));
        let description_edit = gtk::Button::builder()
            .icon_name("document-edit-symbolic")
            .tooltip_text(gettext("Edit Description"))
            .css_classes(["flat"])
            .build();
        let history = gtk::Button::builder()
            .icon_name("document-open-recent-symbolic")
            .tooltip_text(gettext("Description History"))
            .css_classes(["flat"])
            .build();
        let description_suffix = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        description_suffix.append(&history);
        description_suffix.append(&description_edit);
        let description = section(&gettext("Description"));
        description.set_header_suffix(Some(&description_suffix));
        description.add(&description_stack);

        let checklists_box = gtk::Box::new(gtk::Orientation::Vertical, 18);
        let dependencies = crate::widgets::dependencies::Dependencies::new(session, card_id);

        let attachments = section(&gettext("Attachments"));
        let attach_menu = gio::Menu::new();
        attach_menu.append(Some(&gettext("_File…")), Some("card.attach-file"));
        attach_menu.append(Some(&gettext("_Link…")), Some("card.attach-link"));
        let attach_button = gtk::MenuButton::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text(gettext("Attach"))
            .menu_model(&attach_menu)
            .css_classes(["flat"])
            .build();
        attachments.set_header_suffix(Some(&attach_button));

        // Comentarios
        let comments = section(&gettext("Comments"));
        let composer_editor = MarkdownEditor::new(
            &gettext("Write a comment"),
            Some(&gettext("Write a comment…")),
            (64, 200),
            markdown_editor::Toolbar::WhileWriting,
        );
        let send = gtk::Button::builder()
            .label(gettext("Comment"))
            .css_classes(["suggested-action"])
            .halign(gtk::Align::End)
            .tooltip_text(gettext("Comment (Ctrl+Enter)"))
            .build();
        let comments_list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
        comments_list.add_css_class("boxed-list");
        comments_list.update_property(&[gtk::accessible::Property::Label(&gettext("Comments"))]);
        let reply_label =
            gtk::Label::builder().xalign(0.0).hexpand(true).ellipsize(gtk::pango::EllipsizeMode::End).build();
        reply_label.add_css_class("caption");
        let reply_cancel = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text(gettext("Cancel Reply"))
            .css_classes(["flat", "circular"])
            .build();
        let reply_bar = gtk::Box::builder().spacing(6).visible(false).build();
        reply_bar.append(&gtk::Image::from_icon_name("mail-reply-sender-symbolic"));
        reply_bar.append(&reply_label);
        reply_bar.append(&reply_cancel);
        let composer = gtk::Box::new(gtk::Orientation::Vertical, 6);
        composer.append(&reply_bar);
        composer.append(&composer_editor.widget);
        composer.append(&send);
        comments.add(&composer);
        let comments_holder = gtk::Box::new(gtk::Orientation::Vertical, 0);
        comments_holder.set_margin_top(12);
        comments_holder.append(&comments_list);
        comments.add(&comments_holder);

        let activity = adw::ExpanderRow::builder().title(gettext("Activity")).build();
        let activity_group = section("");
        activity_group.add(&activity);

        let cover_slot = gtk::Box::builder().orientation(gtk::Orientation::Vertical).visible(false).build();

        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(18)
            .margin_top(12)
            .margin_bottom(24)
            .margin_start(12)
            .margin_end(12)
            .build();
        for widget in [
            cover_slot.upcast_ref::<gtk::Widget>(),
            title_row.upcast_ref(),
            editing_notice.upcast_ref(),
            actions.upcast_ref(),
            buttons.upcast_ref(),
            info.upcast_ref(),
            fields.group.upcast_ref(),
            description.upcast_ref(),
            checklists_box.upcast_ref(),
            dependencies.group.upcast_ref(),
            attachments.upcast_ref(),
            comments.upcast_ref(),
            activity_group.upcast_ref(),
        ] {
            content.append(widget);
        }
        let clamp = adw::Clamp::builder().maximum_size(720).child(&content).build();
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&clamp)
            .propagate_natural_height(true)
            .build();
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.add_top_bar(&mirror_banner);
        toolbar.add_top_bar(&template_banner);
        toolbar.set_content(Some(&scroller));
        // Los avisos lanzados con el detalle abierto salen sobre él, no tapados (ver `window::toast`)
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&toolbar));
        let dialog = adw::Dialog::builder().content_width(760).content_height(820).child(&toasts).build();

        let watch_action = gio::SimpleAction::new_stateful("watch", None, &false.to_variant());
        let view = Rc::new(CardDialog {
            dialog,
            session: session.clone(),
            card_id: card_id.to_owned(),
            mirror_id: mirror_id.map(str::to_owned),
            mirror_banner,
            template_banner,
            fields,
            action_group: gio::SimpleActionGroup::new(),
            window_title,
            complete,
            title,
            actions,
            info,
            description_stack,
            description_box,
            description_shown: RefCell::new(None),
            description_editor,
            insert_image,
            description_edit,
            checklists_box,
            checklists: RefCell::new(HashMap::new()),
            attachments,
            attachment_rows: RefCell::new(Vec::new()),
            attachments_count: Cell::new(-1),
            attachments_data: RefCell::new(Vec::new()),
            cover_slot,
            cover_shown: RefCell::new(None),
            comments_list,
            comments_signature: RefCell::new(String::new()),
            revealed_comments: RefCell::new(HashSet::new()),
            composer: composer_editor.clone(),
            reply_bar,
            reply_label,
            reply_to: RefCell::new(None),
            activity,
            menu,
            watch_action,
            listener: Cell::new(0),
            updating: Cell::new(false),
            number,
            buttons,
            editing_notice,
            presence_board: session.replica().cards.get(card_id).and_then(|c| c.board_id.clone()),
            dependencies,
        });

        view.setup_actions();
        view.setup_file_input();
        view.build_action_bar();
        view.connect_editing(&cancel, &save, &empty_description);
        view.connect_comment_composer(&composer_editor, &send);
        view.connect_activity();
        let weak = Rc::downgrade(&view);
        reply_cancel.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.set_reply(None);
            }
        });
        let (s, id) = (session.clone(), card_id.to_owned());
        history.connect_clicked(move |button| crate::widgets::history_dialog::present(&s, &id, button));

        let weak = Rc::downgrade(&view);
        let id = session.connect(move |session, event| {
            let Some(view) = weak.upgrade() else { return };
            match event {
                Event::Changed(changes) => {
                    if !session.replica().cards.contains_key(&view.card_id) {
                        view.dialog.close();
                        return;
                    }
                    if let Some(mirror) = &view.mirror_id
                        && changes.cards.contains(mirror)
                    {
                        view.refresh();
                    }
                    let board = session.replica().cards.get(&view.card_id).and_then(|c| c.board_id.clone());
                    if changes.cards.contains(&view.card_id) || board.is_some_and(|b| changes.boards.contains(&b)) {
                        view.refresh();
                    }
                    // También si cambia el perfil: puede haberse bloqueado o desbloqueado a alguien
                    if changes.comments.contains(&view.card_id) || changes.structure {
                        view.refresh_comments();
                    }
                }
                Event::SignedOut => {
                    view.dialog.close();
                }
                Event::Presence(board) if view.presence_board.as_ref() == Some(board) => view.refresh_editing_notice(),
                Event::Status => view.refresh_editing_notice(),
                _ => {}
            }
        });
        view.listener.set(id);
        session.set_presence_card(view.presence_board.as_deref(), Some(card_id), None);
        // El comentario a medio escribir se recupera al volver (solo en este equipo)
        if let Some(draft) = session.replica().comment_draft(card_id) {
            composer_editor.set_text(&draft);
        }
        // El diálogo se mantiene vivo mientras está abierto
        let keep = RefCell::new(Some(view.clone()));
        view.dialog.connect_closed(move |_| {
            if let Some(view) = keep.borrow_mut().take() {
                view.save_draft();
            }
        });

        view.refresh();
        view.refresh_comments();
        view.session.load_comments(card_id);
        view.load_attachments();
        view.load_buttons();
        view.refresh_editing_notice();
        view
    }

    // ---- Números, enlaces, botones y presencia --------------------------------------------------

    /// `#42` en la descripción y los comentarios abre esa tarjeta del mismo tablero.
    fn connect_card_links(self: &Rc<Self>, label: &gtk::Label) {
        let weak = Rc::downgrade(self);
        label.connect_activate_link(move |_, uri| {
            let Some(number) = aediles_core::markdown::card_link_number(uri) else { return glib::Propagation::Proceed };
            if let Some(view) = weak.upgrade() {
                view.open_number(number);
            }
            glib::Propagation::Stop
        });
    }

    fn open_number(&self, number: i64) {
        let target = {
            let r = self.session.replica();
            let board = r.cards.get(&self.card_id).and_then(|c| c.board_id.clone());
            board.and_then(|b| {
                r.cards
                    .values()
                    .find(|c| c.board_id.as_deref() == Some(b.as_str()) && c.number == Some(number))
                    .map(|c| c.id.clone())
            })
        };
        match target {
            Some(id) if id == self.card_id => {}
            Some(id) => crate::window::open_card(&id),
            None => toast(&fill(&gettext("Card #{number} is not on this board"), &[("number", &number.to_string())])),
        }
    }

    /// Pide las reglas del tablero (con conexión) y muestra los botones de tarjeta activos.
    fn load_buttons(self: &Rc<Self>) {
        let Some(card) = self.card() else { return };
        let Some(board) = card.board_id.clone() else { return };
        if !self.can_edit() || card.is_template || card.mirror_of_id.is_some() || card.archived_at.is_some() {
            return;
        }
        if self.session.connection() != crate::session::Connection::Online {
            return;
        }
        let (weak, api) = (Rc::downgrade(self), self.session.api());
        glib::spawn_future_local(async move {
            let Ok(rules) = crate::runtime::run(async move { api.automations(&board).await }).await else { return };
            let Some(view) = weak.upgrade() else { return };
            while let Some(child) = view.buttons.first_child() {
                view.buttons.remove(&child);
            }
            let mut any = false;
            for rule in rules.iter().filter(|r| r.button() == Some(aediles_core::model::ButtonScope::Card)) {
                let button = gtk::Button::builder()
                    .child(&adw::ButtonContent::builder().icon_name("automation-symbolic").label(&rule.name).build())
                    .tooltip_text(rule.summary.actions.join(" · "))
                    .build();
                let (weak, id) = (Rc::downgrade(&view), rule.id.clone());
                button.connect_clicked(move |_| {
                    if let Some(view) = weak.upgrade() {
                        crate::widgets::automations::press(&view.session, &id, Some(&view.card_id));
                    }
                });
                view.buttons.append(&button);
                any = true;
            }
            view.buttons.set_visible(any);
        });
    }

    /// Avisa de quien está editando esta tarjeta ahora (sin contarse).
    fn refresh_editing_notice(&self) {
        let Some(board) = &self.presence_board else { return };
        let editing: Vec<(String, String)> = self
            .session
            .viewers(board)
            .into_iter()
            .filter(|v| v.card_id.as_deref() == Some(self.card_id.as_str()))
            .filter_map(|v| v.editing.map(|e| (v.name, e)))
            .collect();
        let text = editing
            .iter()
            .map(|(name, field)| {
                let template = if field == "title" {
                    gettext("{name} is editing the title")
                } else {
                    gettext("{name} is editing the description")
                };
                fill(&template, &[("name", name)])
            })
            .collect::<Vec<_>>()
            .join("\n");
        self.editing_notice.set_label(&text);
        self.editing_notice.set_visible(!text.is_empty());
    }

    fn set_editing(&self, field: Option<&str>) {
        self.session.set_presence_card(self.presence_board.as_deref(), Some(&self.card_id), field);
    }

    fn card(&self) -> Option<Card> {
        self.session.replica().cards.get(&self.card_id).cloned()
    }

    fn can_edit(&self) -> bool {
        let r = self.session.replica();
        match r.cards.get(&self.card_id) {
            Some(card) if card.inbox => true,
            Some(card) => card.board_id.as_ref().and_then(|b| r.boards.get(b)).is_some_and(|b| b.can_edit()),
            None => false,
        }
    }

    // ---- Acciones ---------------------------------------------------------------------------

    fn setup_actions(self: &Rc<Self>) {
        let group = self.action_group.clone();
        let simple: [DialogAction; 13] = [
            ("report", |v| moderation::report(&v.session, SubjectKind::Card, &v.card_id, &v.dialog)),
            ("copy-link", |v| {
                let (card, web) = (v.card(), v.session.config().and_then(|c| c.web_url));
                if let (Some(card), Some(web)) = (card, web)
                    && let Some(board) = card.board_id
                {
                    v.dialog.clipboard().set_text(&format!("{}/b/{board}/c/{}", web.trim_end_matches('/'), card.id));
                    toast(&gettext("Link copied"));
                }
            }),
            ("copy-number", |v| {
                if let Some(number) = v.card().and_then(|c| c.number) {
                    v.dialog.clipboard().set_text(&format!("#{number}"));
                    toast(&gettext("Number copied"));
                }
            }),
            ("move", |v| dialogs::move_card(&v.session, &v.card_id, &v.dialog)),
            ("copy", |v| dialogs::card_destination(&v.session, &v.card_id, Destination::Copy, &v.dialog)),
            ("from-template", |v| dialogs::card_destination(&v.session, &v.card_id, Destination::Template, &v.dialog)),
            ("mirror", |v| dialogs::card_destination(&v.session, &v.card_id, Destination::Mirror, &v.dialog)),
            ("template", |v| {
                let is_template = v.card().is_some_and(|c| c.is_template);
                let patch = CardPatch { is_template: Some(!is_template), ..CardPatch::default() };
                v.session.apply(|r| r.update_card(&v.card_id, patch));
            }),
            ("archive", |v| {
                crate::widgets::board_view::archive_with_undo(&v.session, &v.card_id);
                v.dialog.close();
            }),
            ("delete", |v| v.confirm_delete()),
            ("remove-mirror", |v| {
                if let Some(mirror) = &v.mirror_id {
                    v.session.apply(|r| r.delete_card(mirror));
                    toast(&gettext("Mirror removed"));
                }
                v.dialog.close();
            }),
            ("attach-file", |v| v.attach_file()),
            ("attach-link", |v| {
                dialogs::attach_link(&v.session, &v.card_id, &v.dialog, {
                    let weak = Rc::downgrade(v);
                    move || {
                        if let Some(v) = weak.upgrade() {
                            v.load_attachments();
                        }
                    }
                });
            }),
        ];
        for (name, handler) in simple {
            let action = gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                if let Some(view) = weak.upgrade() {
                    handler(&view);
                }
            });
            group.add_action(&action);
        }
        let weak = Rc::downgrade(self);
        self.watch_action.connect_change_state(move |action, state| {
            let Some(view) = weak.upgrade() else { return };
            let Some(watching) = state.and_then(glib::Variant::get::<bool>) else { return };
            action.set_state(&watching.to_variant());
            if !view.updating.get() {
                view.session.apply(|r| r.watch_card(&view.card_id, watching));
            }
        });
        group.add_action(&self.watch_action);
        // Posponer el vencimiento conservando la hora (docs/personalizacion.md#posponer)
        let snooze = gio::SimpleAction::new("snooze", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        snooze.connect_activate(move |_, parameter| {
            let Some(view) = weak.upgrade() else { return };
            let which = match parameter.and_then(glib::Variant::get::<String>).as_deref() {
                Some("monday") => Snooze::Monday,
                Some("week") => Snooze::Week,
                _ => Snooze::Tomorrow,
            };
            let previous = view.card().and_then(|c| c.due_at);
            let tz = aediles_core::jiff::tz::TimeZone::system();
            let Some(at) = snoozed(previous.as_deref(), which, &tz, aediles_core::jiff::Timestamp::now()) else {
                return;
            };
            view.session.apply(|r| {
                r.update_card(&view.card_id, CardPatch { due_at: Some(Some(at.clone())), ..CardPatch::default() });
            });
            let (s, id) = (view.session.clone(), view.card_id.clone());
            crate::window::toast_with_undo(
                &fill(&gettext("Due date moved to {date}"), &[("date", &due_label(&at))]),
                move || {
                    s.apply(|r| {
                        r.update_card(&id, CardPatch { due_at: Some(previous.clone()), ..CardPatch::default() });
                    });
                },
            );
        });
        group.add_action(&snooze);
        self.dialog.insert_action_group("card", Some(&group));

        let weak = Rc::downgrade(self);
        self.complete.connect_toggled(move |check| {
            if let Some(view) = weak.upgrade()
                && !view.updating.get()
            {
                view.session.apply(|r| r.complete_card(&view.card_id, check.is_active()));
            }
        });
        let weak = Rc::downgrade(self);
        self.title.connect_editing_notify(move |label| {
            let Some(view) = weak.upgrade() else { return };
            view.set_editing(label.is_editing().then_some("title"));
            if label.is_editing() || view.updating.get() {
                return;
            }
            let text = label.text().trim().to_owned();
            let current = view.card().map(|c| c.title).unwrap_or_default();
            if text.is_empty() {
                label.set_text(&current);
            } else if text != current {
                let patch = CardPatch { title: Some(text), ..CardPatch::default() };
                view.session.apply(|r| r.update_card(&view.card_id, patch));
            }
        });
    }

    fn card_menu(&self, card: &Card) -> gio::Menu {
        let menu = gio::Menu::new();
        let first = gio::Menu::new();
        first.append(Some(&gettext("_Watch")), Some("card.watch"));
        first.append(Some(&gettext("_Move…")), Some("card.move"));
        first.append(Some(&gettext("_Copy…")), Some("card.copy"));
        if card.board_id.is_some() && !card.is_template && card.archived_at.is_none() {
            first.append(Some(&gettext("M_irror…")), Some("card.mirror"));
        }
        if card.board_id.is_some() {
            let label = if card.is_template { gettext("_Stop Being a Template") } else { gettext("Make _Template") };
            first.append(Some(&label), Some("card.template"));
        }
        menu.append_section(None, &first);
        let share = gio::Menu::new();
        if card.board_id.is_some() && self.session.config().and_then(|c| c.web_url).is_some() {
            share.append(Some(&gettext("Copy _Link")), Some("card.copy-link"));
        }
        if card.number.is_some() {
            share.append(Some(&gettext("Copy _Number")), Some("card.copy-number"));
        }
        if share.n_items() > 0 {
            menu.append_section(None, &share);
        }
        // Las de la bandeja son solo de uno mismo: no hay a quién denunciar
        if card.board_id.is_some() && !card.inbox {
            let report = gio::Menu::new();
            report.append(Some(&gettext("_Report…")), Some("card.report"));
            menu.append_section(None, &report);
        }
        let second = gio::Menu::new();
        second.append(Some(&gettext("_Archive")), Some("card.archive"));
        let me = self.session.me().map(|m| m.id);
        let is_admin = card.board_id.as_ref().and_then(|b| self.session.replica().boards.get(b).map(|b| b.is_admin()));
        if card.created_by == me || is_admin == Some(true) || card.inbox {
            second.append(Some(&gettext("_Delete…")), Some("card.delete"));
        }
        menu.append_section(None, &second);
        menu
    }

    fn build_action_bar(self: &Rc<Self>) {
        let make = |icon: &str, label: &str, popover: &gtk::Popover| {
            let button = gtk::MenuButton::builder().child(&icon_label_button(icon, label)).popover(popover).build();
            // Sin un nombre propio, el lector leería también todo el texto de su menú
            button.update_property(&[gtk::accessible::Property::Label(&label.replace('_', ""))]);
            self.actions.append(&button);
            button
        };
        make("tag-symbolic", &gettext("_Labels"), &card_popovers::labels(&self.session, &self.card_id));
        make("clock-symbolic", &gettext("_Dates"), &card_popovers::dates(&self.session, &self.card_id));
        make(
            "checkbox-checked-symbolic",
            &gettext("_Checklist"),
            &card_popovers::new_checklist(&self.session, &self.card_id),
        );
        make("system-users-symbolic", &gettext("M_embers"), &card_popovers::members(&self.session, &self.card_id));
        make("applications-graphics-symbolic", &gettext("Co_ver"), &card_popovers::cover(&self.session, &self.card_id));
    }

    // ---- Refresco ---------------------------------------------------------------------------

    fn refresh(self: &Rc<Self>) {
        let Some(card) = self.card() else { return };
        let (list_name, board_name, board_editable, labels, members, watching) = {
            let r = self.session.replica();
            let list = card.list_id.as_ref().and_then(|l| r.lists.get(l)).map(|l| l.name.clone());
            let board = card.board_id.as_ref().and_then(|b| r.boards.get(b));
            let labels: Vec<_> = card.label_ids.iter().filter_map(|id| r.labels.get(id).cloned()).collect();
            let members: Vec<_> = card.member_ids.iter().filter_map(|id| r.user_by_id(id)).collect();
            (
                list,
                board.map(|b| b.name.clone()),
                board.is_some_and(|b| b.can_edit()),
                labels,
                members,
                r.is_watching(&self.card_id),
            )
        };
        let editable = card.inbox || board_editable;
        self.updating.set(true);
        if card.inbox {
            self.window_title.set_title(&gettext("Inbox"));
            self.window_title.set_subtitle("");
        } else {
            self.window_title.set_title(&list_name.unwrap_or_default());
            self.window_title.set_subtitle(&board_name.unwrap_or_default());
        }
        self.dialog.set_title(&card.title);
        // Sin número hasta que la tarjeta llega al servidor (y nunca en la bandeja)
        match card.number.filter(|_| !card.inbox) {
            Some(number) => {
                self.number.set_label(&format!("#{number}"));
                self.number.set_tooltip_text(Some(&fill(
                    &gettext("Card number {number}"),
                    &[("number", &number.to_string())],
                )));
                self.number.set_visible(true);
            }
            None => self.number.set_visible(false),
        }
        if !self.title.is_editing() && self.title.text() != card.title {
            self.title.set_text(&card.title);
        }
        self.title.set_editable(editable);
        self.complete.set_active(card.is_completed());
        self.complete.set_sensitive(editable);
        self.watch_action.set_state(&watching.to_variant());
        self.menu.set_menu_model(Some(&self.card_menu(&card)));
        self.actions.set_visible(editable);
        // Etiquetas y miembros son del tablero: no en la bandeja
        let mut child = self.actions.first_child();
        let mut index = 0;
        while let Some(widget) = child {
            if index == 0 || index == 3 {
                widget.set_visible(!card.inbox);
            }
            index += 1;
            child = widget.next_sibling();
        }
        self.updating.set(false);

        self.refresh_info(&card, &labels, &members, editable);
        self.fields.refresh(editable);
        self.template_banner.set_revealed(card.is_template);
        for (name, enabled) in [("template", editable), ("move", editable)] {
            if let Some(action) = self.action_group.lookup_action(name).and_downcast::<gio::SimpleAction>() {
                action.set_enabled(enabled);
            }
        }
        self.refresh_mirror_banner();
        self.refresh_cover(&card);
        self.refresh_description(&card, editable);
        self.refresh_checklists(editable);
        self.dependencies.refresh(editable && !card.is_template);
        if self.attachments_count.get() != card.badges.attachments {
            self.load_attachments();
        }
        self.description_edit.set_visible(editable);
    }

    /// La portada de imagen arriba del detalle, aunque el tablero no las muestre en sus tarjetas.
    /// Si cambia, se repintan también las filas de los adjuntos (cuál es la portada).
    fn refresh_cover(self: &Rc<Self>, card: &Card) {
        let attachment = card.cover_attachment().map(str::to_owned);
        if *self.cover_shown.borrow() == attachment {
            return;
        }
        while let Some(child) = self.cover_slot.first_child() {
            self.cover_slot.remove(&child);
        }
        if let Some(id) = &attachment {
            let picture = crate::covers::picture(&self.session, &card.id, id);
            picture.set_size_request(-1, 120);
            let frame = adw::Clamp::builder()
                .orientation(gtk::Orientation::Vertical)
                .maximum_size(220)
                .tightening_threshold(220)
                .overflow(gtk::Overflow::Hidden)
                .css_classes(["card-detail-cover"])
                .child(&picture)
                .build();
            self.cover_slot.append(&frame);
        }
        self.cover_slot.set_visible(attachment.is_some());
        self.cover_shown.replace(attachment);
        if !self.attachments_data.borrow().is_empty() {
            let data = self.attachments_data.borrow().clone();
            self.show_attachments(&data);
        }
    }

    /// Aviso de que la tarjeta se ha abierto desde una espejo, con la opción de quitarla.
    fn refresh_mirror_banner(&self) {
        let Some(mirror_id) = &self.mirror_id else { return };
        let (board, editable) = {
            let r = self.session.replica();
            let board = r.cards.get(mirror_id).and_then(|m| m.board_id.as_ref()).and_then(|b| r.boards.get(b));
            (board.map(|b| b.name.clone()), board.is_some_and(|b| b.can_edit()))
        };
        let Some(board) = board else {
            self.mirror_banner.set_revealed(false);
            return;
        };
        // AdwBanner interpreta marcado: el nombre del tablero lo pone otra persona
        self.mirror_banner.set_title(&fill(
            &gettext("Opened from a mirror card in “{board}”"),
            &[("board", &glib::markup_escape_text(&board))],
        ));
        self.mirror_banner.set_button_label(editable.then(|| gettext("_Remove Mirror")).as_deref());
        self.mirror_banner.set_revealed(true);
    }

    fn refresh_info(
        &self,
        card: &Card,
        labels: &[aediles_core::model::Label],
        members: &[aediles_core::model::UserSummary],
        editable: bool,
    ) {
        while let Some(child) = self.info.first_child() {
            self.info.remove(&child);
        }
        let block = |title: &str, content: &gtk::Widget| {
            let b = gtk::Box::new(gtk::Orientation::Vertical, 6);
            b.append(
                &gtk::Label::builder().label(title).xalign(0.0).css_classes(["caption-heading", "dimmed"]).build(),
            );
            b.append(content);
            self.info.append(&b);
        };
        if !labels.is_empty() {
            let wrap = adw::WrapBox::builder().child_spacing(4).line_spacing(4).build();
            for label in labels {
                wrap.append(&label_pill(label, true));
            }
            block(&gettext("Labels"), wrap.upcast_ref());
        }
        if !members.is_empty() {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            for member in members {
                row.append(&avatar(&self.session, member, 28));
            }
            block(&gettext("Members"), row.upcast_ref());
        }
        if let (Some(due), Some(state)) = (card.due_at.as_deref(), due_state(card)) {
            let label = gtk::Label::builder().label(due_label(due)).xalign(0.0).build();
            label.add_css_class("badge");
            let (css, text) = match state {
                DueState::Done => ("done", gettext("Completed")),
                DueState::Overdue => ("overdue", gettext("Overdue")),
                DueState::Soon => ("due-soon", gettext("Due soon")),
                DueState::Later => ("", String::new()),
            };
            if !css.is_empty() {
                label.add_css_class(css);
                label.set_tooltip_text(Some(&text));
            }
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            row.append(&label);
            if editable && !card.is_completed() {
                let menu = gio::Menu::new();
                menu.append(Some(&gettext("_Tomorrow")), Some("card.snooze('tomorrow')"));
                menu.append(Some(&gettext("Next _Monday")), Some("card.snooze('monday')"));
                menu.append(Some(&gettext("One _Week Later")), Some("card.snooze('week')"));
                let snooze = gtk::MenuButton::builder()
                    .label(gettext("Snooze"))
                    .menu_model(&menu)
                    .tooltip_text(gettext("Move the due date, keeping its time"))
                    .css_classes(["flat", "small-button"])
                    .valign(gtk::Align::Center)
                    .build();
                row.append(&snooze);
            }
            block(&gettext("Due Date"), row.upcast_ref());
        }
        // Mi recordatorio personal: solo lo veo yo
        let reminder = self.session.replica().reminder_of(&card.id).map(str::to_owned);
        if let Some(at) = reminder {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let label = gtk::Label::builder().label(due_label(&at)).xalign(0.0).build();
            label.add_css_class("badge");
            row.append(
                &gtk::Image::builder()
                    .icon_name("alarm-symbolic")
                    .accessible_role(gtk::AccessibleRole::Presentation)
                    .build(),
            );
            row.append(&label);
            let remove = gtk::Button::builder()
                .icon_name("window-close-symbolic")
                .tooltip_text(gettext("Remove Reminder"))
                .css_classes(["flat", "circular"])
                .valign(gtk::Align::Center)
                .build();
            let (s, id) = (self.session.clone(), card.id.clone());
            remove.connect_clicked(move |_| s.apply(|r| r.set_reminder(&id, None)));
            row.append(&remove);
            block(&gettext("My Reminder"), row.upcast_ref());
        }
        self.info.set_visible(self.info.first_child().is_some());
    }

    fn refresh_description(self: &Rc<Self>, card: &Card, editable: bool) {
        if self.description_stack.visible_child_name().as_deref() == Some("edit") {
            return;
        }
        match card.description.as_deref().filter(|d| !d.trim().is_empty()) {
            Some(text) => {
                self.render_description(text);
                self.description_stack.set_visible_child_name("view");
            }
            None => {
                self.description_stack.set_visible_child_name("empty");
                self.description_stack.set_visible(editable);
            }
        }
    }

    /// Pinta la descripción: el Markdown en etiquetas y, entre ellas, las imágenes adjuntas a esta
    /// tarjeta (`![texto](attachment:ID)`). Una referencia a algo que no es una imagen de la tarjeta
    /// se queda en texto; nunca se carga nada de fuera.
    fn render_description(self: &Rc<Self>, text: &str) {
        let known = !self.attachments_data.borrow().is_empty() || self.attachments_count.get() == 0;
        let key = (text.to_owned(), known);
        if self.description_shown.borrow().as_ref() == Some(&key) {
            return;
        }
        self.description_shown.replace(Some(key));
        while let Some(child) = self.description_box.first_child() {
            self.description_box.remove(&child);
        }
        let images: Vec<String> = self
            .attachments_data
            .borrow()
            .iter()
            .filter(|a| card_popovers::is_cover_image(a))
            .map(|a| a.id.clone())
            .collect();
        for segment in segments(text) {
            match segment {
                // Si aún no se sabe qué adjuntos hay, se intenta: la API solo sirve imágenes de esta tarjeta
                Segment::Image { alt, attachment_id } if !known || images.contains(&attachment_id) => {
                    let picture = crate::covers::inline_picture(&self.session, &self.card_id, &attachment_id, &alt);
                    picture.set_tooltip_text(Some(&alt).filter(|a| !a.is_empty()).map(|a| a.as_str()));
                    self.description_box.append(&picture);
                }
                Segment::Image { alt, .. } => {
                    let label = gtk::Label::builder().label(&alt).xalign(0.0).css_classes(["dimmed"]).build();
                    self.description_box.append(&label);
                }
                Segment::Text(markdown) => {
                    let label = gtk::Label::builder()
                        .wrap(true)
                        .wrap_mode(gtk::pango::WrapMode::WordChar)
                        .xalign(0.0)
                        .selectable(true)
                        .use_markup(true)
                        .label(markdown_markup(&markdown))
                        .build();
                    self.connect_card_links(&label);
                    self.description_box.append(&label);
                }
            }
        }
    }

    /// Inserta en el editor de la descripción la referencia a una imagen adjunta, donde está el cursor.
    fn insert_image_reference(&self, name: &str, attachment_id: &str) {
        let buffer = self.description_editor.view.buffer();
        let alt = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
        let mut reference = image_reference(alt, attachment_id);
        let mut cursor = buffer.iter_at_mark(&buffer.get_insert());
        if !cursor.starts_line() {
            reference.insert(0, '\n');
        }
        reference.push('\n');
        buffer.insert(&mut cursor, &reference);
        self.description_editor.view.grab_focus();
    }

    /// «Insertar imagen»: las imágenes ya adjuntas a la tarjeta.
    fn fill_insert_image(self: &Rc<Self>) {
        let Some(popover) = self.insert_image.popover() else { return };
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let images: Vec<Attachment> =
            self.attachments_data.borrow().iter().filter(|a| card_popovers::is_cover_image(a)).cloned().collect();
        if images.is_empty() {
            content.append(
                &gtk::Label::builder()
                    .label(gettext("This card has no images yet. Paste one with Ctrl+V or attach it first."))
                    .wrap(true)
                    .max_width_chars(30)
                    .margin_top(6)
                    .margin_bottom(6)
                    .margin_start(6)
                    .margin_end(6)
                    .build(),
            );
        }
        for image in images {
            let button = gtk::Button::builder().css_classes(["flat"]).build();
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 9);
            row.append(&gtk::Image::from_icon_name("image-x-generic-symbolic"));
            row.append(
                &gtk::Label::builder()
                    .label(&image.name)
                    .ellipsize(gtk::pango::EllipsizeMode::Middle)
                    .max_width_chars(28)
                    .build(),
            );
            button.set_child(Some(&row));
            let (weak, name, id, pop) =
                (Rc::downgrade(self), image.name.clone(), image.id.clone(), popover.downgrade());
            button.connect_clicked(move |_| {
                if let Some(p) = pop.upgrade() {
                    p.popdown();
                }
                if let Some(view) = weak.upgrade() {
                    view.insert_image_reference(&name, &id);
                }
            });
            content.append(&button);
        }
        popover.set_child(Some(&content));
    }

    fn connect_editing(self: &Rc<Self>, cancel: &gtk::Button, save: &gtk::Button, empty: &gtk::Button) {
        // Pegar una imagen en la descripción la adjunta e inserta su referencia
        let paste = gtk::EventControllerKey::new();
        paste.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        paste.connect_key_pressed(move |_, key, _, modifiers| {
            let Some(view) = weak.upgrade() else { return glib::Propagation::Proceed };
            if !(matches!(key, gdk::Key::v | gdk::Key::V) && modifiers.contains(gdk::ModifierType::CONTROL_MASK)) {
                return glib::Propagation::Proceed;
            }
            let reload = Rc::downgrade(&view);
            let pasted =
                attach::paste_image(&view.session, &view.card_id, &view.description_editor.view, move |id, name| {
                    if let Some(view) = reload.upgrade() {
                        view.insert_image_reference(&name, &id);
                        view.load_attachments();
                    }
                });
            if pasted { glib::Propagation::Stop } else { glib::Propagation::Proceed }
        });
        self.description_editor.view.add_controller(paste);
        if let Some(popover) = self.insert_image.popover() {
            let weak = Rc::downgrade(self);
            popover.connect_show(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.fill_insert_image();
                }
            });
        }

        let start = {
            let weak = Rc::downgrade(self);
            move || {
                let Some(view) = weak.upgrade() else { return };
                let text = view.card().and_then(|c| c.description).unwrap_or_default();
                view.description_editor.set_text(&text);
                view.description_stack.set_visible(true);
                view.description_stack.set_visible_child_name("edit");
                view.description_editor.view.grab_focus();
                view.set_editing(Some("description"));
            }
        };
        let start = Rc::new(start);
        let s = start.clone();
        self.description_edit.connect_clicked(move |_| s());
        let s = start.clone();
        empty.connect_clicked(move |_| s());

        let finish = {
            let weak = Rc::downgrade(self);
            move |save: bool| {
                let Some(view) = weak.upgrade() else { return };
                if save {
                    let text = view.description_editor.text();
                    let current = view.card().and_then(|c| c.description).unwrap_or_default();
                    if text != current.trim() {
                        let value = (!text.is_empty()).then_some(text);
                        let patch = CardPatch { description: Some(value), ..CardPatch::default() };
                        view.session.apply(|r| r.update_card(&view.card_id, patch));
                    }
                }
                view.description_stack.set_visible_child_name("view");
                view.set_editing(None);
                view.refresh();
            }
        };
        let finish = Rc::new(finish);
        let f = finish.clone();
        cancel.connect_clicked(move |_| f(false));
        let f = finish.clone();
        save.connect_clicked(move |_| f(true));
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            if key == gdk::Key::Escape {
                finish(false);
                return glib::Propagation::Stop;
            }
            if matches!(key, gdk::Key::Return | gdk::Key::KP_Enter)
                && modifiers.contains(gdk::ModifierType::CONTROL_MASK)
            {
                finish(true);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.description_editor.view.add_controller(keys);
    }

    // ---- Checklists -----------------------------------------------------------------------------

    fn refresh_checklists(self: &Rc<Self>, editable: bool) {
        let (checklists, items) = {
            let r = self.session.replica();
            let checklists = r.checklists_of(&self.card_id);
            let items: HashMap<Id, Vec<ChecklistItem>> =
                checklists.iter().map(|c| (c.id.clone(), r.items_of(&c.id))).collect();
            (checklists, items)
        };
        let mut existing = self.checklists.take();
        let mut current = HashMap::new();
        let mut previous: Option<gtk::Widget> = None;
        for checklist in &checklists {
            let group = existing.remove(&checklist.id).unwrap_or_else(|| self.new_checklist_group(&checklist.id));
            if group.group.parent().is_none() {
                self.checklists_box.insert_child_after(&group.group, previous.as_ref());
            } else {
                self.checklists_box.reorder_child_after(&group.group, previous.as_ref());
            }
            previous = Some(group.group.clone().upcast());
            let list = items.get(&checklist.id).cloned().unwrap_or_default();
            let done = list.iter().filter(|i| i.checked).count();
            group.group.set_title(&glib::markup_escape_text(&checklist.title));
            group.group.set_description(Some(&fill(
                &gettext("{done} of {total} done"),
                &[("done", &done.to_string()), ("total", &list.len().to_string())],
            )));
            group.add.set_visible(editable);
            let signature = format!("{}|{editable}", serde_json::to_string(&list).unwrap_or_default());
            if *group.signature.borrow() != signature {
                *group.signature.borrow_mut() = signature;
                for row in group.rows.take() {
                    group.group.remove(&row);
                }
                let mut rows = Vec::new();
                for item in &list {
                    let row = self.item_row(item, editable);
                    group.group.add(&row);
                    rows.push(row.upcast::<gtk::Widget>());
                }
                // El campo para añadir va siempre al final
                group.group.remove(&group.add);
                group.group.add(&group.add);
                *group.rows.borrow_mut() = rows;
            }
            current.insert(checklist.id.clone(), group);
        }
        for (_, group) in existing {
            self.checklists_box.remove(&group.group);
        }
        *self.checklists.borrow_mut() = current;
        self.checklists_box.set_visible(!checklists.is_empty());
    }

    fn new_checklist_group(self: &Rc<Self>, checklist_id: &str) -> Rc<ChecklistGroup> {
        let group = adw::PreferencesGroup::new();
        let menu = gio::Menu::new();
        menu.append(Some(&gettext("_Rename…")), Some("checklist.rename"));
        menu.append(Some(&gettext("_Delete")), Some("checklist.delete"));
        let button = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .menu_model(&menu)
            .tooltip_text(gettext("Checklist Menu"))
            .css_classes(["flat"])
            .build();
        group.set_header_suffix(Some(&button));
        let actions = gio::SimpleActionGroup::new();
        let rename = gio::SimpleAction::new("rename", None);
        let (weak, id) = (Rc::downgrade(self), checklist_id.to_owned());
        rename.connect_activate(move |_, _| {
            if let Some(view) = weak.upgrade() {
                let current = view.session.replica().checklists.get(&id).map(|c| c.title.clone()).unwrap_or_default();
                let (session, id) = (view.session.clone(), id.clone());
                dialogs::ask_text(
                    &view.dialog,
                    &gettext("Rename Checklist"),
                    &gettext("Rename"),
                    &current,
                    move |title| {
                        session.apply(|r| r.update_checklist(&id, &title));
                    },
                );
            }
        });
        let delete = gio::SimpleAction::new("delete", None);
        let (weak, id) = (Rc::downgrade(self), checklist_id.to_owned());
        delete.connect_activate(move |_, _| {
            if let Some(view) = weak.upgrade() {
                view.session.apply(|r| r.delete_checklist(&id));
            }
        });
        actions.add_action(&rename);
        actions.add_action(&delete);
        group.insert_action_group("checklist", Some(&actions));

        let add = adw::EntryRow::builder().title(gettext("Add an item")).show_apply_button(true).build();
        let (weak, id) = (Rc::downgrade(self), checklist_id.to_owned());
        let submit = move |row: &adw::EntryRow| {
            let text = row.text().trim().to_owned();
            if text.is_empty() {
                return;
            }
            row.set_text("");
            if let Some(view) = weak.upgrade() {
                view.session.apply(|r| r.create_item(&id, &text));
                let row = row.clone();
                glib::idle_add_local_once(move || {
                    row.grab_focus();
                });
            }
        };
        let submit = Rc::new(submit);
        let s = submit.clone();
        add.connect_apply(move |row| s(row));
        add.connect_entry_activated(move |row| submit(row));
        group.add(&add);
        Rc::new(ChecklistGroup { group, rows: RefCell::new(Vec::new()), add, signature: RefCell::new(String::new()) })
    }

    fn item_row(self: &Rc<Self>, item: &ChecklistItem, editable: bool) -> adw::EntryRow {
        let row = adw::EntryRow::builder().text(&item.text).show_apply_button(true).editable(editable).build();
        row.add_css_class("untitled");
        // Sin título visible: el lector anuncia «Elemento de la checklist» y lee su texto
        crate::widgets::common::label_editable(&row, &gettext("Checklist item"));
        let check =
            gtk::CheckButton::builder().active(item.checked).valign(gtk::Align::Center).sensitive(editable).build();
        check.update_property(&[gtk::accessible::Property::Label(&fill(
            &gettext("Done: {item}"),
            &[("item", &item.text)],
        ))]);
        if item.checked {
            row.add_css_class("dimmed");
        }
        row.add_prefix(&check);
        let (weak, id) = (Rc::downgrade(self), item.id.clone());
        check.connect_toggled(move |check| {
            if let Some(view) = weak.upgrade() {
                view.session.apply(|r| r.update_item(&id, None, Some(check.is_active())));
            }
        });
        let (weak, id) = (Rc::downgrade(self), item.id.clone());
        row.connect_apply(move |row| {
            let text = row.text().trim().to_owned();
            if let Some(view) = weak.upgrade()
                && !text.is_empty()
            {
                view.session.apply(|r| r.update_item(&id, Some(&text), None));
            }
        });
        if editable {
            // Menú del elemento: convertirlo en tarjeta o borrarlo
            let menu = gio::Menu::new();
            menu.append(Some(&gettext("_Convert to Card…")), Some("item.convert"));
            menu.append(Some(&gettext("_Delete")), Some("item.delete"));
            let button = gtk::MenuButton::builder()
                .icon_name("view-more-symbolic")
                .menu_model(&menu)
                .tooltip_text(gettext("Item Menu"))
                .valign(gtk::Align::Center)
                .css_classes(["flat"])
                .build();
            let actions = gio::SimpleActionGroup::new();
            let convert = gio::SimpleAction::new("convert", None);
            let (weak, id) = (Rc::downgrade(self), item.id.clone());
            convert.connect_activate(move |_, _| {
                if let Some(view) = weak.upgrade() {
                    dialogs::convert_item(&view.session, &id, &view.card_id, &view.dialog);
                }
            });
            let delete = gio::SimpleAction::new("delete", None);
            let (weak, id) = (Rc::downgrade(self), item.id.clone());
            delete.connect_activate(move |_, _| {
                if let Some(view) = weak.upgrade() {
                    view.session.apply(|r| r.delete_item(&id));
                }
            });
            actions.add_action(&convert);
            actions.add_action(&delete);
            row.insert_action_group("item", Some(&actions));
            row.add_suffix(&button);
        }
        row
    }

    // ---- Adjuntos ---------------------------------------------------------------------------------

    fn load_attachments(self: &Rc<Self>) {
        let count = self.card().map_or(0, |c| c.badges.attachments);
        self.attachments_count.set(count);
        let weak = Rc::downgrade(self);
        let api = self.session.api();
        let id = self.card_id.clone();
        glib::spawn_future_local(async move {
            let result = run(async move { api.card(&id).await }).await;
            let Some(view) = weak.upgrade() else { return };
            let attachments: Vec<Attachment> = match result {
                Ok(detail) => {
                    detail.get("attachments").and_then(|a| serde_json::from_value(a.clone()).ok()).unwrap_or_default()
                }
                Err(_) => {
                    view.attachments.set_description(Some(&gettext("Attachments are shown with a connection.")));
                    return;
                }
            };
            view.attachments.set_description(
                if attachments.is_empty() { Some(gettext("No attachments")) } else { None }.as_deref(),
            );
            view.show_attachments(&attachments);
        });
    }

    fn show_attachments(self: &Rc<Self>, attachments: &[Attachment]) {
        for row in self.attachment_rows.take() {
            self.attachments.remove(&row);
        }
        *self.attachments_data.borrow_mut() = attachments.to_vec();
        if let Some(text) =
            self.card().and_then(|c| c.description).filter(|d| d.contains(aediles_core::markdown::ATTACHMENT_IMAGE))
            && self.description_stack.visible_child_name().as_deref() == Some("view")
        {
            self.render_description(&text);
        }
        let mut rows = Vec::new();
        let editable = self.can_edit();
        let cover = self.card().and_then(|c| c.cover_attachment().map(str::to_owned));
        let me = self.session.me().map(|m| m.id);
        for attachment in attachments {
            let is_link = attachment.kind == "link";
            let subtitle = if is_link {
                attachment.url.clone().unwrap_or_default()
            } else {
                let size = attachment.size.map(file_size).unwrap_or_default();
                [size, relative(attachment.created_at.as_deref())]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ")
            };
            let is_cover = cover.as_deref() == Some(attachment.id.as_str());
            let subtitle = if is_cover { format!("{} · {subtitle}", gettext("Cover")) } else { subtitle };
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&attachment.name))
                .subtitle(glib::markup_escape_text(&subtitle))
                .subtitle_lines(1)
                .build();
            row.add_prefix(&gtk::Image::from_icon_name(if is_link {
                "insert-link-symbolic"
            } else {
                "mail-attachment-symbolic"
            }));
            // Pulsar la fila lo abre: un enlace, en el navegador; un fichero, con su vista previa
            row.set_activatable(true);
            let (weak, item) = (Rc::downgrade(self), attachment.clone());
            row.connect_activated(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.open_attachment(&item);
                }
            });
            let action = gtk::Button::builder()
                .icon_name(if is_link { "web-browser-symbolic" } else { "document-save-symbolic" })
                .tooltip_text(if is_link { gettext("Open Link") } else { gettext("Save As…") })
                .valign(gtk::Align::Center)
                .css_classes(["flat"])
                .build();
            let (weak, item) = (Rc::downgrade(self), attachment.clone());
            action.connect_clicked(move |_| {
                let Some(view) = weak.upgrade() else { return };
                if item.kind == "link" {
                    view.open_attachment(&item);
                } else {
                    preview_dialog::save_as(&view.session, &item, &view.dialog);
                }
            });
            row.add_suffix(&action);
            // Una imagen puede ser la portada (como en Trello); por la cola, también sin conexión
            if editable && card_popovers::is_cover_image(attachment) {
                let toggle = gtk::ToggleButton::builder()
                    .icon_name("image-x-generic-symbolic")
                    .tooltip_text(if is_cover { gettext("Remove Cover") } else { gettext("Use as Cover") })
                    .active(is_cover)
                    .valign(gtk::Align::Center)
                    .css_classes(["flat"])
                    .build();
                let (session, card_id, attachment_id) =
                    (self.session.clone(), self.card_id.clone(), attachment.id.clone());
                toggle.connect_toggled(move |toggle| {
                    let card = session.replica().cards.get(&card_id).cloned();
                    let current = card.as_ref().and_then(|c| c.cover_attachment()).map(str::to_owned);
                    if toggle.is_active() && current.as_deref() != Some(attachment_id.as_str()) {
                        let size = if card.is_some_and(|c| c.cover_full()) { "full" } else { "normal" };
                        card_popovers::set_cover(
                            &session,
                            &card_id,
                            Some(serde_json::json!({ "attachment_id": attachment_id, "size": size })),
                        );
                    } else if !toggle.is_active() && current.as_deref() == Some(attachment_id.as_str()) {
                        card_popovers::set_cover(&session, &card_id, None);
                    }
                });
                row.add_suffix(&toggle);
            }
            if editable {
                let delete = gtk::Button::builder()
                    .icon_name("edit-delete-symbolic")
                    .tooltip_text(gettext("Delete Attachment"))
                    .valign(gtk::Align::Center)
                    .css_classes(["flat"])
                    .build();
                let (weak, item) = (Rc::downgrade(self), attachment.id.clone());
                delete.connect_clicked(move |_| {
                    if let Some(view) = weak.upgrade() {
                        view.delete_attachment(&item);
                    }
                });
                row.add_suffix(&delete);
            }
            // Lo que ha subido otra persona se puede denunciar
            if attachment.user_id.as_deref() != me.as_deref() {
                let menu = gio::Menu::new();
                menu.append(Some(&gettext("_Report…")), Some("attachment.report"));
                let more = gtk::MenuButton::builder()
                    .icon_name("view-more-symbolic")
                    .menu_model(&menu)
                    .tooltip_text(gettext("Attachment Menu"))
                    .valign(gtk::Align::Center)
                    .css_classes(["flat"])
                    .build();
                let report = gio::SimpleAction::new("report", None);
                let (weak, id) = (Rc::downgrade(self), attachment.id.clone());
                report.connect_activate(move |_, _| {
                    if let Some(view) = weak.upgrade() {
                        moderation::report(&view.session, SubjectKind::Attachment, &id, &view.dialog);
                    }
                });
                let actions = gio::SimpleActionGroup::new();
                actions.add_action(&report);
                more.insert_action_group("attachment", Some(&actions));
                row.add_suffix(&more);
            }
            self.attachments.add(&row);
            rows.push(row);
        }
        *self.attachment_rows.borrow_mut() = rows;
    }

    fn open_attachment(self: &Rc<Self>, attachment: &Attachment) {
        let root = self.dialog.root().and_downcast::<gtk::Window>();
        if attachment.kind == "link" {
            let Some(url) = attachment.url.as_deref().and_then(aediles_core::markdown::safe_link) else { return };
            gtk::UriLauncher::new(&url).launch(root.as_ref(), gio::Cancellable::NONE, |_| {});
            return;
        }
        preview_dialog::open(&self.session, attachment, &self.dialog);
    }

    fn delete_attachment(self: &Rc<Self>, attachment_id: &str) {
        let weak = Rc::downgrade(self);
        let api = self.session.api();
        let id = attachment_id.to_owned();
        glib::spawn_future_local(async move {
            let result = run(async move { api.delete_attachment(&id).await }).await;
            let Some(view) = weak.upgrade() else { return };
            match result {
                Ok(()) => {
                    view.load_attachments();
                    // Si era la portada, el servidor la ha quitado
                    view.session.sync();
                }
                Err(e) => toast(&e.to_string()),
            }
        });
    }

    fn attach_file(self: &Rc<Self>) {
        let root = self.dialog.root().and_downcast::<gtk::Window>();
        let dialog = gtk::FileDialog::builder().title(gettext("Attach a File")).modal(true).build();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let Ok(file) = dialog.open_future(root.as_ref()).await else { return };
            if let Some(view) = weak.upgrade() {
                view.attach_files(vec![file]);
            }
        });
    }

    /// Sube ficheros (elegidos, soltados o pegados) y vuelve a pedir la lista de adjuntos.
    fn attach_files(self: &Rc<Self>, files: Vec<gio::File>) {
        let weak = Rc::downgrade(self);
        attach::upload_files(&self.session, &self.card_id, files, move || {
            if let Some(view) = weak.upgrade() {
                view.load_attachments();
            }
        });
    }

    /// Soltar ficheros sobre el detalle de la tarjeta los adjunta; Ctrl+V fuera de un campo de
    /// texto pega una captura o los ficheros copiados en Archivos.
    fn setup_file_input(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        attach::file_drop_target(&self.dialog, move |files, _, _| {
            if let Some(view) = weak.upgrade()
                && view.can_edit()
            {
                view.attach_files(files);
            }
        });
        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            let paste = matches!(key, gdk::Key::v | gdk::Key::V) && modifiers.contains(gdk::ModifierType::CONTROL_MASK);
            let Some(view) = weak.upgrade() else { return glib::Propagation::Proceed };
            if !paste || !view.can_edit() {
                return glib::Propagation::Proceed;
            }
            let reload = Rc::downgrade(&view);
            let pasted = attach::paste(&view.session, &view.card_id, &view.dialog, move || {
                if let Some(view) = reload.upgrade() {
                    view.load_attachments();
                }
            });
            if pasted { glib::Propagation::Stop } else { glib::Propagation::Proceed }
        });
        self.dialog.add_controller(keys);
    }

    // ---- Comentarios ------------------------------------------------------------------------------

    fn connect_comment_composer(self: &Rc<Self>, editor: &MarkdownEditor, send: &gtk::Button) {
        let submit = {
            let (weak, editor) = (Rc::downgrade(self), editor.clone());
            move || {
                let text = editor.text();
                if text.is_empty() {
                    return;
                }
                if let Some(dialog) = weak.upgrade() {
                    let parent = dialog.reply_to.borrow().clone();
                    dialog.session.apply(|r| {
                        r.reply_comment(&dialog.card_id, &text, parent.as_deref());
                        r.set_comment_draft(&dialog.card_id, "");
                    });
                    editor.set_text("");
                    dialog.set_reply(None);
                }
            }
        };
        let submit = Rc::new(submit);
        let s = submit.clone();
        send.connect_clicked(move |_| s());
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            if matches!(key, gdk::Key::Return | gdk::Key::KP_Enter)
                && modifiers.contains(gdk::ModifierType::CONTROL_MASK)
            {
                submit();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        editor.view.add_controller(keys);
        // El borrador se guarda también al salir de la caja (no solo al cerrar la tarjeta)
        let focus = gtk::EventControllerFocus::new();
        let weak = Rc::downgrade(self);
        focus.connect_leave(move |_| {
            if let Some(dialog) = weak.upgrade() {
                dialog.save_draft();
            }
        });
        editor.view.add_controller(focus);
    }

    /// Guarda el comentario a medio escribir de esta tarjeta (solo en este equipo).
    fn save_draft(&self) {
        let buffer = self.composer.view.buffer();
        let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false).to_string();
        if self.session.replica().comment_draft(&self.card_id).unwrap_or_default() != text.trim()
            || text.trim().is_empty()
        {
            self.session.apply(|r| r.set_comment_draft(&self.card_id, &text));
        }
    }

    /// Responder a un comentario (o dejar de hacerlo con `None`): la caja de comentario lo indica.
    fn set_reply(&self, comment: Option<&Comment>) {
        match comment {
            Some(comment) => {
                let author = comment.user.as_ref().map_or_else(|| gettext("Deleted user"), |u| u.name.clone());
                self.reply_label.set_label(&fill(&gettext("Replying to {author}"), &[("author", &author)]));
                self.reply_to.replace(Some(comment.id.clone()));
                self.reply_bar.set_visible(true);
                self.composer.view.grab_focus();
            }
            None => {
                self.reply_to.replace(None);
                self.reply_bar.set_visible(false);
            }
        }
    }

    fn refresh_comments(self: &Rc<Self>) {
        let comments = self.session.replica().comments_of(&self.card_id);
        // Lo que se pinta depende también de a quién se ha bloqueado y de lo desplegado a mano
        let blocked = self.session.me().map(|m| m.blocked_user_ids).unwrap_or_default();
        let signature = format!(
            "{}|{blocked:?}|{:?}",
            serde_json::to_string(&comments).unwrap_or_default(),
            self.revealed_comments.borrow()
        );
        if *self.comments_signature.borrow() == signature {
            return;
        }
        *self.comments_signature.borrow_mut() = signature;
        self.comments_list.remove_all();
        let Some(comments) = comments else {
            let row = adw::ActionRow::builder().title(gettext("Loading comments…")).build();
            self.comments_list.append(&row);
            return;
        };
        if comments.is_empty() {
            let row = adw::ActionRow::builder().title(gettext("No comments yet")).build();
            row.add_css_class("dimmed");
            self.comments_list.append(&row);
            return;
        }
        let me = self.session.me().map(|m| m.id).unwrap_or_default();
        // Hilos: la raíz y sus respuestas, sangradas; el fijado, además, arriba
        let (pinned, threads) = threads(&comments);
        if let Some(pinned) = pinned {
            self.comments_list.append(&self.comment_row(&pinned, &me, CommentPlace::PinnedOnTop));
        }
        for thread in threads {
            self.comments_list.append(&self.comment_row(&thread.root, &me, CommentPlace::Root));
            for reply in &thread.replies {
                self.comments_list.append(&self.comment_row(reply, &me, CommentPlace::Reply));
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    fn comment_row(self: &Rc<Self>, comment: &Comment, me: &str, place: CommentPlace) -> gtk::ListBoxRow {
        let indent = if place == CommentPlace::Reply { 56 } else { 12 };
        let content = gtk::Box::builder()
            .spacing(12)
            .margin_top(12)
            .margin_bottom(12)
            .margin_start(indent)
            .margin_end(12)
            .build();
        let fallback = aediles_core::model::UserSummary {
            id: String::new(),
            name: gettext("Deleted user"),
            username: String::new(),
            avatar_url: None,
        };
        let user = comment.user.clone().unwrap_or(fallback);
        // De una persona bloqueada: plegado, hasta que se pida verlo
        if comment.user.as_ref().is_some_and(|u| self.session.has_blocked(&u.id))
            && !self.revealed_comments.borrow().contains(&comment.id)
        {
            return self.blocked_comment_row(comment, indent);
        }
        let author_avatar = avatar(&self.session, &user, 32);
        author_avatar.set_valign(gtk::Align::Start);
        content.append(&author_avatar);
        let body = gtk::Box::new(gtk::Orientation::Vertical, 3);
        body.set_hexpand(true);
        let heading = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        if place == CommentPlace::PinnedOnTop || comment.is_pinned() {
            let pin = gtk::Image::from_icon_name("view-pin-symbolic");
            pin.set_tooltip_text(Some(&gettext("Pinned comment")));
            pin.update_property(&[gtk::accessible::Property::Label(&gettext("Pinned comment"))]);
            heading.append(&pin);
        }
        heading.append(&gtk::Label::builder().label(&user.name).css_classes(["heading"]).xalign(0.0).build());
        let mut when = relative(comment.created_at.as_deref());
        if comment.edited_at.is_some() {
            when = fill(&gettext("{time} (edited)"), &[("time", &when)]);
        }
        heading.append(
            &gtk::Label::builder().label(&when).css_classes(["caption", "dimmed"]).xalign(0.0).hexpand(true).build(),
        );
        let own = comment.user.as_ref().is_some_and(|u| u.id == me);
        // Fijar o soltar: quien puede editar la tarjeta, no los observadores
        let can_pin = self.can_edit() && comment.version > 0;
        // Lo ajeno se puede denunciar, y a su autor (si sigue teniendo cuenta), bloquearlo
        let author = comment.user.clone().filter(|u| can_act_on(Some(me), Some(&u.id)));
        let menu = gio::Menu::new();
        if can_pin {
            let pin = gio::Menu::new();
            if comment.is_pinned() {
                pin.append(Some(&gettext("_Unpin")), Some("comment.pin('false')"));
            } else {
                pin.append(Some(&gettext("_Pin to Top")), Some("comment.pin('true')"));
            }
            menu.append_section(None, &pin);
        }
        if own {
            let mine = gio::Menu::new();
            mine.append(Some(&gettext("_Edit…")), Some("comment.edit"));
            mine.append(Some(&gettext("_Delete…")), Some("comment.delete"));
            menu.append_section(None, &mine);
        } else {
            menu.append_section(None, &moderation::menu_section(&self.session, "comment", author.as_ref()));
        }
        let button = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .menu_model(&menu)
            .tooltip_text(gettext("Comment Menu"))
            .css_classes(["flat"])
            .build();
        heading.append(&button);
        body.append(&heading);
        let text = gtk::Label::builder()
            .use_markup(true)
            .label(markdown_markup(&comment.body))
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .selectable(true)
            .xalign(0.0)
            .build();
        text.add_css_class("comment-body");
        self.connect_card_links(&text);
        body.append(&text);

        // Reacciones
        let reactions = adw::WrapBox::builder().child_spacing(6).line_spacing(6).build();
        for reaction in &comment.reactions {
            let mine = reaction.user_ids.iter().any(|u| u == me);
            let button = gtk::ToggleButton::builder()
                .label(format!("{} {}", reaction.emoji, reaction.count))
                .active(mine)
                .build();
            button.add_css_class("reaction");
            button.update_property(&[gtk::accessible::Property::Label(&fill(
                &gettext("{emoji} reaction, {count}"),
                &[("emoji", &reaction.emoji), ("count", &reaction.count.to_string())],
            ))]);
            let (weak, id, emoji) = (Rc::downgrade(self), comment.id.clone(), reaction.emoji.clone());
            button.connect_toggled(move |b| {
                if let Some(view) = weak.upgrade() {
                    view.session.apply(|r| r.react(&id, &emoji, b.is_active()));
                }
            });
            reactions.append(&button);
        }
        let picker = gtk::Box::new(gtk::Orientation::Horizontal, 3);
        for emoji in REACTIONS {
            let button = gtk::Button::builder().label(emoji).css_classes(["flat"]).build();
            button.update_property(&[gtk::accessible::Property::Label(&fill(
                &gettext("React with {emoji}"),
                &[("emoji", emoji)],
            ))]);
            let (weak, id) = (Rc::downgrade(self), comment.id.clone());
            let already = comment.reactions.iter().any(|r| r.emoji == emoji && r.user_ids.iter().any(|u| u == me));
            button.connect_clicked(move |b| {
                if let Some(view) = weak.upgrade() {
                    view.session.apply(|r| r.react(&id, emoji, !already));
                }
                if let Some(popover) = b.ancestor(gtk::Popover::static_type()).and_downcast::<gtk::Popover>() {
                    popover.popdown();
                }
            });
            picker.append(&button);
        }
        let popover = gtk::Popover::builder().child(&picker).build();
        let add_reaction = gtk::MenuButton::builder()
            .icon_name("face-smile-symbolic")
            .popover(&popover)
            .tooltip_text(gettext("Add Reaction"))
            .css_classes(["flat", "circular"])
            .build();
        reactions.append(&add_reaction);
        // Responder (una respuesta a una respuesta cuelga de la misma raíz)
        if place != CommentPlace::PinnedOnTop {
            let reply = gtk::Button::builder()
                .label(gettext("Reply"))
                .css_classes(["flat", "small-button"])
                .tooltip_text(gettext("Reply to this comment"))
                .build();
            let (weak, target) = (Rc::downgrade(self), comment.clone());
            reply.connect_clicked(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.set_reply(Some(&target));
                }
            });
            reactions.append(&reply);
        }
        body.append(&reactions);
        content.append(&body);

        let row = gtk::ListBoxRow::builder().child(&content).activatable(false).build();
        // Para el lector: quién, cuándo, si es una respuesta o el fijado, y el principio del texto
        let pattern = match place {
            CommentPlace::PinnedOnTop => gettext("Pinned comment by {author}, {time}: {text}"),
            CommentPlace::Reply => gettext("Reply by {author}, {time}: {text}"),
            CommentPlace::Root if comment.is_pinned() => gettext("Pinned comment by {author}, {time}: {text}"),
            CommentPlace::Root => gettext("Comment by {author}, {time}: {text}"),
        };
        let excerpt: String = comment.body.chars().take(200).collect();
        row.update_property(&[gtk::accessible::Property::Label(&fill(
            &pattern,
            &[("author", &user.name), ("time", &when), ("text", &excerpt)],
        ))]);
        match place {
            CommentPlace::PinnedOnTop => row.add_css_class("pinned-comment"),
            CommentPlace::Reply => row.add_css_class("comment-reply"),
            CommentPlace::Root => {}
        }
        let actions = gio::SimpleActionGroup::new();
        if can_pin {
            let pin = gio::SimpleAction::new("pin", Some(glib::VariantTy::STRING));
            let (weak, id) = (Rc::downgrade(self), comment.id.clone());
            pin.connect_activate(move |_, parameter| {
                let pinned = parameter.and_then(glib::Variant::get::<String>).as_deref() == Some("true");
                if let Some(view) = weak.upgrade() {
                    view.session.apply(|r| r.pin_comment(&id, pinned));
                    toast(&if pinned { gettext("Comment pinned to the top") } else { gettext("Comment unpinned") });
                }
            });
            actions.add_action(&pin);
            row.insert_action_group("comment", Some(&actions));
        }
        if own {
            let edit = gio::SimpleAction::new("edit", None);
            let (weak, id, current) = (Rc::downgrade(self), comment.id.clone(), comment.body.clone());
            edit.connect_activate(move |_, _| {
                let Some(view) = weak.upgrade() else { return };
                let (session, id) = (view.session.clone(), id.clone());
                dialogs::ask_markdown(
                    &view.dialog,
                    &gettext("Edit Comment"),
                    &gettext("Save"),
                    &current,
                    move |body| {
                        session.apply(|r| r.update_comment(&id, &body));
                    },
                );
            });
            let delete = gio::SimpleAction::new("delete", None);
            let (weak, id) = (Rc::downgrade(self), comment.id.clone());
            delete.connect_activate(move |_, _| {
                let Some(view) = weak.upgrade() else { return };
                let (session, id) = (view.session.clone(), id.clone());
                dialogs::confirm(
                    &view.dialog,
                    &gettext("Delete Comment?"),
                    &gettext("The comment will be deleted permanently."),
                    &gettext("Delete"),
                    move || session.apply(|r| r.delete_comment(&id)),
                );
            });
            actions.add_action(&edit);
            actions.add_action(&delete);
            row.insert_action_group("comment", Some(&actions));
        } else {
            let report = gio::SimpleAction::new("report", None);
            let (weak, id, person) = (Rc::downgrade(self), comment.id.clone(), author.clone());
            report.connect_activate(move |_, _| {
                if let Some(view) = weak.upgrade() {
                    moderation::report_comment(&view.session, &id, person.as_ref(), &view.dialog);
                }
            });
            actions.add_action(&report);
            if let Some(person) = author {
                let block = gio::SimpleAction::new("block", None);
                let weak = Rc::downgrade(self);
                block.connect_activate(move |_, _| {
                    if let Some(view) = weak.upgrade() {
                        moderation::toggle_block(&view.session, &person, &view.dialog);
                    }
                });
                actions.add_action(&block);
            }
            row.insert_action_group("comment", Some(&actions));
        }
        row
    }

    /// Comentario de una persona bloqueada: plegado, con un botón que lo despliega mientras el
    /// detalle siga abierto (al volver a abrirlo, plegado otra vez).
    fn blocked_comment_row(self: &Rc<Self>, comment: &Comment, indent: i32) -> gtk::ListBoxRow {
        let content =
            gtk::Box::builder().spacing(12).margin_top(6).margin_bottom(6).margin_start(indent).margin_end(12).build();
        let icon = gtk::Image::builder()
            .icon_name("view-conceal-symbolic")
            .accessible_role(gtk::AccessibleRole::Presentation)
            .width_request(32)
            .build();
        icon.add_css_class("dimmed");
        content.append(&icon);
        let text = gettext("Comment from a blocked person");
        content.append(
            &gtk::Label::builder().label(&text).css_classes(["dimmed"]).wrap(true).xalign(0.0).hexpand(true).build(),
        );
        let show = gtk::Button::builder()
            .label(gettext("Show"))
            .tooltip_text(gettext("Show this comment"))
            .valign(gtk::Align::Center)
            .css_classes(["flat", "small-button"])
            .build();
        let (weak, id) = (Rc::downgrade(self), comment.id.clone());
        show.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.revealed_comments.borrow_mut().insert(id.clone());
                view.refresh_comments();
            }
        });
        content.append(&show);
        let row = gtk::ListBoxRow::builder().child(&content).activatable(false).build();
        row.update_property(&[gtk::accessible::Property::Label(&text)]);
        row
    }

    // ---- Actividad ----------------------------------------------------------------------------------

    fn connect_activity(self: &Rc<Self>) {
        let weak: Weak<CardDialog> = Rc::downgrade(self);
        let loaded = Rc::new(Cell::new(false));
        self.activity.connect_expanded_notify(move |row| {
            if !row.is_expanded() || loaded.replace(true) {
                return;
            }
            let Some(view) = weak.upgrade() else { return };
            let (api, id, row) = (view.session.api(), view.card_id.clone(), row.clone());
            let session = view.session.clone();
            glib::spawn_future_local(async move {
                match run(async move { api.card_activity(&id).await }).await {
                    Ok(entries) if entries.is_empty() => {
                        row.add_row(&adw::ActionRow::builder().title(gettext("No activity yet")).build());
                    }
                    Ok(entries) => {
                        for entry in entries.iter().take(50) {
                            // Lo que hizo una regla lo firma la automatización (docs/automatizaciones.md)
                            let who = match (&entry.user, &entry.automation) {
                                (Some(user), _) => user.name.clone(),
                                (None, Some(rule)) => fill(
                                    &gettext("Automation “{name}”"),
                                    &[("name", rule.name.as_deref().unwrap_or_default())],
                                ),
                                (None, None) => String::new(),
                            };
                            let item = adw::ActionRow::builder()
                                .title(glib::markup_escape_text(&format!(
                                    "{who} {}",
                                    crate::i18n::activity_text(entry)
                                )))
                                .subtitle(relative(entry.created_at.as_deref()))
                                .title_lines(0)
                                .build();
                            if let Some(user) = &entry.user {
                                item.add_prefix(&avatar(&session, user, 24));
                            } else if entry.automation.is_some() {
                                // Del ancho de un avatar, para que el texto quede alineado
                                let icon = gtk::Image::from_icon_name("automation-symbolic");
                                icon.set_width_request(24);
                                item.add_prefix(&icon);
                            }
                            row.add_row(&item);
                        }
                    }
                    Err(_) => {
                        row.add_row(
                            &adw::ActionRow::builder()
                                .title(gettext("The activity is shown with a connection."))
                                .build(),
                        );
                    }
                }
            });
        });
    }

    fn confirm_delete(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        dialogs::confirm(
            &self.dialog,
            &gettext("Delete Card?"),
            &gettext(
                "The card, its checklists and its comments will be deleted permanently. To keep it out of the way, archive it instead.",
            ),
            &gettext("Delete"),
            move || {
                if let Some(view) = weak.upgrade() {
                    view.session.apply(|r| r.delete_card(&view.card_id));
                    view.dialog.close();
                }
            },
        );
    }
}
