//! Moderación: denunciar un contenido o a una persona ante quien administra el servidor, y
//! bloquear o desbloquear a alguien. Las dos cosas van por REST y necesitan conexión.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use aediles_core::Error;
use aediles_core::model::UserSummary;
use aediles_core::moderation::{MAX_DETAILS, Reason, Report, SubjectKind, can_act_on};
use gettextrs::gettext;
use gtk::{gio, glib};

use crate::i18n::fill;
use crate::session::Session;
use crate::widgets::dialogs::{confirm, form_dialog};

/// Aviso breve donde se vea: en la capa de avisos del diálogo desde el que se actuó (el detalle
/// de la tarjeta, los miembros, las preferencias) y, si no la tiene o ya no está, en la ventana.
fn notify(origin: &gtk::Widget, text: &str) {
    let toast = || adw::Toast::new(&glib::markup_escape_text(text));
    let own_overlay = origin.downcast_ref::<adw::Dialog>().and_then(|d| d.child()).and_downcast::<adw::ToastOverlay>();
    let preferences = origin
        .downcast_ref::<adw::PreferencesDialog>()
        .cloned()
        .or_else(|| origin.ancestor(adw::PreferencesDialog::static_type()).and_downcast());
    if let Some(preferences) = preferences {
        preferences.add_toast(toast());
    } else if let Some(overlay) =
        own_overlay.or_else(|| origin.ancestor(adw::ToastOverlay::static_type()).and_downcast())
    {
        overlay.add_toast(toast());
    } else {
        crate::window::toast(text);
    }
}

fn reason_name(reason: Reason) -> String {
    match reason {
        Reason::Spam => gettext("Spam or scam"),
        Reason::Harassment => gettext("Harassment or threats"),
        Reason::Hate => gettext("Hate or discrimination"),
        Reason::Sexual => gettext("Sexual content"),
        Reason::Violence => gettext("Violence or self-harm"),
        Reason::Illegal => gettext("Illegal activity"),
        Reason::Other => gettext("Something else"),
    }
}

/// Por qué no se pudo enviar la denuncia, dicho de forma que se entienda qué hacer.
fn report_error(error: &Error) -> String {
    match error {
        Error::Network(_) | Error::Certificate(_) => gettext("Reporting needs a connection."),
        Error::Api(e) if e.status == 404 => gettext("It no longer exists, or you can no longer see it."),
        Error::Api(e) if e.status == 429 => gettext("You have sent many reports in a short time. Try again later."),
        e if e.is_transient() => gettext("The report could not be sent. Try again later."),
        e => e.to_string(),
    }
}

fn block_error(error: &Error) -> String {
    if error.is_transient() { gettext("Blocking and unblocking need a connection.") } else { error.to_string() }
}

/// Denuncia una tarjeta, un adjunto o un tablero.
pub fn report(session: &Session, kind: SubjectKind, subject_id: &str, parent: &impl IsA<gtk::Widget>) {
    report_dialog(session, kind, subject_id, None, parent);
}

/// Denuncia un comentario; si su autor se conoce y es otra persona, se ofrece bloquearlo también.
pub fn report_comment(
    session: &Session,
    comment_id: &str,
    author: Option<&UserSummary>,
    parent: &impl IsA<gtk::Widget>,
) {
    report_dialog(session, SubjectKind::Comment, comment_id, author, parent);
}

/// Denuncia a una persona (nunca a uno mismo).
pub fn report_user(session: &Session, user: &UserSummary, parent: &impl IsA<gtk::Widget>) {
    report_dialog(session, SubjectKind::User, &user.id, Some(user), parent);
}

