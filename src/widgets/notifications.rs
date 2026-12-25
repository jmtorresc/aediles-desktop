//! Botón de avisos con su lista (menciones, comentarios, asignaciones, vencimientos).

use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;
use aediles_core::invitations::InvitationState;
use aediles_core::jiff::Timestamp;
use aediles_core::model::Notification;
use gettextrs::{gettext, ngettext};

use crate::i18n::{fill, notification_text, relative};
use crate::session::{Event, Session};
use crate::widgets::common::avatar;
use crate::window::{answer_invitation, open_card};

pub struct NotificationsButton {
    pub widget: gtk::MenuButton,
    session: Session,
    list: gtk::ListBox,
    empty: adw::StatusPage,
    mark_all: gtk::Button,
    listener: Cell<u64>,
}

impl Drop for NotificationsButton {
    fn drop(&mut self) {
        self.session.disconnect(self.listener.get());
    }
}

impl NotificationsButton {
    pub fn new(session: &Session) -> Rc<NotificationsButton> {
        let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
        list.add_css_class("boxed-list");
        let empty = adw::StatusPage::builder().icon_name("bell-symbolic").title(gettext("No Notifications")).build();
        empty.add_css_class("compact");
        let mark_all = gtk::Button::builder().label(gettext("Mark All as Read")).css_classes(["flat"]).build();
        let heading = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        heading.append(
            &gtk::Label::builder()
                .label(gettext("Notifications"))
                .css_classes(["heading"])
                .hexpand(true)
                .xalign(0.0)
                .build(),
        );
        heading.append(&mark_all);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(480)
            .child(&list)
            .build();
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .width_request(340)
            .build();
        content.append(&heading);
        content.append(&scroller);
        content.append(&empty);
        let popover = gtk::Popover::builder().child(&content).build();
        let widget = gtk::MenuButton::builder().icon_name("bell-symbolic").popover(&popover).build();

        let view = Rc::new(NotificationsButton {
            widget,
            session: session.clone(),
            list,
            empty,
            mark_all,
            listener: Cell::new(0),
        });
        let weak = Rc::downgrade(&view);
        view.mark_all.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.session.mark_read(None);
            }
        });
        let weak = Rc::downgrade(&view);
        let id = session.connect(move |_, event| {
            if let (Some(view), Event::Changed(changes)) = (weak.upgrade(), event)
                && changes.notifications
            {
                view.refresh();
            }
        });
        view.listener.set(id);
        view.refresh();
        view
    }

    fn refresh(self: &Rc<Self>) {
        let (items, unread) = {
            let r = self.session.replica();
            (r.notifications_sorted(), r.unread_count())
        };
        let tooltip = if unread == 0 {
            gettext("Notifications")
        } else {
            let n = u32::try_from(unread).unwrap_or(u32::MAX);
            fill(&ngettext("Notifications, {n} unread", "Notifications, {n} unread", n), &[("n", &unread.to_string())])
        };
        self.widget.set_tooltip_text(Some(&tooltip));
        self.widget.update_property(&[gtk::accessible::Property::Label(&tooltip)]);
        if unread > 0 {
            self.widget.add_css_class("accent");
        } else {
            self.widget.remove_css_class("accent");
        }
        self.mark_all.set_sensitive(unread > 0);
        self.list.remove_all();
        self.list.set_visible(!items.is_empty());
        self.empty.set_visible(items.is_empty());
        for n in items.into_iter().take(50) {
            let state = n.invitation_state(Timestamp::now());
            let subtitle = match state {
                Some(InvitationState::Accepted) => gettext("Invitation accepted"),
                Some(InvitationState::Declined) => gettext("Invitation declined"),
                Some(InvitationState::Revoked) => gettext("Invitation withdrawn"),
                Some(InvitationState::Expired) => gettext("Invitation expired"),
                Some(InvitationState::Pending) | None => relative(n.created_at.as_deref()),
            };
            // Un comunicado se lee entero aquí: no hay nada que abrir
            let subtitle = match &n.announcement {
                Some(announcement) => format!("{}\n{subtitle}", announcement.message),
                None => subtitle,
            };
            let row = adw::ActionRow::builder()
                .title(gtk::glib::markup_escape_text(&notification_text(&n)))
                .subtitle(gtk::glib::markup_escape_text(&subtitle))
                .title_lines(3)
                .activatable(n.card.is_some() || n.announcement.is_some())
                .build();
            if let Some(actor) = &n.actor {
                row.add_prefix(&avatar(&self.session, actor, 32));
            }
            if n.read_at.is_none() {
                let dot = gtk::Image::from_icon_name("media-record-symbolic");
                dot.add_css_class("accent");
                dot.set_tooltip_text(Some(&gettext("Unread")));
                row.add_suffix(&dot);
            } else {
                row.add_css_class("dimmed");
            }
            let (weak, id, card) = (Rc::downgrade(self), n.id.clone(), n.card.as_ref().map(|c| c.id.clone()));
            row.connect_activated(move |_| {
                let Some(view) = weak.upgrade() else { return };
                view.session.mark_read(Some(&id));
                view.widget.popdown();
                if let Some(card) = &card {
                    open_card(card);
                }
            });
            self.list.append(&row);
            if state == Some(InvitationState::Pending) {
                self.list.append(&self.answer_row(&n));
            }
        }
    }

    /// «Aceptar» y «Rechazar» bajo el aviso de una invitación.
    fn answer_row(self: &Rc<Self>, n: &Notification) -> gtk::ListBoxRow {
        let buttons = gtk::Box::builder()
            .spacing(6)
            .homogeneous(true)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(12)
            .margin_end(12)
            .build();
        for (label, accept) in [(gettext("Decline"), false), (gettext("Accept"), true)] {
            let button = gtk::Button::builder().label(label).hexpand(true).build();
            if accept {
                button.add_css_class("suggested-action");
            }
            let (weak, id) = (Rc::downgrade(self), n.invitation.as_ref().map(|i| i.id.clone()).unwrap_or_default());
            button.connect_clicked(move |_| {
                answer_invitation(&id, accept);
                if let Some(view) = weak.upgrade() {
                    view.widget.popdown();
                }
            });
            buttons.append(&button);
        }
        gtk::ListBoxRow::builder().activatable(false).child(&buttons).build()
    }
}