fn report_dialog(
    session: &Session,
    kind: SubjectKind,
    subject_id: &str,
    person: Option<&UserSummary>,
    parent: &impl IsA<gtk::Widget>,
) {
    let me = session.me().map(|m| m.id);
    let person = person.filter(|p| can_act_on(me.as_deref(), Some(&p.id))).cloned();
    if kind == SubjectKind::User && person.is_none() {
        return;
    }
    let title = match (kind, &person) {
        (SubjectKind::User, Some(person)) => fill(&gettext("Report {name}"), &[("name", &person.name)]),
        (SubjectKind::Comment, _) => gettext("Report Comment"),
        (SubjectKind::Attachment, _) => gettext("Report Attachment"),
        (SubjectKind::Board, _) => gettext("Report Board"),
        (SubjectKind::Card | SubjectKind::User, _) => gettext("Report Card"),
    };

    // Motivo: uno solo, y ninguno elegido de antemano
    let reasons = adw::PreferencesGroup::builder().title(gettext("What’s Wrong?")).build();
    let chosen: Rc<Cell<Option<Reason>>> = Rc::new(Cell::new(None));
    let mut first: Option<gtk::CheckButton> = None;
    let mut checks = Vec::new();
    for reason in Reason::ALL {
        let check = gtk::CheckButton::builder().valign(gtk::Align::Center).build();
        match &first {
            Some(first) => check.set_group(Some(first)),
            None => first = Some(check.clone()),
        }
        let row = adw::ActionRow::builder().title(reason_name(reason)).activatable_widget(&check).build();
        row.add_prefix(&check);
        reasons.add(&row);
        checks.push((check, reason));
    }

    let more = adw::PreferencesGroup::new();
    let details = adw::EntryRow::builder().title(gettext("Tell Us More (Optional)")).build();
    details.set_max_length(i32::try_from(MAX_DETAILS).unwrap_or(i32::MAX));
    more.add(&details);
    // Quien ya está bloqueado no se ofrece otra vez
    let also_block = person.as_ref().filter(|p| !session.has_blocked(&p.id)).map(|person| {
        let row = adw::SwitchRow::builder()
            .title(fill(&gettext("Also Block {name}"), &[("name", &glib::markup_escape_text(&person.name))]))
            .subtitle(gettext("You won’t get their notifications and their comments will be hidden"))
            .build();
        more.add(&row);
        row
    });

    let note = gtk::Label::builder()
        .label(gettext(
            "The report goes to the server administrator, with a copy of what you reported. The other person won’t know who it was.",
        ))
        .wrap(true)
        .xalign(0.0)
        .css_classes(["caption", "dimmed"])
        .margin_start(6)
        .margin_end(6)
        .build();
    let error = gtk::Label::builder().wrap(true).xalign(0.0).visible(false).css_classes(["error"]).build();
    error.set_margin_start(6);
    error.set_margin_end(6);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
    content.append(&reasons);
    content.append(&more);
    content.append(&note);
    content.append(&error);
    let send_label = gettext("Report");
    let (dialog, send) = form_dialog(&title, &send_label, &content);
    dialog.set_content_width(460);
    send.set_sensitive(false);
    for (check, reason) in checks {
        let (chosen, send) = (chosen.clone(), send.downgrade());
        check.connect_toggled(move |check| {
            if check.is_active() {
                chosen.set(Some(reason));
                if let Some(send) = send.upgrade() {
                    send.set_sensitive(true);
                }
            }
        });
    }

    let (session, subject_id, origin) =
        (session.clone(), subject_id.to_owned(), parent.clone().upcast::<gtk::Widget>());
    let weak = dialog.downgrade();
    send.connect_clicked(move |send| {
        let Some(reason) = chosen.get() else { return };
        let report = Report { kind, subject_id: subject_id.clone(), reason, details: details.text().to_string() };
        let block = also_block.as_ref().is_some_and(adw::SwitchRow::is_active).then(|| person.clone()).flatten();
        // Mientras se envía: sin tocar nada y con el botón trabajando
        content.set_sensitive(false);
        send.set_sensitive(false);
        send.set_child(Some(&adw::Spinner::new()));
        error.set_visible(false);
        let (session, origin, weak, send) = (session.clone(), origin.clone(), weak.clone(), send.clone());
        let (content, error, send_label) = (content.clone(), error.clone(), send_label.clone());
        glib::spawn_future_local(async move {
            match session.report(report).await {
                Ok(()) => {
                    if let Some(dialog) = weak.upgrade() {
                        dialog.close();
                    }
                    notify(&origin, &gettext("Report sent. Thanks for letting us know."));
                    if let Some(person) = block {
                        set_blocked(&session, &person, true, &origin).await;
                    }
                }
                Err(e) => {
                    tracing::info!("could not send the report: {e}");
                    let message = report_error(&e);
                    send.set_label(&send_label);
                    send.set_sensitive(true);
                    content.set_sensitive(true);
                    error.set_label(&message);
                    error.set_visible(true);
                    error.announce(&message, gtk::AccessibleAnnouncementPriority::Medium);
                }
            }
        });
    });
    dialog.present(Some(parent));
}

/// Bloquea o desbloquea y lo cuenta con un aviso breve.
async fn set_blocked(session: &Session, user: &UserSummary, blocked: bool, origin: &gtk::Widget) -> bool {
    match session.set_blocked(&user.id, blocked).await {
        Ok(()) => {
            let text = if blocked { gettext("You have blocked {name}") } else { gettext("You have unblocked {name}") };
            notify(origin, &fill(&text, &[("name", &user.name)]));
            true
        }
        Err(e) => {
            tracing::info!("could not change the block: {e}");
            notify(origin, &block_error(&e));
            false
        }
    }
}

/// Pregunta antes de bloquear a alguien y explica qué cambia.
pub fn confirm_block(session: &Session, user: &UserSummary, parent: &impl IsA<gtk::Widget>) {
    let (session, user, origin) = (session.clone(), user.clone(), parent.clone().upcast::<gtk::Widget>());
    confirm(
        parent,
        &fill(&gettext("Block {name}?"), &[("name", &user.name)]),
        &gettext(
            "You won’t get notifications about what they do, they won’t be able to invite you or add you to boards, and their comments will be hidden from you. They aren’t told, and you can undo it in Preferences.",
        ),
        &gettext("Block"),
        move || {
            let (session, user, origin) = (session.clone(), user.clone(), origin.clone());
            glib::spawn_future_local(async move {
                set_blocked(&session, &user, true, &origin).await;
            });
        },
    );
}

/// Desbloquea a alguien; `done` recibe si se ha podido.
pub fn unblock(
    session: &Session,
    user: &UserSummary,
    parent: &impl IsA<gtk::Widget>,
    done: impl FnOnce(bool) + 'static,
) {
    let (session, user, origin) = (session.clone(), user.clone(), parent.clone().upcast::<gtk::Widget>());
    glib::spawn_future_local(async move {
        done(set_blocked(&session, &user, false, &origin).await);
    });
}

/// Bloquea (con confirmación) o desbloquea, según cómo esté ahora.
pub fn toggle_block(session: &Session, user: &UserSummary, parent: &impl IsA<gtk::Widget>) {
    if session.has_blocked(&user.id) {
        unblock(session, user, parent, |_| {});
    } else {
        confirm_block(session, user, parent);
    }
}

/// Las opciones «Denunciar…» y «Bloquear a…» (o «Desbloquear a…») de una persona o de su
/// comentario, para la sección de un menú. Sus acciones son `report` y `block` del grupo `prefix`.
pub fn menu_section(session: &Session, prefix: &str, person: Option<&UserSummary>) -> gio::Menu {
    let section = gio::Menu::new();
    section.append(Some(&gettext("_Report…")), Some(&format!("{prefix}.report")));
    if let Some(person) = person {
        let label = if session.has_blocked(&person.id) { gettext("_Unblock {name}") } else { gettext("_Block {name}") };
        // En un menú, «_» marca la tecla de acceso: los del nombre van doblados
        section.append(
            Some(&fill(&label, &[("name", &person.name.replace('_', "__"))])),
            Some(&format!("{prefix}.block")),
        );
    }
    section
}

/// Botón de menú de una persona en una lista (miembros de un tablero, gente del espacio):
/// denunciarla y bloquearla o desbloquearla. `None` si es uno mismo.
pub fn person_menu(session: &Session, user: &UserSummary) -> Option<gtk::MenuButton> {
    let me = session.me().map(|m| m.id);
    if !can_act_on(me.as_deref(), Some(&user.id)) {
        return None;
    }
    let button = gtk::MenuButton::builder()
        .icon_name("view-more-symbolic")
        .tooltip_text(fill(&gettext("Options for {name}"), &[("name", &user.name)]))
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    // El menú se hace al abrirlo: dice «Bloquear» o «Desbloquear» según esté en ese momento
    let (s, person) = (session.clone(), user.clone());
    button.set_create_popup_func(move |button| {
        button.set_menu_model(Some(&menu_section(&s, "person", Some(&person))));
    });
    let actions = gio::SimpleActionGroup::new();
    let report = gio::SimpleAction::new("report", None);
    let (s, person, weak) = (session.clone(), user.clone(), button.downgrade());
    report.connect_activate(move |_, _| {
        if let Some(button) = weak.upgrade() {
            report_user(&s, &person, &button);
        }
    });
    let block = gio::SimpleAction::new("block", None);
    let (s, person, weak) = (session.clone(), user.clone(), button.downgrade());
    block.connect_activate(move |_, _| {
        if let Some(button) = weak.upgrade() {
            toggle_block(&s, &person, &button);
        }
    });
    actions.add_action(&report);
    actions.add_action(&block);
    button.insert_action_group("person", Some(&actions));
    Some(button)
}

/// Las personas bloqueadas, en las preferencias: cada una con su «Desbloquear». La lista se
/// pide al servidor al abrirlas.
pub fn blocked_group(session: &Session) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title(gettext("Blocked People"))
        .description(gettext("You don’t get their notifications, they can’t invite you and their comments are hidden"))
        .build();
    let list = Rc::new(BlockedList { session: session.clone(), group: group.clone(), rows: RefCell::new(Vec::new()) });
    list.set_placeholder(&gettext("Loading…"));
    glib::spawn_future_local(async move {
        match list.session.blocked_users().await {
            Ok(users) => list.fill(users),
            Err(e) => {
                tracing::info!("could not read the blocked people: {e}");
                list.set_placeholder(&gettext("Blocked people are shown with a connection."));
            }
        }
    });
    group
}

struct BlockedList {
    session: Session,
    group: adw::PreferencesGroup,
    /// Las filas a la vista, con el id de la persona (vacío el de la fila que dice que no hay nadie).
    rows: RefCell<Vec<(String, adw::ActionRow)>>,
}

impl BlockedList {
    fn clear(&self) {
        for (_, row) in self.rows.take() {
            self.group.remove(&row);
        }
    }

    /// Una sola fila con un texto: cargando, sin conexión o sin nadie bloqueado.
    fn set_placeholder(&self, text: &str) {
        self.clear();
        let row = adw::ActionRow::builder().title(text).build();
        row.add_css_class("dimmed");
        self.group.add(&row);
        self.rows.borrow_mut().push((String::new(), row));
    }

    fn fill(self: &Rc<Self>, users: Vec<UserSummary>) {
        if users.is_empty() {
            self.set_placeholder(&gettext("You haven’t blocked anyone."));
            return;
        }
        self.clear();
        for user in users {
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&user.name))
                .subtitle(glib::markup_escape_text(&format!("@{}", user.username)))
                .build();
            row.add_prefix(&crate::widgets::common::avatar(&self.session, &user, 32));
            let button = gtk::Button::builder().label(gettext("Unblock")).valign(gtk::Align::Center).build();
            button.update_property(&[gtk::accessible::Property::Label(&fill(
                &gettext("Unblock {name}"),
                &[("name", &user.name)],
            ))]);
            let (weak, person) = (Rc::downgrade(self), user.clone());
            button.connect_clicked(move |button| {
                let Some(list) = weak.upgrade() else { return };
                button.set_sensitive(false);
                let (weak, id, button_weak) = (weak.clone(), person.id.clone(), button.downgrade());
                unblock(&list.session, &person, button, move |done| {
                    if done {
                        if let Some(list) = weak.upgrade() {
                            list.remove(&id);
                        }
                    } else if let Some(button) = button_weak.upgrade() {
                        button.set_sensitive(true);
                    }
                });
            });
            row.add_suffix(&button);
            self.group.add(&row);
            self.rows.borrow_mut().push((user.id, row));
        }
    }

    fn remove(&self, user_id: &str) {
        let row = {
            let mut rows = self.rows.borrow_mut();
            rows.iter().position(|(id, _)| id == user_id).map(|index| rows.remove(index).1)
        };
        if let Some(row) = row {
            self.group.remove(&row);
        }
        if self.rows.borrow().is_empty() {
            self.set_placeholder(&gettext("You haven’t blocked anyone."));
        }
    }
}

/// Enlaces a los términos de uso y a la política de privacidad del servidor, en las
/// preferencias. `None` si el servidor no los tiene (uno anterior).
pub fn legal_group(session: &Session) -> Option<adw::PreferencesGroup> {
    let config = session.config()?;
    let links = [(gettext("Terms of Use"), config.terms_url), (gettext("Privacy Policy"), config.privacy_url)];
    if links.iter().all(|(_, url)| url.is_none()) {
        return None;
    }
    let group = adw::PreferencesGroup::new();
    for (title, url) in links {
        let Some(url) = url else { continue };
        let row = adw::ActionRow::builder().title(title).activatable(true).build();
        row.add_suffix(&gtk::Image::from_icon_name("adw-external-link-symbolic"));
        row.connect_activated(move |row| {
            let window = row.root().and_downcast::<gtk::Window>();
            gtk::UriLauncher::new(&url).launch(window.as_ref(), gio::Cancellable::NONE, |_| {});
        });
        group.add(&row);
    }
    Some(group)
}

#[cfg(test)]
mod tests {
    use aediles_core::error::ApiError;

    use super::*;

    fn api(status: u16, message: &str) -> Error {
        Error::Api(ApiError { status, message: message.to_owned(), errors: vec![], code: None, retry_after: None })
    }

    #[test]
    fn explains_why_a_report_or_a_block_failed() {
        assert_eq!(report_error(&Error::Network("down".into())), "Reporting needs a connection.");
        assert!(report_error(&api(404, "Not Found")).starts_with("It no longer exists"));
        assert!(report_error(&api(429, "Too Many Attempts.")).starts_with("You have sent many reports"));
        assert!(report_error(&api(503, "Service Unavailable")).starts_with("The report could not be sent"));
        // Lo demás lo explica la API (validación)
        assert_eq!(report_error(&api(422, "El motivo no es válido.")), "El motivo no es válido.");
        assert_eq!(block_error(&Error::Network("down".into())), "Blocking and unblocking need a connection.");
        assert_eq!(block_error(&api(422, "No puedes bloquearte.")), "No puedes bloquearte.");
    }

    #[test]
    fn every_reason_has_its_own_name() {
        let mut names: Vec<String> = Reason::ALL.into_iter().map(reason_name).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), Reason::ALL.len());
    }
}
